//! Registration and shared read-only access for the asset RPC methods.

mod hooks;
mod memory;
mod project;
mod session;
mod stats;

use std::{
    fmt::Display,
    fs, io,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use arbitrate_core::paths::Paths;
use arbitrate_state::{
    atomic::format_rfc3339_utc,
    session::{SessionInfo, Store},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json, value::RawValue};

use super::{
    CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_MEMORY_NOT_FOUND, CODE_PROJECT_NOT_FOUND,
    Registry, RpcError,
};

/// Registers the asset methods with lazily resolved paths and sessions repositories.
pub fn register_all(registry: &mut Registry) {
    register_families(registry, None);
}

/// Registers the asset methods using explicit paths and an existing sessions directory.
pub fn register_all_with(registry: &mut Registry, paths: Paths, store: Store) {
    register_families(registry, Some((paths, store)));
}

fn register_families(registry: &mut Registry, roots: Option<(Paths, Store)>) {
    let roots = roots.map(Arc::new);
    let family = || {
        Assets(Arc::new(Family {
            roots: roots.clone(),
            paths: OnceLock::new(),
            store: OnceLock::new(),
            observed_dir: AtomicBool::new(false),
        }))
    };
    session::register(registry, family());
    memory::register(registry, family());
    project::register(registry, family());
    hooks::register(registry, family());
    stats::register(registry, family());
}

#[derive(Clone)]
struct Assets(Arc<Family>);

struct Family {
    roots: Option<Arc<(Paths, Store)>>,
    paths: OnceLock<Result<Paths, RpcError>>,
    store: OnceLock<Result<Store, RpcError>>,
    observed_dir: AtomicBool,
}

impl Assets {
    fn paths(&self) -> Result<&Paths, RpcError> {
        self.0
            .paths
            .get_or_init(|| match self.0.roots.as_deref() {
                Some((paths, _)) => Ok(Paths::from_root(paths.root())),
                None => Paths::resolve().map_err(internal),
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn store(&self) -> Result<&Store, RpcError> {
        let store = self
            .0
            .store
            .get_or_init(|| {
                let store = match self.0.roots.as_deref() {
                    Some((_, store)) => store.clone(),
                    None => Store::resolve().map_err(internal)?,
                };
                self.probe_store(&store)?;
                Ok(store)
            })
            .as_ref()
            .map_err(Clone::clone)?;
        if !self.0.observed_dir.load(Ordering::Relaxed) {
            self.probe_store(store)?;
        }
        Ok(store)
    }

    fn probe_store(&self, store: &Store) -> Result<(), RpcError> {
        match fs::read_dir(store.dir()) {
            Ok(_) => {
                self.0.observed_dir.store(true, Ordering::Relaxed);
                Ok(())
            }
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    && self.0.roots.is_none()
                    && !self.0.observed_dir.load(Ordering::Relaxed) =>
            {
                verify_missing_root(store)
            }
            Err(err) => Err(internal(format!(
                "read sessions directory {}: {err}",
                store.dir().display()
            ))),
        }
    }

    fn list_sessions(&self) -> Result<Vec<SessionInfo>, RpcError> {
        let store = self.store()?;
        self.probe_store(store)?;
        let (sessions, _) = store.list().map_err(internal)?;
        // Store::list tolerates a missing root. Check empty results in case the
        // directory disappeared after the first probe.
        if sessions.is_empty() {
            self.probe_store(store)?;
        }
        Ok(sessions)
    }
}

type AssetHandler = fn(&Assets, Option<&RawValue>) -> Result<Value, RpcError>;

fn register(registry: &mut Registry, name: &str, assets: &Assets, handler: AssetHandler) {
    let assets = assets.clone();
    registry.register(
        name,
        Arc::new(move |params| {
            let assets = assets.clone();
            Box::pin(async move {
                tokio::task::spawn_blocking(move || handler(&assets, params.as_deref()))
                    .await
                    .map_err(internal)?
            })
        }),
    );
}

fn decode<T: DeserializeOwned + Default>(params: Option<&RawValue>) -> Result<T, RpcError> {
    match params.map(RawValue::get) {
        None | Some("null") => Ok(T::default()),
        Some(object) if object.starts_with('{') => serde_json::from_str(object).map_err(invalid),
        Some(_) => Err(invalid("params must be an object")),
    }
}

fn invalid(error: impl Display) -> RpcError {
    RpcError::new(CODE_INVALID_PARAMS, error.to_string())
}

fn internal(error: impl Display) -> RpcError {
    RpcError::new(CODE_INTERNAL_ERROR, error.to_string())
}

pub(super) fn timestamp(seconds: i64) -> Result<String, RpcError> {
    let value = format_rfc3339_utc(seconds);
    if value.starts_with("Unix seconds: ") {
        return Err(internal(format!(
            "timestamp outside RFC3339 year range: {seconds}"
        )));
    }
    Ok(value)
}

fn validate_project_id(id: &str) -> Result<(), RpcError> {
    if id.is_empty()
        || (id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    {
        return Ok(());
    }
    Err(invalid(format!("invalid project_id {id:?}")))
}

fn project_not_found(project_id: &str) -> RpcError {
    RpcError::with_data(
        CODE_PROJECT_NOT_FOUND,
        format!("project {project_id:?} not found"),
        json!({"project_id": project_id}),
    )
}

fn memory_not_found(project_id: &str, name: &str) -> RpcError {
    RpcError::with_data(
        CODE_MEMORY_NOT_FOUND,
        format!("memory {name:?} not found"),
        json!({"project_id": project_id, "name": name}),
    )
}

// Windows may classify a path beneath a regular file as NotFound.
fn verify_missing_root(store: &Store) -> Result<(), RpcError> {
    for path in store
        .dir()
        .ancestors()
        .skip(1)
        .filter(|p| !p.as_os_str().is_empty())
    {
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => break,
            Ok(_) => return Err(internal(format!("{} is not a directory", path.display()))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(internal(format!(
                    "read directory {}: {err}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}
