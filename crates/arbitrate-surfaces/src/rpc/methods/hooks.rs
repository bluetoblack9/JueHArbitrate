use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io;
use std::path::Path;

use arbitrate_agent::hooksconfig::{AuditEntry, AuditLog, Config, Source};
use arbitrate_core::paths::{project_hooks_toml, project_id};
use arbitrate_tools::routines::trigger::parse_rfc3339_to_unix_secs;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

use super::project::{ProjectParams, find};
use super::{
    Assets, decode, internal, invalid, project_not_found, register as register_method, timestamp,
    validate_project_id,
};
use crate::rpc::{Registry, RpcError};

pub(super) fn register(registry: &mut Registry, assets: Assets) {
    register_method(registry, "hooks/list", &assets, list);
    register_method(registry, "hooks/audit/tail", &assets, audit_tail);
}

fn list(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: ProjectParams = decode(params)?;
    let id = params.project_id.as_deref().unwrap_or_default();
    let project = match find(assets, id)? {
        Some(project) => {
            let root = project.abs_path();
            if root.is_empty() {
                Config::default()
            } else {
                load_config(&project_hooks_toml(Path::new(&root)), Source::Project)?
            }
        }
        None if id.is_empty() => Config::default(),
        None => return Err(project_not_found(id)),
    };
    let user = load_config(&assets.paths()?.user_hooks_toml(), Source::User)?;
    let hooks: Vec<_> = Config::merge(project, user)
        .summaries()
        .into_iter()
        .map(|hook| {
            json!({
                "name": hook.name,
                "event": hook.event,
                "command": hook.command,
                "source": hook.source.as_str(),
                "tool": hook.tool,
                "timeout_ms": hook.timeout_ms,
            })
        })
        .collect();
    Ok(json!({"hooks":hooks}))
}

fn load_config(path: &Path, source: Source) -> Result<Config, RpcError> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(error) => return Err(internal(format!("{}: {error}", path.display()))),
    };
    Config::decode(&bytes, source)
        .map(|(config, _warnings)| config)
        .map_err(|error| internal(format!("{}: {error}", path.display())))
}

#[derive(Default, Deserialize)]
struct AuditParams {
    from_ts: Option<String>,
    project_id: Option<String>,
    limit: Option<usize>,
    follow: Option<bool>,
}

#[derive(Serialize)]
struct AuditResultEntry {
    ts: String,
    #[serde(flatten)]
    entry: AuditEntry,
}

fn audit_tail(assets: &Assets, params: Option<&RawValue>) -> Result<Value, RpcError> {
    let params: AuditParams = decode(params)?;
    if params.follow == Some(true) {
        return Err(invalid("follow=true is unavailable for one-shot RPC"));
    }
    let cutoff = params
        .from_ts
        .as_deref()
        .filter(|time| !time.is_empty())
        .map(parse_cutoff)
        .transpose()?;
    let limit = params.limit.unwrap_or(100);
    if !(1..=1000).contains(&limit) {
        return Err(invalid("limit must be in 1..=1000"));
    }
    let id = params.project_id.as_deref().unwrap_or_default();
    validate_project_id(id)?;
    let store = (!id.is_empty()).then(|| assets.store()).transpose()?;
    let mut verdicts = HashMap::new();
    let mut tail = VecDeque::with_capacity(limit);
    let paths = assets.paths()?;
    let log = AuditLog::with_clock(paths, arbitrate_state::atomic::unix_now_secs);
    log.browse(|row| {
        if cutoff.is_some_and(|cutoff| row.ts < cutoff) {
            return;
        }
        if let Some(store) = store {
            let matched = verdicts
                .entry(row.entry.session_id.clone())
                .or_insert_with(|| {
                    !row.entry.session_id.is_empty()
                        && store
                            .load_header(&row.entry.session_id)
                            .is_ok_and(|header| {
                                !header.cwd.is_empty() && project_id(Path::new(&header.cwd)) == id
                            })
                });
            if !*matched {
                return;
            }
        }
        if tail.len() == limit {
            tail.pop_front();
        }
        tail.push_back(row);
    })
    .map_err(internal)?;
    let rows = tail
        .into_iter()
        .map(|row| {
            Ok(AuditResultEntry {
                ts: timestamp(row.ts)?,
                entry: row.entry,
            })
        })
        .collect::<Result<Vec<_>, RpcError>>()?;
    Ok(json!({"entries":rows}))
}

fn parse_cutoff(time: &str) -> Result<i64, RpcError> {
    if time.as_bytes().get(10) == Some(&b' ') {
        return Err(invalid("from_ts requires an RFC3339 timestamp"));
    }
    let secs = parse_rfc3339_to_unix_secs(time).map_err(invalid)?;
    let fractional = time
        .get(19..)
        .and_then(|suffix| suffix.strip_prefix('.'))
        .is_some_and(|suffix| {
            suffix
                .bytes()
                .take_while(u8::is_ascii_digit)
                .any(|byte| byte != b'0')
        });
    // Audit timestamps have whole-second precision. Round a fractional cutoff up.
    Ok(secs + i64::from(fractional))
}
