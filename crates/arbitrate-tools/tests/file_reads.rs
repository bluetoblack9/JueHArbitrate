use std::fs;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use arbitrate_core::paths::canonical_project_root;
use arbitrate_tools::cancel::ExecContext;
use arbitrate_tools::fsobserve::{Status, Store};
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::Registry;
use arbitrate_tools::tools::{grep::Grep, listdir::ListDir, read::ReadFile};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-file-reads-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).expect("fixture directory");
        Self(canonical_project_root(&dir).unwrap())
    }

    fn context(&self) -> ExecContext {
        ExecContext::new(Arc::new(Policy::new(&self.0, Preference::Deny).unwrap()))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn read_only_backs_complete_visible_text() {
    let fixture = Fixture::new();
    let path = fixture.0.join("text.txt");
    fs::write(&path, "first\r\n你好\r\nthird").unwrap();
    let ctx = fixture.context();
    let store = Arc::new(Store::new());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(ReadFile::new(store.clone(), 2, 32_768)))
        .unwrap();

    let page = registry
        .dispatch(&ctx, "read", r#"{"path":"text.txt","offset":2,"limit":1}"#)
        .await
        .unwrap();
    assert!(page.contains("你好\n"));
    assert!(page.contains("EOF at line 3"));
    assert!(!page.contains("first"));
    assert_eq!(store.plan(&path).status, Status::Unseen);

    let full = registry
        .dispatch(&ctx, "read", r#"{"path":"text.txt"}"#)
        .await
        .unwrap();
    assert!(full.contains("first\n") && full.contains("third\n"));
    assert_eq!(store.plan(&path).status, Status::Ok);

    let elided_path = fixture.0.join("elided.txt");
    fs::write(&elided_path, "🐈".repeat(500)).unwrap();
    let elided = registry
        .dispatch(&ctx, "read", r#"{"path":"elided.txt"}"#)
        .await
        .unwrap();
    assert!(elided.contains("bytes of this line elided"));
    assert_eq!(store.plan(&elided_path).status, Status::Elided);
}

#[tokio::test]
async fn directory_tools_use_the_policy_cwd_and_skip_hidden_entries() {
    let fixture = Fixture::new();
    let ctx = fixture.context();
    fs::create_dir(fixture.0.join("sub")).unwrap();
    fs::write(fixture.0.join("sub/item.txt"), "first\nmatch here\nlast\n").unwrap();
    fs::write(fixture.0.join(".hidden.txt"), "match hidden\n").unwrap();
    let mut registry = Registry::new();
    registry.register(Arc::new(Grep)).unwrap();
    registry.register(Arc::new(ListDir)).unwrap();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let listing = registry
        .dispatch(&ctx, "list_dir", r#"{"path":"."}"#)
        .await
        .unwrap();
    assert!(listing.contains("sub/") && listing.contains("depth=2"));
    assert!(!listing.contains(".hidden.txt"));
    let matches = registry
        .dispatch(
            &ctx,
            "grep",
            r#"{"pattern":"match","path":"**/*.txt","context_lines":0}"#,
        )
        .await
        .unwrap();
    assert!(matches.contains("item.txt") && matches.contains("match here"));
    assert!(!matches.contains("first") && !matches.contains("match hidden"));
}

#[tokio::test]
async fn scoped_grep_returns_paths_read_can_open() {
    let fixture = Fixture::new();
    let ctx = fixture.context();
    let file = fixture.0.join("sub/item.txt");
    fs::create_dir(fixture.0.join("sub")).unwrap();
    fs::write(&file, "needle\n").unwrap();
    let mut registry = Registry::new();
    registry.register(Arc::new(Grep)).unwrap();
    registry
        .register(Arc::new(ReadFile::new(Arc::new(Store::new()), 2, 32_768)))
        .unwrap();

    for scope in ["sub", "sub/*.txt", "sub/item.txt"] {
        let args = serde_json::json!({"pattern":"needle", "path":scope});
        let matches = registry
            .dispatch(&ctx, "grep", &args.to_string())
            .await
            .unwrap();
        let (path, _) = matches.split_once(":1:").unwrap();
        let args = serde_json::json!({"path":path});
        let output = registry
            .dispatch(&ctx, "read", &args.to_string())
            .await
            .unwrap();
        assert!(output.contains("needle"), "{output}");
    }
}

#[tokio::test]
async fn list_dir_reports_only_actual_truncation() {
    let fixture = Fixture::new();
    let ctx = fixture.context();
    let mut registry = Registry::new();
    registry.register(Arc::new(ListDir)).unwrap();
    for i in 0..500 {
        fs::write(fixture.0.join(format!("{i:03}.txt")), []).unwrap();
    }
    let full = registry
        .dispatch(&ctx, "list_dir", r#"{"path":"."}"#)
        .await
        .unwrap();
    assert!(full.contains("499.txt") && !full.contains("truncated"));
    fs::write(fixture.0.join("500.txt"), []).unwrap();
    let truncated = registry
        .dispatch(&ctx, "list_dir", r#"{"path":"."}"#)
        .await
        .unwrap();
    assert!(truncated.contains("truncated after 500") && !truncated.contains("500.txt"));
}

#[tokio::test]
async fn invalid_text_and_output_elision_do_not_create_complete_observations() {
    let fixture = Fixture::new();
    let binary = fixture.0.join("binary");
    let invalid = fixture.0.join("invalid");
    let large = fixture.0.join("large");
    fs::write(&binary, b"line\0\n").unwrap();
    fs::write(&invalid, b"line\xff\n").unwrap();
    fs::write(&large, ("你".repeat(100) + "\n").repeat(240)).unwrap();
    let ctx = fixture.context();
    let store = Arc::new(Store::new());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(ReadFile::new(store.clone(), 200, 128 * 1024)))
        .unwrap();
    for (name, path) in [("binary", binary), ("invalid", invalid)] {
        let error = registry
            .dispatch(&ctx, "read", &format!(r#"{{"path":"{name}"}}"#))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("binary or invalid UTF-8"));
        assert_eq!(store.plan(&path).status, Status::Unseen);
    }
    let output = registry
        .dispatch(&ctx, "read", r#"{"path":"large"}"#)
        .await
        .unwrap();
    assert!(output.contains("EOF at line 240"));
    assert!(output.contains("read output elided"));
    assert!(output.len() <= 64 * 1024);
    assert_eq!(store.plan(&large).status, Status::Elided);
}

#[cfg(unix)]
#[tokio::test]
async fn recursive_analysis_skips_links_and_rejects_external_roots() {
    let fixture = Fixture::new();
    let outside = Fixture::new();
    fs::write(outside.0.join("unseen.txt"), "confidential marker").unwrap();
    std::os::unix::fs::symlink(&outside.0, fixture.0.join("shortcut")).unwrap();
    let ctx = fixture.context();
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let mut registry = Registry::new();
    registry.register(Arc::new(Grep)).unwrap();
    registry.register(Arc::new(ListDir)).unwrap();
    let listing = registry
        .dispatch(&ctx, "list_dir", r#"{"path":".","depth":3}"#)
        .await
        .unwrap();
    assert!(!listing.contains("shortcut"));
    let scoped = registry
        .dispatch(&ctx, "grep", r#"{"path":".","pattern":"marker"}"#)
        .await
        .unwrap();
    assert!(scoped.contains("no matches"));
    let denied = registry
        .dispatch(&ctx, "grep", r#"{"path":"shortcut","pattern":"marker"}"#)
        .await
        .unwrap_err();
    assert!(denied.is_denied());
    assert!(!denied.to_string().contains("confidential marker"));
}
