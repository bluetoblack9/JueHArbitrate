use std::collections::HashMap;

use arbitrate_core::pricing::OPENCODE_GO_MODELS;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::error::Category;

use crate::sse::WireObject;

use super::{CatalogError, Model, Snapshot};

const MAX_LABEL_CHARS: usize = 55;

#[derive(Deserialize)]
struct WireList {
    data: Option<Vec<Option<WireObject<WireModel>>>>,
}

#[derive(Deserialize)]
struct WireModel {
    id: Option<String>,
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    api: Option<HashMap<String, IgnoredAny>>,
    cost: Option<WireObject<WireCost>>,
    limit: Option<WireObject<WireLimit>>,
    modalities: Option<WireObject<WireModalities>>,
}

#[derive(Default, Deserialize)]
struct WireCost {
    text: Option<WireObject<WireText>>,
    multipliers: Option<Vec<Option<WireObject<WireMultiplier>>>>,
}

#[derive(Default, Deserialize)]
struct WireText {
    input: Option<WireObject<WireInput>>,
    output: Option<WireObject<WireOutput>>,
}

#[derive(Default, Deserialize)]
struct WireInput {
    price: Option<f64>,
    cache: Option<WireObject<WireCache>>,
}

#[derive(Deserialize)]
struct WireOutput {
    price: Option<f64>,
}

#[derive(Deserialize)]
struct WireCache {
    read: Option<f64>,
}

#[derive(Deserialize)]
struct WireMultiplier {
    factor: Option<f64>,
}

#[derive(Deserialize)]
struct WireLimit {
    context: Option<i64>,
}

#[derive(Deserialize)]
struct WireModalities {
    input: Option<Vec<Option<String>>>,
}

/// Normalize the keyed endpoint's chat-completions models.
pub fn parse(body: &[u8], now_unix: u64) -> Result<Snapshot, CatalogError> {
    let text = std::str::from_utf8(body).map_err(|error| {
        let valid = &body[..error.valid_up_to()];
        let line = valid.iter().filter(|&&byte| byte == b'\n').count() + 1;
        let tail = valid
            .rsplit(|&byte| byte == b'\n')
            .next()
            .unwrap_or_default();
        let column = std::str::from_utf8(tail).map_or(tail.len(), |s| s.chars().count()) + 1;
        CatalogError::Decode {
            category: Category::Syntax,
            line,
            column,
        }
    })?;
    let list: Option<WireObject<WireList>> =
        serde_json::from_str(text).map_err(|error| CatalogError::Decode {
            category: error.classify(),
            line: error.line(),
            column: error.column(),
        })?;
    let Some(WireObject(list)) = list else {
        return Err(CatalogError::NoUsableModels);
    };
    let fetched: Vec<_> = list
        .data
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|WireObject(model)| normalize(model))
        .collect();
    if fetched.is_empty() {
        return Err(CatalogError::NoUsableModels);
    }
    Ok(Snapshot {
        fetched_at: Some(now_unix),
        models: merge(&fetched),
    })
}

fn normalize(row: WireModel) -> Option<Model> {
    let id = row.id.filter(|id| !id.is_empty())?;
    if row.kind.as_deref() != Some("chat") || !row.api?.contains_key("chat-completions") {
        return None;
    }

    let cost = row.cost.map(|value| value.0).unwrap_or_default();
    let factor = cost
        .multipliers
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .filter_map(|WireObject(multiplier)| multiplier.factor)
        .fold(1.0, f64::max);
    let text = cost.text.map(|value| value.0).unwrap_or_default();
    let input = text.input.map(|value| value.0).unwrap_or_default();
    let base_input = input.price.unwrap_or_default();
    let base_output = text
        .output
        .and_then(|WireObject(output)| output.price)
        .unwrap_or_default();
    let free = base_input == 0.0 && base_output == 0.0;
    let input_per_mtok = base_input * factor;
    let hit_per_mtok = input
        .cache
        .and_then(|WireObject(cache)| cache.read)
        .unwrap_or_default()
        * factor;
    let output_per_mtok = base_output * factor;
    if ![input_per_mtok, hit_per_mtok, output_per_mtok]
        .into_iter()
        .all(f64::is_finite)
    {
        return None;
    }

    let context = row
        .limit
        .and_then(|WireObject(limit)| limit.context)
        .unwrap_or_default();
    let vision = row
        .modalities
        .and_then(|WireObject(modalities)| modalities.input)
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .any(|value| value.starts_with("image/") || value.starts_with("video/"));
    Some(Model {
        id,
        label: label(row.name.unwrap_or_default(), context, vision, free),
        context,
        input_per_mtok,
        hit_per_mtok,
        output_per_mtok,
        free,
    })
}

fn merge(fetched: &[Model]) -> Vec<Model> {
    let mut by_id: HashMap<_, _> = fetched
        .iter()
        .map(|model| (model.id.as_str(), model))
        .collect();
    let mut models = Vec::with_capacity(by_id.len());
    for row in OPENCODE_GO_MODELS {
        if let Some(model) = by_id.remove(row.id) {
            models.push(model.clone());
        }
    }
    for model in fetched {
        if by_id.remove(model.id.as_str()).is_some() {
            models.push(model.clone());
        }
    }
    models
}

fn label(name: String, context: i64, vision: bool, free: bool) -> String {
    let mut parts = Vec::with_capacity(4);
    if free {
        parts.push("free".to_owned());
    }
    if context >= 1_000_000 {
        parts.push("1M ctx".to_owned());
    } else if context >= 1_000 {
        parts.push(format!("{}K ctx", context / 1_000));
    }
    if vision {
        parts.push("vision".to_owned());
    }
    if !name.is_empty() {
        parts.push(name);
    }

    let label = parts.join(" · ");
    if label.chars().count() <= MAX_LABEL_CHARS {
        return label;
    }
    let prefix: String = label.chars().take(MAX_LABEL_CHARS - 1).collect();
    format!("{}…", prefix.trim())
}
