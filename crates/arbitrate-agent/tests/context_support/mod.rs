#[path = "../support/http.rs"]
mod http;

#[allow(unused_imports)]
pub use http::{MockHttp, Reply, body, deep, response};

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arbitrate_core::paths::Paths;
use arbitrate_deepseek::Client;

pub struct Project {
    dir: PathBuf,
    pub cwd: PathBuf,
    pub paths: Paths,
}

impl Project {
    pub fn new() -> Self {
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let sequence = SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-context-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        let cwd = dir.join("checkout");
        fs::create_dir(&cwd).unwrap();
        let cwd = fs::canonicalize(cwd).unwrap();
        let paths = Paths::from_root(dir.join(".arbitrate"));
        Self { dir, cwd, paths }
    }

    pub fn write(&self, path: &str, data: &[u8]) {
        fs::write(self.cwd.join(path), data).unwrap();
    }

    pub fn stored(&self) -> Vec<String> {
        fs::read_dir(self.paths.project_assets(&self.cwd))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

pub fn client(server: &MockHttp) -> Client {
    Client::with_options(
        "fixture-key".into(),
        format!("http://{}", server.addr).parse().unwrap(),
        Duration::from_secs(20),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap()
}

pub fn json(status: u16, body: serde_json::Value) -> Reply {
    Reply::Json {
        status,
        body: body.to_string(),
    }
}
