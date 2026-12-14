use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use arbitrate_core::paths::Paths;
use arbitrate_state::memory::ProjectMemory;

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

pub struct Fixture {
    pub root: PathBuf,
    pub paths: Paths,
    pub cwd: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        let id = NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "arbitrate-agent-memory-{}-{id}",
            std::process::id()
        ));
        let cwd = root.join("project");
        fs::create_dir_all(&cwd).unwrap();
        let paths = Paths::from_root(root.join("data"));
        Self { root, paths, cwd }
    }

    pub fn open(&self, now: i64) -> ProjectMemory {
        ProjectMemory::load_or_create(&self.paths, &self.cwd, now).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
