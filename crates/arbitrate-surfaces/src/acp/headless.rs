//! Headless-lane configuration for `arbitrate acp`.
//!
//! Because top-level flag parsing stops at the `"acp"` positional verb,
//! trailing flags cannot reach this lane. Behaviour knobs therefore arrive as
//! `SEEK_ACP_*` environment variables and are strictly scoped to the ACP lane
//! at the CLI call site so they never silently redirect TUI or print runs.

/// Opt-in environment variable elevating the ACP lane from `Preference::Deny`
/// to `Preference::Yolo` (with the no-remote command guard mounted on parent
/// and subagent `bash` tools).
pub const YOLO_ENV_VAR: &str = "SEEK_ACP_YOLO";

/// Startup provider pin for the ACP lane (`flag > SEEK_ACP_PROVIDER > auto`).
pub const PROVIDER_ENV_VAR: &str = "SEEK_ACP_PROVIDER";

/// Startup model pin for the ACP lane (`flag > SEEK_ACP_MODEL > auto`).
pub const MODEL_ENV_VAR: &str = "SEEK_ACP_MODEL";

/// Reports whether [`YOLO_ENV_VAR`] asks the ACP lane to run with `Preference::Yolo`.
///
/// Truthy values (case-insensitive, whitespace-trimmed): `"1"`, `"true"`, `"yes"`, `"on"`.
pub fn yolo_from_env<F>(getenv: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    getenv(YOLO_ENV_VAR).is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Resolves startup `(provider, model)` pins from [`PROVIDER_ENV_VAR`] and [`MODEL_ENV_VAR`].
///
/// Both are plain names trimmed of surrounding whitespace (no truthiness parsing);
/// unset or whitespace-only values return `""`.
pub fn provider_model_from_env<F>(getenv: F) -> (String, String)
where
    F: Fn(&str) -> Option<String>,
{
    let provider = getenv(PROVIDER_ENV_VAR)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let model = getenv(MODEL_ENV_VAR)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    (provider, model)
}
