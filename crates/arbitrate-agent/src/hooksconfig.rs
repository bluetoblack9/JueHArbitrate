//! Shell hook configuration, trust, and audit persistence.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use arbitrate_tools::cancel::CancelSignal;

use crate::hooks::HookFuture;

mod audit;
mod gate;
mod private;
mod trust;

pub use audit::{AuditEntry, AuditLog, AuditQuery, AuditRow};
pub use gate::{ApproveProject, HookLoad, McpLoad, ProjectGate, TrustPreview};
pub use trust::{Scope, TrustListing, TrustRecord, TrustStore};

macro_rules! events {
    ($($variant:ident => $wire:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        pub enum Event {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl Event {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }
        }
    };
}

events! {
    PreTool => "pre_tool",
    PostTool => "post_tool",
    PrePrompt => "pre_prompt",
    SessionStart => "session_start",
    SessionEnd => "session_end",
    SubagentStart => "subagent_start",
    SubagentStop => "subagent_stop",
    Stop => "stop",
    PreCompact => "pre_compact",
    Notification => "notification",
    PrePromptInject => "pre_prompt_inject",
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    User,
    Project,
}

impl Source {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

impl Event {
    const fn is_tool(self) -> bool {
        matches!(self, Self::PreTool | Self::PostTool)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    pub source: Source,
    pub event: Event,
    pub name: String,
    pub command: String,
    pub tool: String,
    pub timeout_ms: u64,
    pub max_bytes: usize,
    pub skip_reason: Option<String>,
}

impl Hook {
    pub fn matches_tool(&self, name: &str) -> bool {
        matches!(self.tool.as_str(), "" | "*") || self.tool == name
    }
}

#[derive(Clone, Default, Debug)]
pub struct Config(BTreeMap<Event, Vec<Hook>>);

impl Config {
    /// Decodes one source and returns a warning for each rejected entry.
    pub fn decode(bytes: &[u8], source: Source) -> Result<(Self, Vec<String>), String> {
        let text = std::str::from_utf8(bytes).map_err(|err| err.to_string())?;
        let mut table: toml::Table = toml::from_str(text).map_err(|err| err.to_string())?;
        let mut config = Self::default();
        let mut warnings = Vec::new();
        for &event in Event::ALL {
            match table.remove(event.as_str()) {
                None => {}
                Some(toml::Value::Array(rows)) => {
                    for (index, row) in rows.into_iter().enumerate() {
                        match decode_hook(row, event, source) {
                            Ok(hook) => config.0.entry(event).or_default().push(hook),
                            Err(error) => {
                                warnings.push(format!("{}[{}]: {error}", event.as_str(), index + 1))
                            }
                        }
                    }
                }
                Some(_) => warnings.push(format!(
                    "{} must be an array of hook entries",
                    event.as_str()
                )),
            }
        }
        Ok((config, warnings))
    }

    /// Preserves both declaration order and same-name registrations.
    pub fn merge(mut project: Self, user: Self) -> Self {
        for (event, hooks) in user.0 {
            project.0.entry(event).or_default().extend(hooks);
        }
        project
    }

    pub fn hooks(&self, event: Event) -> &[Hook] {
        self.0.get(&event).map_or(&[], Vec::as_slice)
    }

    /// Returns the effective configuration in event and dispatch order.
    pub fn summaries(&self) -> Vec<Hook> {
        self.0.values().flatten().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Stable alphabetic order for the list display.
pub fn sort_by_name(hooks: &mut [Hook]) {
    hooks.sort_by(|left, right| left.name.cmp(&right.name));
}

#[derive(serde::Deserialize)]
struct HookRow {
    name: String,
    command: String,
    timeout_ms: Option<i64>,
    #[serde(rename = "match")]
    selector: Option<toml::Value>,
    max_bytes: Option<toml::Value>,
}

#[derive(Default, serde::Deserialize)]
struct Selector {
    #[serde(default)]
    tool: String,
}

fn decode_hook(row: toml::Value, event: Event, source: Source) -> Result<Hook, String> {
    let row: HookRow = row
        .try_into()
        .map_err(|err: toml::de::Error| err.to_string())?;
    if row.name.trim().is_empty() || row.command.trim().is_empty() {
        return Err("name and command must both be non-empty".into());
    }
    let selector: Selector = match (event.is_tool(), row.selector) {
        (true, Some(value)) => value
            .try_into()
            .map_err(|err: toml::de::Error| err.to_string())?,
        _ => Selector::default(),
    };
    let tool = match selector.tool.trim() {
        "" => "*",
        name => name,
    };
    let max_bytes = if event == Event::PrePromptInject {
        let budget = match row.max_bytes {
            Some(toml::Value::Integer(value)) => value,
            Some(_) => return Err("max_bytes must be an integer".into()),
            None => 0,
        };
        if budget <= 0 {
            2048
        } else {
            budget.min(8192) as usize
        }
    } else {
        0
    };
    Ok(Hook {
        source,
        event,
        name: row.name,
        command: row.command,
        tool: tool.into(),
        timeout_ms: row
            .timeout_ms
            .filter(|&ms| ms > 0)
            .map_or(5000, |ms| ms as u64),
        max_bytes,
        skip_reason: None,
    })
}

pub enum SyntaxCheck {
    Valid,
    Invalid(String),
    Unavailable(String),
}

pub trait SyntaxChecker: Send + Sync {
    fn check<'a>(
        &'a self,
        cwd: &'a Path,
        command: &'a str,
        timeout: Duration,
        cancel: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, SyntaxCheck>;
}
