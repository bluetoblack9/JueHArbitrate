#[path = "skill_and_mgr/archive_cases.rs"]
mod archive_cases;
#[path = "skill_and_mgr/draft_cases.rs"]
mod draft_cases;
#[path = "skill_and_mgr/manage_cases.rs"]
mod manage_cases;

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-skill-manager-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&dir).unwrap())
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
