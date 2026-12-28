//! Subprocess specification contract and default `arbitrate` launcher builder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::bgjob::SpawnSpec;

use super::env::{load_env_file, merge_env};
use super::job::Job;

/// Injectable subprocess builder `(job, run_id) -> Result<SpawnSpec, String>`.
pub type SubprocessFn = Arc<dyn Fn(&Job, &str) -> Result<SpawnSpec, String> + Send + Sync>;

/// Builds the default `SpawnSpec` for a scheduled or triggered job:
/// - `autopilot > goal > plain` argument mapping, always forwarding `--no-cron-tick`
/// - optional `cwd` from non-empty `job.project_root`
/// - explicit `env` composed via `merge_env(base_env, load_env_file(env_overlay_path)?)`
///   without `core::childenv` scrubbing so scheduler-provided API keys reach child `arbitrate`.
pub fn default_subprocess_spec(
    bin: &Path,
    env_overlay_path: &Path,
    base_env: &[(String, String)],
    job: &Job,
) -> Result<SpawnSpec, String> {
    let args = if job.autopilot {
        vec![
            "--no-cron-tick".into(),
            "autopilot".into(),
            "run".into(),
            job.prompt.clone(),
        ]
    } else if job.goal {
        vec![
            "--no-cron-tick".into(),
            "goal".into(),
            "run".into(),
            job.prompt.clone(),
        ]
    } else {
        let mut args = vec![
            "-p".into(),
            job.prompt.clone(),
            "--no-save".into(),
            "--no-cron-tick".into(),
        ];
        if job.yolo {
            args.push("--yolo".into());
        }
        args
    };

    let cwd = if job.project_root.is_empty() {
        None
    } else {
        Some(PathBuf::from(&job.project_root))
    };

    let overlay = load_env_file(env_overlay_path)
        .map_err(|err| format!("routines: load env overlay: {err}"))?;
    // Filter OS pseudo-entries such as Windows hidden drive-cwd vars (`=C:`, `=::`)
    // that would fail `valid_launch` while preserving all real environment variables.
    let sanitized_base: Vec<(String, String)> = base_env
        .iter()
        .filter(|(k, v)| !k.is_empty() && !k.contains(['=', '\0']) && !v.contains('\0'))
        .cloned()
        .collect();
    let env = merge_env(&sanitized_base, overlay.as_ref());

    Ok(SpawnSpec {
        program: bin.to_path_buf(),
        args,
        cwd,
        env: Some(env),
    })
}
