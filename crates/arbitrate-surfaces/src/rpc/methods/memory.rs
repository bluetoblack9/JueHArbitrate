use std::cmp::Reverse;

use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};

use super::project::{ProjectParams, projects as load_projects, resolve};
use super::{Assets, decode, invalid, memory_not_found, register as register_method, timestamp};
use crate::rpc::{Registry, RpcError};

pub(super) fn register(registry: &mut Registry, assets: Assets) {
    register_method(registry, "memory/projects", &assets, projects);
    register_method(registry, "memory/list", &assets, list);
    register_method(registry, "memory/get", &assets, get);
}

fn projects(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    decode::<ProjectParams>(params)?;
    let mut projects = load_projects(assets)?;
    projects.sort_by_cached_key(|project| Reverse(project.manifest().updated_at));
    let rows = projects
        .iter()
        .map(|project| {
            let manifest = project.manifest();
            Ok(json!({
                "project_id": project.id(),
                "root": manifest.abs_path,
                "last_active_at": timestamp(manifest.updated_at)?,
                "memories": project.entries().len(),
            }))
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    Ok(json!({"projects":rows}))
}

fn list(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: ProjectParams = decode(params)?;
    let project = resolve(assets, params.project_id.as_deref().unwrap_or_default())?;
    let mut entries = project.entries();
    entries.sort_by(|left, right| left.name.cmp(&right.name));
    let rows = entries
        .iter()
        .map(|entry| {
            let mut row = json!({
                "name": entry.name,
                "tagline": entry.tagline,
                "updated_at": timestamp(entry.updated_at)?,
            });
            flags(&mut row, entry.pinned, entry.is_stale());
            Ok(row)
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    Ok(json!({"memories":rows}))
}

#[derive(Default, Deserialize)]
struct GetParams {
    project_id: Option<String>,
    name: Option<String>,
}

fn get(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: GetParams = decode(params)?;
    let name = params.name.as_deref().unwrap_or_default();
    if name.is_empty() {
        return Err(invalid("name is required"));
    }
    let project = resolve(assets, params.project_id.as_deref().unwrap_or_default())?;
    let entry = project
        .get(name)
        .ok_or_else(|| memory_not_found(project.id(), name))?;
    let mut row = json!({
        "name": entry.name,
        "tagline": entry.tagline,
        "content": entry.content,
        "tags": entry.tags,
        "created_at": timestamp(entry.created_at)?,
        "updated_at": timestamp(entry.updated_at)?,
        "last_recalled_at": timestamp(entry.last_recalled_at)?,
        "recall_count": entry.recall_count,
    });
    flags(&mut row, entry.pinned, entry.is_stale());
    if entry.auto_sourced {
        row["auto_sourced"] = json!(true);
    }
    Ok(row)
}

fn flags(row: &mut Value, pinned: bool, stale: bool) {
    if pinned {
        row["pinned"] = json!(true);
    }
    if stale {
        row["stale"] = json!(true);
    }
}
