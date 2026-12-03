use std::path::Path;
use std::sync::Arc;

use arbitrate_state::checkpoint::{ActionSummary, ChangeKind};
use arbitrate_state::skillmgr::{
    FetchError, GitFetchRequest, GitFetchResult, GitFetcher, TarballFetcher,
};

struct StubFetcher;

impl TarballFetcher for StubFetcher {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        if url.starts_with("https://") {
            Ok(b"stub-archive".to_vec())
        } else {
            Err(FetchError::new("unsupported scheme"))
        }
    }
}

impl GitFetcher for StubFetcher {
    fn fetch_repo(&self, request: &GitFetchRequest) -> Result<GitFetchResult, FetchError> {
        Ok(GitFetchResult {
            checkout_dir: request.dest_dir.clone(),
            resolved_commit: "0123456789abcdef".into(),
        })
    }
}

#[test]
fn state_decoupling_traits_are_object_safe_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<ActionSummary>();
    assert_send_sync::<Arc<dyn TarballFetcher>>();
    assert_send_sync::<Arc<dyn GitFetcher>>();

    let summary = ActionSummary {
        kind: ChangeKind::Edit,
        label: "edit src/lib.rs".into(),
    };
    let json = serde_json::to_string(&summary).unwrap();
    let decoded: ActionSummary = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, summary);

    let fetcher: Arc<dyn TarballFetcher> = Arc::new(StubFetcher);
    assert_eq!(
        fetcher
            .fetch("https://example.invalid/skill.tar.gz")
            .unwrap(),
        b"stub-archive"
    );
    assert!(
        fetcher
            .fetch("http://example.invalid/skill.tar.gz")
            .is_err()
    );

    let git: Arc<dyn GitFetcher> = Arc::new(StubFetcher);
    let result = git
        .fetch_repo(&GitFetchRequest {
            url: "https://example.invalid/repo.git".into(),
            subpath: Some("skills/demo".into()),
            dest_dir: Path::new("/tmp/stage").to_path_buf(),
        })
        .unwrap();
    assert_eq!(result.resolved_commit, "0123456789abcdef");
}
