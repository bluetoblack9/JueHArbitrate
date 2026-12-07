use std::path::PathBuf;

use arbitrate_core::paths::Paths;
use serde::{Deserialize, Serialize};

use super::types::{read_json, write_json};
use super::{MemoryError, SCHEMA_VERSION, SECS_PER_DAY};

pub const DEFAULT_DREAM_EVERY_SESSIONS: u64 = 20;
pub const DEFAULT_DREAM_EVERY_DAYS: u64 = 14;
pub const ENV_AUTO_DREAM: &str = "SEEK_AUTO_DREAM";
pub const ENV_AUTO_DREAM_SESSIONS: &str = "SEEK_AUTO_DREAM_SESSIONS";
pub const ENV_AUTO_DREAM_DAYS: &str = "SEEK_AUTO_DREAM_DAYS";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamState {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_dream_at: Option<i64>,
    #[serde(default)]
    pub sessions_since_dream: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueResult {
    pub due: bool,
    pub sessions_trigger: bool,
    pub days_trigger: bool,
    pub session_cap: u64,
    pub day_cap: u64,
    pub sessions_seen: u64,
    pub since_last_dream_secs: i64,
}

impl DreamState {
    pub fn path(paths: &Paths) -> PathBuf {
        paths.root().join("dream-state.json")
    }

    pub fn load(paths: &Paths) -> Result<Self, MemoryError> {
        Ok(read_json(&Self::path(paths))?.unwrap_or(Self {
            schema_version: SCHEMA_VERSION,
            last_dream_at: None,
            sessions_since_dream: 0,
        }))
    }

    pub fn save(&self, paths: &Paths) -> Result<(), MemoryError> {
        write_json(
            &Self::path(paths),
            &Self {
                schema_version: SCHEMA_VERSION,
                ..self.clone()
            },
        )
    }

    pub fn is_due(&self, now: i64) -> DueResult {
        let sessions = std::env::var(ENV_AUTO_DREAM_SESSIONS).ok();
        let days = std::env::var(ENV_AUTO_DREAM_DAYS).ok();
        self.is_due_with_caps(
            now,
            parse_cap(sessions.as_deref(), DEFAULT_DREAM_EVERY_SESSIONS),
            parse_cap(days.as_deref(), DEFAULT_DREAM_EVERY_DAYS),
        )
    }

    pub fn is_due_with_caps(&self, now: i64, session_cap: u64, day_cap: u64) -> DueResult {
        let since_last_dream_secs = self
            .last_dream_at
            .map_or(0, |last| now.saturating_sub(last));
        let sessions_trigger = self.sessions_since_dream >= session_cap;
        let days_trigger = self.last_dream_at.is_some_and(|last| {
            i128::from(now) - i128::from(last) >= i128::from(day_cap) * i128::from(SECS_PER_DAY)
        });
        DueResult {
            due: sessions_trigger || days_trigger,
            sessions_trigger,
            days_trigger,
            session_cap,
            day_cap,
            sessions_seen: self.sessions_since_dream,
            since_last_dream_secs,
        }
    }
}

fn parse_cap(value: Option<&str>, fallback: u64) -> u64 {
    value
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&cap| cap > 0)
        .unwrap_or(fallback)
}

pub fn auto_dream_enabled_from(val: Option<&str>) -> bool {
    matches!(
        val.unwrap_or_default().trim().to_ascii_lowercase().as_str(),
        "" | "1" | "true" | "yes" | "on"
    )
}

pub fn auto_dream_enabled() -> bool {
    auto_dream_enabled_from(std::env::var(ENV_AUTO_DREAM).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::fs_atomic::opaque_hex_token_32;

    use super::*;

    struct StateDir(PathBuf);

    impl Drop for StateDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn dream_state_round_trips_and_refuses_to_reset_invalid_files() {
        let dir = StateDir(std::env::temp_dir().join(opaque_hex_token_32().unwrap()));
        let paths = Paths::from_root(&dir.0);
        let path = DreamState::path(&paths);
        let mut state = DreamState::load(&paths).unwrap();
        assert_eq!(
            (
                state.schema_version,
                state.last_dream_at,
                state.sessions_since_dream
            ),
            (1, None, 0)
        );
        assert!(!dir.0.exists());
        state.save(&paths).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("last_dream_at"));

        state.last_dream_at = Some(12);
        state.sessions_since_dream = 4;
        state.save(&paths).unwrap();
        assert_eq!(DreamState::load(&paths).unwrap(), state);

        for (payload, expected) in [
            (r#"{"sessions_since_dream":4}"#, "missing"),
            (r#"{"schema_version":8}"#, "version"),
            (r#"{"schema_version":null}"#, "corrupt"),
            (
                r#"{"schema_version":1,"last_dream_at":"yesterday"}"#,
                "corrupt",
            ),
            ("{", "corrupt"),
        ] {
            fs::write(&path, payload).unwrap();
            let result = DreamState::load(&paths);
            match expected {
                "missing" => assert!(matches!(
                    result,
                    Err(MemoryError::MissingSchemaVersion { .. })
                )),
                "version" => assert!(matches!(
                    result,
                    Err(MemoryError::InvalidSchemaVersion { found: 8, .. })
                )),
                _ => assert!(matches!(result, Err(MemoryError::CorruptJson { .. }))),
            }
            assert_eq!(fs::read_to_string(&path).unwrap(), payload);
        }
    }

    #[test]
    fn cadence_uses_both_triggers_and_ignores_days_before_first_dream() {
        let mut state = DreamState {
            schema_version: 1,
            last_dream_at: None,
            sessions_since_dream: 19,
        };
        let undecided = state.is_due_with_caps(i64::MAX, 20, 14);
        assert_eq!(
            undecided,
            DueResult {
                due: false,
                sessions_trigger: false,
                days_trigger: false,
                session_cap: 20,
                day_cap: 14,
                sessions_seen: 19,
                since_last_dream_secs: 0,
            }
        );
        state.sessions_since_dream = 20;
        let sessions = state.is_due_with_caps(10, 20, 14);
        assert!(sessions.due && sessions.sessions_trigger && !sessions.days_trigger);

        state.sessions_since_dream = 19;
        state.last_dream_at = Some(1);
        assert!(!state.is_due_with_caps(1_209_600, 20, 14).due);
        let days = state.is_due_with_caps(1_209_601, 20, 14);
        assert!(days.due && !days.sessions_trigger && days.days_trigger);
        assert_eq!(days.since_last_dream_secs, 1_209_600);
        assert!(!state.is_due_with_caps(0, 20, 14).due);

        state.sessions_since_dream = 20;
        let both = state.is_due_with_caps(1_209_601, 20, 14);
        assert!(both.due && both.sessions_trigger && both.days_trigger);
        assert!(!state.is_due_with_caps(i64::MAX, u64::MAX, u64::MAX).due);
    }

    #[test]
    fn cadence_environment_parsing_requires_positive_caps_and_matches_truthy_values() {
        for input in [
            None,
            Some(""),
            Some("0"),
            Some("-1"),
            Some("1.5"),
            Some(" 8"),
            Some("broken"),
        ] {
            assert_eq!(parse_cap(input, 14), 14, "{input:?}");
        }
        assert_eq!(parse_cap(Some("8"), 14), 8);
        for input in [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("TRUE"),
            Some(" Yes "),
            Some("On"),
        ] {
            assert!(auto_dream_enabled_from(input), "{input:?}");
        }
        for input in ["0", "off", "no", "false", "custom"] {
            assert!(!auto_dream_enabled_from(Some(input)), "{input}");
        }
    }
}
