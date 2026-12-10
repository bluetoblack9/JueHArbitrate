use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arbitrate_tools::fsobserve::{Status, Store, Token, explain};

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-fsobserve-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn bump(path: &Path, content: &str) {
    std::thread::sleep(Duration::from_millis(15));
    fs::write(path, content).unwrap();
}

#[test]
fn basic_lifecycle_new_unseen_observed_stale_elided_forget_and_explain() {
    let dir = TempDirGuard::new("basic");
    let s = Store::new();

    // New file -> Ok + guarded + !exists
    let new_path = dir.path().join("brand-new.rs");
    let d_new = s.plan(&new_path);
    assert_eq!(d_new.status, Status::Ok);
    assert!(d_new.guarded);
    assert!(!d_new.exists);

    // Existing unread -> Unseen
    let existing = dir.path().join("existing.rs");
    fs::write(&existing, "fn main() {}\n").unwrap();
    assert_eq!(s.check(&existing), Status::Unseen);

    // Observed -> Ok
    s.observe(&existing);
    let d_obs = s.plan(&existing);
    assert_eq!(d_obs.status, Status::Ok);
    assert!(d_obs.guarded);
    assert!(d_obs.exists);
    let f = File::open(&existing).unwrap();
    assert!(d_obs.matches_file(&f));
    assert!(d_obs.matches(&f.metadata().unwrap()));
    drop(f);

    // External modification -> Stale, Decision no longer matches
    bump(&existing, "fn main() { println!(\"changed\"); }\n");
    assert_eq!(s.check(&existing), Status::Stale);
    let f2 = File::open(&existing).unwrap();
    assert!(!d_obs.matches_file(&f2));
    drop(f2);

    // Re-observe clears Stale
    s.observe(&existing);
    assert_eq!(s.check(&existing), Status::Ok);

    // Forget makes file Unseen again
    s.forget(&existing);
    assert_eq!(s.check(&existing), Status::Unseen);

    // Elided note -> StatusElided; Observe supersedes Elided; Stale outranks Elided
    let huge = dir.path().join("huge.rs");
    fs::write(&huge, "v1").unwrap();
    s.note_elided(&huge);
    assert_eq!(s.check(&huge), Status::Elided);
    let elided_msg = explain(Status::Elided, &huge);
    assert!(elided_msg.contains("elided") && elided_msg.contains("edit"));

    // Prior complete observation is NOT downgraded by note_elided
    s.observe(&huge);
    assert_eq!(s.check(&huge), Status::Ok);
    s.note_elided(&huge);
    assert_eq!(s.check(&huge), Status::Ok);

    // Forget clears elided; stale outranks elided
    s.forget(&huge);
    s.note_elided(&huge);
    bump(&huge, "v2 much longer content");
    assert_eq!(s.check(&huge), Status::Stale);

    // Directory is unguarded Ok
    let d_dir = s.plan(dir.path());
    assert_eq!(d_dir.status, Status::Ok);
    assert!(!d_dir.guarded);

    // Optional store None -> unguarded Ok
    let d_none = Store::plan_opt(None, &existing);
    assert_eq!(d_none.status, Status::Ok);
    assert!(!d_none.guarded);
    assert_eq!(Store::check_opt(None, &existing), Status::Ok);

    // Missing path observe is silent
    s.observe(dir.path().join("does-not-exist.rs"));

    // Explain messages
    assert!(explain(Status::Ok, &existing).is_empty());
    assert!(explain(Status::Unseen, &existing).contains("read"));
    assert!(explain(Status::Stale, &existing).contains("changed on disk"));

    // Token::matches fails closed when modified == None
    let t_none = Token {
        dev: 1,
        ino: 2,
        size: 3,
        modified: None,
    };
    assert!(!t_none.matches(&t_none));
}

#[test]
fn handle_bound_observe_token_catches_swap_between_read_and_register() {
    let dir = TempDirGuard::new("swap-before-observe");
    let target = dir.path().join("doc.txt");
    fs::write(&target, "original-v1\n").unwrap();

    // Open and capture Token from the actual read handle BEFORE external replacement
    let read_file = File::open(&target).unwrap();
    let read_token = Token::from_file(&read_file).unwrap();
    drop(read_file);

    // External writer replaces the file AFTER read completed but BEFORE Store records it
    bump(&target, "externally-replaced-v2-longer\n");

    let s = Store::new();
    // Registering the handle-bound token (NOT re-statting the path!) MUST flag Stale!
    s.observe_token(&target, read_token);
    assert_eq!(
        s.check(&target),
        Status::Stale,
        "handle-bound observe_token must detect replacement occurring between read and registration"
    );
}

#[test]
fn same_size_same_mtime_rename_over_is_detected() {
    let dir = TempDirGuard::new("rename-over");
    let target = dir.path().join("formatted.rs");
    fs::write(&target, "aaaa\n").unwrap();

    let s = Store::new();
    s.observe(&target);
    assert_eq!(s.check(&target), Status::Ok);

    let orig_mtime = fs::metadata(&target).unwrap().modified().unwrap();
    let tmp = dir.path().join("staged.tmp");
    fs::write(&tmp, "bbbb\n").unwrap();
    // Force identical mtime and identical size so ONLY file identity (dev/ino or volume/file_index) differs
    let tmp_file = fs::OpenOptions::new().write(true).open(&tmp).unwrap();
    tmp_file.set_modified(orig_mtime).unwrap();
    drop(tmp_file);
    fs::rename(&tmp, &target).unwrap();

    let after = fs::metadata(&target).unwrap();
    assert_eq!(after.len(), 5);
    assert_eq!(after.modified().unwrap(), orig_mtime);

    assert_eq!(
        s.check(&target),
        Status::Stale,
        "same-size same-mtime rename-over must be detected via file identity"
    );
}

#[test]
fn twenty_thread_concurrent_observe_and_check() {
    let dir = TempDirGuard::new("concurrent");
    let s = Arc::new(Store::new());
    let mut paths = Vec::new();
    for i in 0..20usize {
        let p = dir.path().join(format!("f{i}.rs"));
        fs::write(&p, format!("content-{i}")).unwrap();
        paths.push(p);
    }

    let mut handles = Vec::new();
    for p in &paths {
        let s_c = Arc::clone(&s);
        let p_c = p.clone();
        handles.push(std::thread::spawn(move || {
            s_c.observe(&p_c);
            let _ = s_c.check(&p_c);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    for p in &paths {
        assert_eq!(s.check(p), Status::Ok);
    }
}
