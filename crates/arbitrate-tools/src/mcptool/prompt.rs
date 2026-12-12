use std::collections::BTreeSet;
use std::fmt::{self, Write};
use std::sync::Arc;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

#[derive(Debug, Clone)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    pub schema: Arc<RawValue>,
}

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub name: String,
    pub hint: String,
    pub tools: Vec<ToolInfo>,
}

const HEADER: &str = "MCP tools (external servers loaded this session):";
const SEMBLE_GUIDANCE: &str = r#"Routing: natural-language intent ("where is auth handled", "find the retry
logic") → semble__search; known exact symbol/string → grep (cheaper, exact).
After reading a hit, semble__find_related(file, line) finds semantically
similar code. Follow up with read() for exact line context before editing."#;

pub fn prompt_section(servers: &[ServerInfo], enabled: bool) -> String {
    if !enabled {
        return String::new();
    }
    let mut servers: Vec<_> = servers
        .iter()
        .filter(|server| !server.tools.is_empty())
        .collect();
    if servers.is_empty() {
        return String::new();
    }
    servers.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    let mut out = HEADER.to_owned();
    for server in servers {
        let mut tools: Vec<_> = server.tools.iter().collect();
        tools.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        let hint = server.hint.trim();
        let (role, guidance) = if !hint.is_empty() {
            ("", hint.to_owned())
        } else if server.name == "semble" {
            (
                " (semantic code search, local & indexed)",
                SEMBLE_GUIDANCE.to_owned(),
            )
        } else {
            (" (external MCP server)", first_sentence(&tools))
        };
        let _ = write!(out, "\n\n- {}{role}:\n  Tools: ", server.name);
        out.push_str(
            &tools
                .iter()
                .map(|tool| signature(tool))
                .collect::<Vec<_>>()
                .join(", "),
        );
        out.push('.');
        if !guidance.is_empty() {
            for line in guidance.split('\n') {
                out.push('\n');
                if !line.is_empty() {
                    out.push_str("  ");
                    out.push_str(line);
                }
            }
        }
    }
    out.push('\n');
    out
}

fn first_sentence(tools: &[&ToolInfo]) -> String {
    for tool in tools {
        let normalized = tool
            .description
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !normalized.is_empty() {
            let end = normalized
                .find('.')
                .map_or(normalized.len(), |index| index + 1);
            return normalized[..end].to_owned();
        }
    }
    String::new()
}

#[derive(Default)]
struct PropertyNames(Vec<String>);

impl<'de> Deserialize<'de> for PropertyNames {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = PropertyNames;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with named properties")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut keys = Vec::new();
                while let Some((key, IgnoredAny)) = map.next_entry::<String, IgnoredAny>()? {
                    keys.push(key);
                }
                Ok(PropertyNames(keys))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Schema {
    properties: PropertyNames,
    required: Option<BTreeSet<String>>,
}

fn signature(tool: &ToolInfo) -> String {
    let Schema {
        properties,
        required,
    } = serde_json::from_str(tool.schema.get()).unwrap_or_default();
    let mut params = properties.0;
    for param in &mut params {
        if !required
            .as_ref()
            .is_some_and(|required| required.contains(param.as_str()))
        {
            param.push('?');
        }
    }
    format!("{}({})", tool.name, params.join(", "))
}
