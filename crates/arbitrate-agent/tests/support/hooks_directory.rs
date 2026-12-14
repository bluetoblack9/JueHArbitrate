use std::path::{Path, PathBuf};

pub struct Directory(PathBuf);

impl Directory {
    pub fn new() -> Self {
        let suffix = arbitrate_state::atomic::random_bytes_8().unwrap();
        let path = std::env::temp_dir().join(format!(
            "arbitrate-hooks-{:016x}",
            u64::from_le_bytes(suffix)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
