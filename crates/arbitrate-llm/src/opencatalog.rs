use std::error::Error;
use std::fmt;

use arbitrate_core::{budget, pricing};
use serde::{Deserialize, Serialize};
use serde_json::error::Category;

mod cache;
mod catalogue;
mod fetch;
mod wire;

pub use cache::{cache_path, enabled, enabled_from, load_cached, save_cached};
pub use catalogue::Catalogue;
pub use fetch::{CatalogClient, DEFAULT_MODELS_URL, default_client};
pub use wire::parse;

const FRESH_SECONDS: u64 = 24 * 60 * 60;
const USABLE_SECONDS: u64 = 7 * FRESH_SECONDS;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub context: i64,
    pub input_per_mtok: f64,
    pub hit_per_mtok: f64,
    pub output_per_mtok: f64,
    pub free: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub fetched_at: Option<u64>,
    pub models: Vec<Model>,
}

impl Snapshot {
    pub fn fresh(&self, now_unix: u64) -> bool {
        self.age(now_unix).is_some_and(|age| age < FRESH_SECONDS)
    }

    pub fn usable(&self, now_unix: u64) -> bool {
        !self.models.is_empty() && self.age(now_unix).is_some_and(|age| age < USABLE_SECONDS)
    }

    fn age(&self, now_unix: u64) -> Option<u64> {
        now_unix.checked_sub(self.fetched_at?)
    }

    pub fn rows(&self) -> Vec<Row> {
        self.models
            .iter()
            .map(|model| Row {
                id: model.id.clone(),
                label: model.label.clone(),
            })
            .collect()
    }
}

pub fn embedded() -> Snapshot {
    let models = pricing::OPENCODE_GO_MODELS
        .iter()
        .map(|row| {
            let rate = pricing::embedded_rate(row.id).unwrap_or_default();
            Model {
                id: row.id.to_owned(),
                label: row.label.to_owned(),
                context: budget::embedded_limit(row.id).unwrap_or_default(),
                input_per_mtok: rate.input_miss_per_mtok,
                hit_per_mtok: rate.input_hit_per_mtok,
                output_per_mtok: rate.output_per_mtok,
                free: row.id.ends_with("-free"),
            }
        })
        .collect();
    Snapshot {
        fetched_at: None,
        models,
    }
}

#[derive(Debug)]
pub enum CatalogError {
    MissingKey,
    RequestConfig,
    Transport(reqwest::Error),
    HttpStatus {
        status: u16,
        body_prefix: String,
    },
    BodyTooLarge,
    Decode {
        category: Category,
        line: usize,
        column: usize,
    },
    NoUsableModels,
    BackgroundTask(tokio::task::JoinError),
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingKey => f.write_str("OpenCode catalogue requires an API key"),
            Self::RequestConfig => f.write_str("invalid OpenCode catalogue request configuration"),
            Self::Transport(error) => write!(f, "OpenCode catalogue transport failed: {error}"),
            Self::HttpStatus {
                status,
                body_prefix,
            } => {
                write!(f, "OpenCode catalogue returned HTTP {status}")?;
                if !body_prefix.is_empty() {
                    write!(f, ": {body_prefix}")?;
                }
                Ok(())
            }
            Self::BodyTooLarge => f.write_str("OpenCode catalogue response exceeds 1 MiB"),
            Self::Decode {
                category,
                line,
                column,
            } => {
                write!(
                    f,
                    "invalid OpenCode catalogue JSON ({category:?}) at {line}:{column}"
                )
            }
            Self::NoUsableModels => f.write_str("OpenCode catalogue has no usable chat models"),
            Self::BackgroundTask(_) => f.write_str("OpenCode catalogue publish task failed"),
        }
    }
}

impl Error for CatalogError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::BackgroundTask(error) => Some(error),
            _ => None,
        }
    }
}
