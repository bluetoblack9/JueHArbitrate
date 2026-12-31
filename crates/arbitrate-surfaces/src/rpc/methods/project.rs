use std::cmp::Reverse;
use std::collections::HashMap;
use std::path::Path;

use arbitrate_core::paths::{project_hooks_toml, project_id};
use arbitrate_state::memory::ProjectMemory;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use super::{
    Assets, decode, internal, invalid, project_not_found, register as register_method, timestamp,
    validate_project_id,
};
use crate::rpc::{Registry, RpcError};

#[derive(Default, Deserialize)]
pub(super) struct ProjectParams {
    pub(super) project_id: Option<String>,
}

#[derive(Default, Deserialize)]
struct ListParams {}

pub(super) fn register(registry: &mut Registry, assets: Assets) {
    register_method(registry, "project/list", &assets, list);
    register_method(registry, "project/get", &assets, get);
}

pub(super) fn projects(assets: &Assets) -> Result<Vec<ProjectMemory>, RpcError> {
    ProjectMemory::browse_projects(assets.paths()?).map_err(internal)
}

pub(super) fn find(assets: &Assets, id: &str) -> Result<Option<ProjectMemory>, RpcError> {
    validate_project_id(id)?;
    let projects = projects(assets)?;
    if id.is_empty() {
        Ok(projects
            .into_iter()
            .min_by_key(|project| Reverse(project.manifest().updated_at)))
    } else {
        Ok(projects.into_iter().find(|project| project.id() == id))
    }
}

pub(super) fn resolve(assets: &Assets, id: &str) -> Result<ProjectMemory, RpcError> {
    find(assets, id)?.ok_or_else(|| project_not_found(id))
}

fn list(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    decode::<ListParams>(params)?;
    let projects = projects(assets)?;
    let counts = session_counts(assets)?;
    let rows = projects
        .iter()
        .map(|project| {
            let manifest = project.manifest();
            Ok(json!({
                "project_id": project.id(),
                "root": manifest.abs_path,
                "last_active_at": timestamp(manifest.updated_at)?,
                "memories": project.entries().len(),
                "sessions": counts.get(project.id()).copied().unwrap_or_default(),
            }))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    Ok(json!({"projects":rows}))
}

fn get(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: ProjectParams = decode(params)?;
    let id = params.project_id.as_deref().unwrap_or_default();
    if id.is_empty() {
        return Err(invalid("project_id is required"));
    }
    let project = resolve(assets, id)?;
    let manifest = project.manifest();
    let counts = session_counts(assets)?;
    let mut row = json!({
        "project_id": id,
        "root": manifest.abs_path,
        "first_seen": timestamp(manifest.created_at)?,
        "last_seen": timestamp(manifest.updated_at)?,
        "memories": project.entries().len(),
        "sessions": counts.get(id).copied().unwrap_or_default(),
    });
    if !manifest.abs_path.is_empty() {
        let root = Path::new(&manifest.abs_path);
        let agents = root.join("AGENTS.md");
        let hooks = project_hooks_toml(root);
        for (key, path) in [("agents_md_path", agents), ("hooks_toml_path", hooks)] {
            if path.exists() {
                row[key] = json!(path.to_string_lossy());
            }
        }
    }
    Ok(row)
}

fn session_counts(assets: &Assets) -> Result<HashMap<String, usize>, RpcError> {
    let mut counts = HashMap::new();
    for info in assets.list_sessions()? {
        if info.parent_id.is_empty() && !info.cwd.is_empty() {
            *counts.entry(project_id(Path::new(&info.cwd))).or_default() += 1;
        }
    }
    Ok(counts)
}
