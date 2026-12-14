//! MCP configuration loading and the project authorization boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use arbitrate_core::paths::{Paths, project_mcp_json};
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

pub const MAX_CONFIG_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "mcpServers", deserialize_with = "server_entries")]
    pub servers: BTreeMap<String, ServerEntry>,
    pub mcp_prompt: Option<bool>,
}

impl Config {
    pub fn prompt_enabled(&self) -> bool {
        self.mcp_prompt.unwrap_or(true)
    }
}

fn server_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, ServerEntry>, D::Error> {
    BTreeMap::<String, Box<RawValue>>::deserialize(deserializer)?
        .into_iter()
        .map(|(name, value)| {
            if !value.get().starts_with('{') {
                return Err(D::Error::custom(format!(
                    "server {name:?}: expected a JSON object"
                )));
            }
            let entry = serde_json::from_str(value.get())
                .map_err(|error| D::Error::custom(format!("server {name:?}: {error}")))?;
            Ok((name, entry))
        })
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ServerEntry {
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub prefix: Option<bool>,
    pub hint: String,
}

impl ServerEntry {
    pub fn use_prefix(&self) -> bool {
        self.prefix.unwrap_or(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    User,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Read,
    Size,
    Authorize,
    Parse,
    Validate,
    Merge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub source: Source,
    pub path: PathBuf,
    pub stage: Stage,
    pub server: Option<String>,
    pub detail: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} MCP config {} ({:?})",
            self.source,
            self.path.display(),
            self.stage
        )?;
        if let Some(server) = &self.server {
            write!(f, " for {server:?}")?;
        }
        write!(f, ": {}", self.detail)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Authorization {
    Approved,
    Skip(String),
}

#[derive(Debug)]
struct Layer {
    source: Source,
    path: PathBuf,
    project_cwd: Option<PathBuf>,
    config: Option<Config>,
    diagnostics: Vec<Diagnostic>,
}

impl Layer {
    fn add(&mut self, stage: Stage, server: Option<String>, detail: impl Into<String>) {
        self.diagnostics.push(Diagnostic {
            source: self.source,
            path: self.path.clone(),
            stage,
            server,
            detail: detail.into(),
        });
    }
}

macro_rules! loaded_layer {
    ($name:ident) => {
        #[derive(Debug)]
        pub struct $name(Layer);

        impl $name {
            pub fn config(&self) -> Option<&Config> {
                self.0.config.as_ref()
            }

            pub fn diagnostics(&self) -> &[Diagnostic] {
                &self.0.diagnostics
            }
        }
    };
}

loaded_layer!(UserConfig);
loaded_layer!(ProjectConfig);

#[derive(Debug, Clone)]
pub struct ConfiguredServer {
    pub entry: ServerEntry,
    pub path: PathBuf,
    project_cwd: Option<PathBuf>,
}

impl ConfiguredServer {
    pub fn project_cwd(&self) -> Option<&Path> {
        self.project_cwd.as_deref()
    }
}

#[derive(Debug, Default)]
pub struct Assembly {
    servers: BTreeMap<String, ConfiguredServer>,
    mcp_prompt: Option<bool>,
    diagnostics: Vec<Diagnostic>,
}

impl Assembly {
    pub fn servers(&self) -> &BTreeMap<String, ConfiguredServer> {
        &self.servers
    }

    pub fn prompt_enabled(&self) -> bool {
        self.mcp_prompt.unwrap_or(true)
    }

    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
}

pub fn load_user(paths: &Paths) -> UserConfig {
    UserConfig(load(Source::User, paths.mcp_config(), None, |_| {
        Authorization::Approved
    }))
}

/// The caller supplies the already canonicalized physical project root.
/// The callback sees the digest of the exact bytes subsequently parsed.
pub fn load_project(
    canonical_cwd: &Path,
    authorize: impl FnOnce(&Path, &Path, &str) -> Authorization,
) -> ProjectConfig {
    let path = project_mcp_json(canonical_cwd);
    ProjectConfig(load(
        Source::Project,
        path.clone(),
        Some(canonical_cwd.to_path_buf()),
        |data| {
            let digest = format!("{:x}", Sha256::digest(data));
            authorize(canonical_cwd, &path, &digest)
        },
    ))
}

pub fn assemble(user: UserConfig, project: ProjectConfig) -> Assembly {
    let mut assembly = Assembly::default();
    // An invalid user entry still reserves its configured name against the
    // project. Validation only suppresses startup of that entry.
    let rejected_user_names: BTreeSet<_> = user
        .0
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.stage == Stage::Validate)
        .filter_map(|diagnostic| diagnostic.server.clone())
        .collect();
    for mut layer in [user.0, project.0] {
        if let Some(config) = layer.config.take() {
            assembly.mcp_prompt = assembly.mcp_prompt.or(config.mcp_prompt);
            for (name, entry) in config.servers {
                if assembly.servers.contains_key(&name) || rejected_user_names.contains(&name) {
                    layer.add(Stage::Merge, Some(name), "shadowed by user configuration");
                    continue;
                }
                assembly.servers.insert(
                    name,
                    ConfiguredServer {
                        entry,
                        path: layer.path.clone(),
                        project_cwd: layer.project_cwd.clone(),
                    },
                );
            }
        }
        assembly.diagnostics.extend(layer.diagnostics);
    }
    assembly
}

fn load(
    source: Source,
    path: PathBuf,
    project_cwd: Option<PathBuf>,
    authorize: impl FnOnce(&[u8]) -> Authorization,
) -> Layer {
    let mut layer = Layer {
        source,
        path,
        project_cwd,
        config: None,
        diagnostics: Vec::new(),
    };
    let data = match read(&layer.path) {
        Ok(Some(data)) => data,
        Ok(None) => return layer,
        Err((stage, error)) => {
            layer.add(stage, None, error);
            return layer;
        }
    };
    if let Authorization::Skip(detail) = authorize(&data) {
        layer.add(Stage::Authorize, None, detail);
        return layer;
    }

    // Derived struct deserializers also accept positional arrays. The file
    // contract is an object with named fields.
    if data
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace())
        != Some(b'{')
    {
        layer.add(Stage::Parse, None, "expected a JSON object");
        return layer;
    }
    match serde_json::from_slice::<Config>(&data) {
        Ok(mut config) => {
            config.servers.retain(|name, entry| {
                if entry.command.trim().is_empty() {
                    layer.add(
                        Stage::Validate,
                        Some(name.clone()),
                        "command is missing or blank",
                    );
                    false
                } else {
                    true
                }
            });
            layer.config = Some(config);
        }
        Err(error) => layer.add(Stage::Parse, None, error.to_string()),
    }
    layer
}

/// Reads a regular configuration file up to [`MAX_CONFIG_BYTES`] without blocking on Unix FIFOs.
/// Returns `Ok(None)` when the path does not exist.
pub fn read_config_file(path: &Path) -> Result<Option<Vec<u8>>, (Stage, String)> {
    read(path)
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, (Stage, String)> {
    let read_error = |error: io::Error| (Stage::Read, error.to_string());
    let non_regular = || (Stage::Read, "expected a regular file".into());
    let too_large = || {
        (
            Stage::Size,
            format!("configuration exceeds {MAX_CONFIG_BYTES} bytes"),
        )
    };
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read_error(error)),
    };
    if !metadata.is_file() {
        return Err(non_regular());
    }

    let mut options = OpenOptions::new();
    options.read(true);
    // If the file is swapped for a FIFO between metadata and open, opening it
    // must still complete so the descriptor's type can be checked.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(read_error)?;
    let metadata = file.metadata().map_err(read_error)?;
    if !metadata.is_file() {
        return Err(non_regular());
    }
    if metadata.len() > MAX_CONFIG_BYTES as u64 {
        return Err(too_large());
    }
    let mut data = Vec::new();
    file.take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut data)
        .map_err(read_error)?;
    if data.len() > MAX_CONFIG_BYTES {
        return Err(too_large());
    }
    Ok(Some(data))
}
