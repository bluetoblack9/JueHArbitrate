use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, timeout_at};

use crate::cancel::{CancelSignal, ExecContext};
use crate::mcp::{Client, Error, ErrorKind, ToolDef};
use crate::mcpconfig::{self, Assembly, ConfiguredServer};
use crate::registry::{Registry, Tool, ToolError, ToolFuture};

use super::prompt::{ServerInfo, ToolInfo};

const RESERVED_NAMES: &[&str] = &[
    "agent",
    "enter_worktree",
    "exit_worktree",
    "schedule_wakeup",
];

pub struct Bridge {
    client: Client,
    server_name: String,
    raw_name: String,
    tool_info: ToolInfo,
    call_timeout: Duration,
}

impl Bridge {
    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

impl Tool for Bridge {
    fn name(&self) -> &str {
        &self.tool_info.name
    }

    fn description(&self) -> &str {
        &self.tool_info.description
    }

    fn schema_json(&self) -> &str {
        self.tool_info.schema.get()
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let label = || format!("mcptool {}", self.name());
            if ctx.is_cancelled() {
                return Err(ToolError::Cancelled(label()));
            }
            let arguments = match serde_json::from_str::<Value>(raw_args) {
                Ok(Value::Object(arguments)) => arguments,
                Ok(_) => {
                    return Err(ToolError::InvalidArgs(format!(
                        "{}: arguments must be an object",
                        label()
                    )));
                }
                Err(error) => {
                    return Err(ToolError::InvalidArgs(format!(
                        "{}: bad arguments: {error}",
                        label()
                    )));
                }
            };
            let result = self
                .client
                .call_tool(
                    &self.raw_name,
                    Some(arguments),
                    Instant::now() + self.call_timeout,
                    ctx.cancel(),
                )
                .await
                .map_err(|error| {
                    if error.is_cancelled() {
                        ToolError::Cancelled(format!("{}: {error}", label()))
                    } else {
                        ToolError::Execution(format!("{}: {error}", label()))
                    }
                })?;
            let text = result.text_content();
            if result.is_error {
                Err(ToolError::Execution(format!(
                    "{}: tool error: {text}",
                    label()
                )))
            } else if text.is_empty() {
                Ok(format!("{}: (empty response)", label()))
            } else {
                Ok(text)
            }
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DiscoveryOptions {
    pub discovery_timeout: Duration,
    pub call_timeout: Duration,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            // One budget per server for cold process launch, initialize and tools/list.
            discovery_timeout: Duration::from_secs(45),
            call_timeout: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    RegistryFrozen,
    Cancelled,
}

impl fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegistryFrozen => f.write_str("MCP discovery requires an unfrozen tool registry"),
            Self::Cancelled => f.write_str("MCP discovery cancelled"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diagnostic {
    Config(mcpconfig::Diagnostic),
    Server {
        server: String,
        path: PathBuf,
        detail: String,
    },
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(diagnostic) => diagnostic.fmt(f),
            Self::Server {
                server,
                path,
                detail,
            } => write!(f, "MCP server {server:?} from {}: {detail}", path.display()),
        }
    }
}

#[derive(Debug, Default)]
pub struct Session {
    clients: Vec<Client>,
}

impl Session {
    fn request_close(&self) {
        for client in &self.clients {
            client.request_close();
        }
    }

    pub async fn close(&self) -> Result<(), Error> {
        self.request_close();
        let mut first_error = None;
        for client in &self.clients {
            if let Err(error) = client.close().await {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.request_close();
    }
}

#[derive(Debug, Default)]
pub struct Discovery {
    pub servers: Vec<ServerInfo>,
    pub diagnostics: Vec<Diagnostic>,
    pub session: Session,
}

struct Listed<'a> {
    name: &'a str,
    config: &'a ConfiguredServer,
    client: Client,
    definitions: Vec<ToolDef>,
}

/// Discover sources in configuration-name order. The registry is updated in a
/// synchronous final step, after all cancellable discovery work has finished.
pub async fn load_servers<F, Fut>(
    registry: &mut Registry,
    assembly: &Assembly,
    cancel: &CancelSignal,
    options: DiscoveryOptions,
    mut connect: F,
) -> Result<Discovery, DiscoveryError>
where
    F: FnMut(&str, &ConfiguredServer) -> Fut,
    Fut: Future<Output = Result<Client, Error>>,
{
    if registry.is_frozen() {
        return Err(DiscoveryError::RegistryFrozen);
    }

    let mut discovery = Discovery {
        diagnostics: assembly
            .diagnostics()
            .iter()
            .cloned()
            .map(Diagnostic::Config)
            .collect(),
        ..Discovery::default()
    };
    let mut listed = Vec::new();
    for (name, config) in assembly.servers() {
        let deadline = Instant::now() + options.discovery_timeout;
        let attempt = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                let _ = discovery.session.close().await;
                return Err(DiscoveryError::Cancelled);
            }
            result = async { timeout_at(deadline, connect(name, config)).await } => result,
        };
        let client = match attempt {
            Ok(Ok(client)) => client,
            Ok(Err(error)) => {
                report(&mut discovery.diagnostics, name, config, error.to_string());
                continue;
            }
            Err(_) => {
                report(
                    &mut discovery.diagnostics,
                    name,
                    config,
                    "connection deadline exceeded".into(),
                );
                continue;
            }
        };
        discovery.session.clients.push(client.clone());
        let result = async {
            client.initialize(deadline, Some(cancel)).await?;
            client.list_tools(deadline, Some(cancel)).await
        }
        .await;
        match result {
            Ok(definitions) => listed.push(Listed {
                name,
                config,
                client,
                definitions,
            }),
            Err(error) if error.kind == ErrorKind::Cancelled => {
                let _ = discovery.session.close().await;
                return Err(DiscoveryError::Cancelled);
            }
            Err(error) => {
                client.request_close();
                report(&mut discovery.diagnostics, name, config, error.to_string());
            }
        }
    }
    if cancel.is_cancelled() {
        let _ = discovery.session.close().await;
        return Err(DiscoveryError::Cancelled);
    }

    for server in listed {
        let mut info = ServerInfo {
            name: server.name.into(),
            hint: server.config.entry.hint.clone(),
            tools: Vec::new(),
        };
        register(
            registry,
            &server,
            options.call_timeout,
            &mut info.tools,
            &mut discovery.diagnostics,
        );
        if info.tools.is_empty() {
            server.client.request_close();
        } else {
            discovery.servers.push(info);
        }
    }
    Ok(discovery)
}

fn report(out: &mut Vec<Diagnostic>, name: &str, config: &ConfiguredServer, detail: String) {
    out.push(Diagnostic::Server {
        server: name.into(),
        path: config.path.clone(),
        detail,
    });
}

fn register(
    registry: &mut Registry,
    server: &Listed<'_>,
    call_timeout: Duration,
    registered: &mut Vec<ToolInfo>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut names = BTreeSet::new();
    let duplicates: BTreeSet<_> = server
        .definitions
        .iter()
        .filter_map(|def| (!names.insert(def.name.as_str())).then_some(def.name.as_str()))
        .collect();
    for name in &duplicates {
        report(
            diagnostics,
            server.name,
            server.config,
            format!("duplicate tool {name:?}"),
        );
    }

    let mut definitions: Vec<_> = server.definitions.iter().collect();
    definitions.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    for definition in definitions {
        if duplicates.contains(definition.name.as_str()) {
            continue;
        }
        match register_one(registry, server, definition, call_timeout) {
            Ok(info) => registered.push(info),
            Err(detail) => report(diagnostics, server.name, server.config, detail),
        }
    }
}

fn register_one(
    registry: &mut Registry,
    server: &Listed<'_>,
    definition: &ToolDef,
    call_timeout: Duration,
) -> Result<ToolInfo, String> {
    let raw_name = &definition.name;
    if raw_name.trim().is_empty() {
        return Err("tool name is empty".into());
    }
    let schema = definition
        .input_schema
        .as_deref()
        .ok_or_else(|| format!("tool {raw_name:?} is missing inputSchema"))?;
    let name = if server.config.entry.use_prefix()
        || RESERVED_NAMES.contains(&raw_name.as_str())
        || registry.contains(raw_name)
    {
        format!("{}__{raw_name}", server.name)
    } else {
        raw_name.clone()
    };
    let tool_info = ToolInfo {
        name,
        description: definition.description.clone(),
        schema: schema.to_owned().into(),
    };
    let bridge = Bridge {
        client: server.client.clone(),
        server_name: server.name.into(),
        raw_name: raw_name.clone(),
        tool_info: tool_info.clone(),
        call_timeout,
    };
    registry
        .register_mcp(Arc::new(bridge))
        .map_err(|error| error.to_string())?;
    Ok(tool_info)
}
