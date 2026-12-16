use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use arbitrate_core::{budget, pricing};

use super::{CatalogClient, CatalogError, Row, Snapshot, embedded, save_cached};

/// One catalogue publisher per process. Share it by cloning the handle.
#[derive(Clone)]
pub struct Catalogue {
    inner: Arc<CatalogueInner>,
}

struct CatalogueInner {
    publish: Mutex<()>,
    snapshot: RwLock<Snapshot>,
}

static CATALOGUE: LazyLock<Arc<CatalogueInner>> = LazyLock::new(|| {
    Arc::new(CatalogueInner {
        publish: Mutex::new(()),
        snapshot: RwLock::new(embedded()),
    })
});

impl Default for Catalogue {
    fn default() -> Self {
        Self::new()
    }
}

impl Catalogue {
    /// Access the process catalogue, initially seeded from embedded model data.
    pub fn new() -> Self {
        Self {
            inner: Arc::clone(&CATALOGUE),
        }
    }

    /// Replace the current snapshot and overrides when the snapshot has models.
    pub fn install(&self, snapshot: Snapshot) -> bool {
        self.publish(snapshot, None)
    }

    pub fn rows(&self) -> Vec<Row> {
        self.inner.snapshot.read().unwrap().rows()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.snapshot.read().unwrap().clone()
    }

    /// Fetch before publishing. Persist successful refreshes when a path is supplied.
    pub async fn refresh(
        &self,
        client: &CatalogClient,
        api_key: &str,
        cache_path: Option<&Path>,
    ) -> Result<usize, CatalogError> {
        self.refresh_until(client, api_key, cache_path, std::future::pending())
            .await
            .map(|count| count.expect("pending never cancels"))
    }

    /// Cancellation applies only to fetching. Once publication starts, join it.
    pub async fn refresh_until<F>(
        &self,
        client: &CatalogClient,
        api_key: &str,
        cache_path: Option<&Path>,
        cancelled: F,
    ) -> Result<Option<usize>, CatalogError>
    where
        F: std::future::Future<Output = ()>,
    {
        let snapshot = tokio::select! {
            biased;
            _ = cancelled => return Ok(None),
            result = client.fetch(api_key) => result?,
        };
        let count = snapshot.models.len();
        let catalogue = self.clone();
        let path = cache_path.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            catalogue.publish(snapshot, path.as_deref());
            Some(count)
        })
        .await
        .map_err(CatalogError::BackgroundTask)
    }

    fn publish(&self, snapshot: Snapshot, cache_path: Option<&Path>) -> bool {
        if snapshot.models.is_empty() {
            return false;
        }

        let mut rates = BTreeMap::new();
        let mut limits = BTreeMap::new();
        for model in &snapshot.models {
            if model.id.is_empty()
                || matches!(
                    model.id.as_str(),
                    pricing::MODEL_V41_FLASH | pricing::MODEL_V4_PRO | pricing::MODEL_GLM_53
                )
            {
                continue;
            }
            if [
                model.input_per_mtok,
                model.hit_per_mtok,
                model.output_per_mtok,
            ]
            .into_iter()
            .all(f64::is_finite)
            {
                rates.insert(
                    model.id.clone(),
                    pricing::ModelPricing {
                        input_miss_per_mtok: model.input_per_mtok,
                        input_hit_per_mtok: model.hit_per_mtok,
                        output_per_mtok: model.output_per_mtok,
                        // set_model_rates forces flat pricing for every accepted card.
                        no_off_peak_discount: false,
                    },
                );
            }
            if model.context > 0 {
                limits.insert(model.id.clone(), model.context);
            }
        }
        let cached = cache_path.map(|path| (path, snapshot.clone()));

        let _publish = self.inner.publish.lock().unwrap();
        {
            let mut current = self.inner.snapshot.write().unwrap();
            pricing::set_model_rates(rates);
            budget::set_limits(limits);
            *current = snapshot;
        }
        // The snapshot guard has been released. Keep the publisher ordered through
        // the cache write while allowing rows/snapshot readers to continue.
        if let Some((path, snapshot)) = cached {
            let _ = save_cached(path, &snapshot);
        }
        true
    }
}
