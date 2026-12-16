use arbitrate_core::paths::Paths;
use arbitrate_llm::opencatalog::{self, CatalogClient, Catalogue};
use arbitrate_state::atomic::unix_now_secs;
use arbitrate_tools::cancel::CancelSource;
use tokio::task::JoinHandle;

pub struct Refresh(CancelSource, JoinHandle<()>);
impl Refresh {
    pub fn start(
        paths: &Paths,
        key: Option<String>,
        save: bool,
        injected: Option<CatalogClient>,
    ) -> Option<Self> {
        let key = key?;
        if !opencatalog::enabled() {
            return None;
        }
        let catalog = Catalogue::new();
        let path = opencatalog::cache_path(paths);
        let now = unix_now_secs() as u64;
        if let Some(snapshot) = opencatalog::load_cached(&path).filter(|s| s.usable(now)) {
            let fresh = snapshot.fresh(now);
            catalog.install(snapshot);
            if fresh {
                return None;
            }
        }
        let client = injected.or_else(|| opencatalog::default_client(true).ok())?;
        let (source, cancel) = CancelSource::new();
        let handle = tokio::spawn(async move {
            let _ = catalog
                .refresh_until(
                    &client,
                    &key,
                    save.then_some(path.as_path()),
                    cancel.cancelled(),
                )
                .await;
        });
        Some(Self(source, handle))
    }
    pub async fn finish(self) {
        self.0.cancel();
        if let Err(e) = self.1.await {
            eprintln!("catalogue: {e}")
        }
    }
}
