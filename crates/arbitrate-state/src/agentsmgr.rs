//! The write path for user and project agent definitions.

use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use arbitrate_core::agenttypes::{self, Origin, Set};
use arbitrate_core::paths::{Paths, ROOT_DIR_NAME, canonical_project_root};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    User,
    Project,
}

#[derive(Debug, Default)]
pub struct CreateOptions<'a> {
    pub name: &'a str,
    pub description: &'a str,
    pub body: &'a str,
    pub tools: &'a [&'a str],
    pub provider: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub workflow: &'a str,
    pub max_turns: i64,
    pub scope: Scope,
}

#[derive(Debug, PartialEq, Eq)]
pub struct DefinitionFile {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug)]
pub enum Error {
    Invalid(String),
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "agentsmgr: {message}"),
            Self::Io { path, source } => write!(f, "agentsmgr: {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Invalid(_) => None,
        }
    }
}

fn at(path: &Path, source: io::Error) -> Error {
    Error::Io {
        path: path.to_owned(),
        source,
    }
}

/// Validates and atomically publishes a new definition in the selected scope.
pub fn create(
    project: &Path,
    paths: Option<&Paths>,
    options: &CreateOptions<'_>,
) -> Result<DefinitionFile, Error> {
    validate_name("create", options.name)?;
    let data = serialize(options)?;
    agenttypes::parse(data.as_bytes(), options.name, "create")
        .map_err(|error| Error::Invalid(format!("create: {error}")))?;

    let directory = scopes(project, paths, options.scope)?;
    let target_name = format!("{}.md", options.name);
    let target = directory.join(&target_name);
    let private = options.scope == Scope::User;
    let directory = Directory::open(&directory, true, private).map_err(|e| at(&directory, e))?;
    let (mut pending, mut file) =
        Pending::create(&directory, private).map_err(|e| at(&target, e))?;
    file.write_all(data.as_bytes())
        .map_err(|e| at(&target, e))?;
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| at(&target, e))?;
    }
    file.sync_all().map_err(|e| at(&target, e))?;
    directory.check_current().map_err(|e| at(&target, e))?;
    match directory.publish(&pending.name, &target_name) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(Error::Invalid(format!(
                "create: {} already exists (edit or delete it, there is no --force)",
                target.display()
            )));
        }
        Err(error) => return Err(at(&target, error)),
    }
    drop(file);
    pending.clean().map_err(|e| at(&target, e))?;
    Ok(DefinitionFile {
        name: options.name.to_owned(),
        path: target,
    })
}

/// Removes a user entry by name without opening or deleting its link target.
pub fn remove(
    project: &Path,
    paths: Option<&Paths>,
    types: &Set,
    name: &str,
) -> Result<DefinitionFile, Error> {
    validate_name("remove", name)?;
    let directory = scopes(project, paths, Scope::User)?;
    if types
        .get(name)
        .is_some_and(|definition| definition.origin == Origin::Builtin)
    {
        return Err(Error::Invalid(format!(
            "remove: {name:?} is a built-in agent type and cannot be removed"
        )));
    }
    let target_name = format!("{name}.md");
    let target = directory.join(&target_name);
    let result = Directory::open(&directory, false, true).and_then(|directory| {
        directory.check_current()?;
        directory.remove(&target_name)
    });
    match result {
        Ok(()) => Ok(DefinitionFile {
            name: name.to_owned(),
            path: target,
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Error::Invalid(format!(
            "{name:?} not found in {} (project-level agent types are checked in — remove those via git)",
            directory.display()
        ))),
        Err(e) => Err(at(&target, e)),
    }
}

fn validate_name(operation: &str, name: &str) -> Result<(), Error> {
    if agenttypes::valid_name(name) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{operation}: name {name:?} must be kebab-case ([a-z][a-z0-9-]*)"
        )))
    }
}

fn serialize(options: &CreateOptions<'_>) -> Result<String, Error> {
    if options.description.trim().is_empty() {
        return Err(Error::Invalid(
            "create: Description is required (agent types won't load without it)".into(),
        ));
    }
    let description = options.description.replace(['\r', '\n', '\t'], " ");
    let scalars = [
        ("provider", options.provider),
        ("model", options.model),
        ("effort", options.effort),
        ("workflow", options.workflow),
    ];
    for (key, value) in scalars {
        if value.contains(['\r', '\n', '\t']) {
            return Err(Error::Invalid(format!(
                "create: {key} must be a single-line value"
            )));
        }
    }
    for tool in options.tools {
        if tool.contains(['\r', '\n', '\t', ',', ']']) {
            return Err(Error::Invalid(
                "create: tools entry must not contain whitespace control chars, ',' or ']'".into(),
            ));
        }
    }
    let mut data = format!("---\nname: {}\n", options.name);
    write_scalar(&mut data, "description", &description);
    if !options.tools.is_empty() {
        let _ = writeln!(data, "tools: [{}]", options.tools.join(", "));
    }
    for (key, value) in scalars {
        if !value.trim().is_empty() {
            write_scalar(&mut data, key, value);
        }
    }
    if options.max_turns > 0 {
        let _ = writeln!(data, "max_turns: {}", options.max_turns);
    }
    data.push_str("---\n\n");
    if options.body.trim().is_empty() {
        let _ = write!(
            data,
            "You are a {} subagent.\n\nTODO: describe the role prompt — what this type should do, how it\nshould work, and how it should report back. This body replaces the\nbuilt-in template's role clause, so be specific about the job.\n",
            options.name
        );
    } else {
        data.push_str(options.body);
        if !options.body.ends_with('\n') {
            data.push('\n');
        }
    }
    Ok(data)
}

fn write_scalar(data: &mut String, key: &str, value: &str) {
    let trimmed = value.trim();
    // The shared frontmatter dialect strips only the surrounding quote pair.
    if value != trimmed || trimmed.starts_with(['[', '\'', '"']) || matches!(trimmed, "|" | "|-") {
        let _ = writeln!(data, "{key}: \"{value}\"");
    } else {
        let _ = writeln!(data, "{key}: {value}");
    }
}

fn scopes(project: &Path, paths: Option<&Paths>, scope: Scope) -> Result<PathBuf, Error> {
    let project = canonical_project_root(project).map_err(|e| at(project, e))?;
    let project_agents = project.join(ROOT_DIR_NAME).join("agents");
    if scope == Scope::Project {
        return Ok(project_agents);
    }
    let paths = paths.ok_or_else(|| {
        Error::Invalid("resolve user agents directory: paths: home dir unavailable".into())
    })?;
    let root = canonical_existing_prefix(paths.root()).map_err(|e| at(paths.root(), e))?;
    let user_agents = root.join("agents");
    if user_agents == project_agents
        || same_directory(&user_agents, &project_agents).map_err(|e| at(&user_agents, e))?
    {
        return Err(Error::Invalid(format!(
            "user and project agents directories refer to the same location: {}",
            user_agents.display()
        )));
    }
    Ok(user_agents)
}

fn canonical_existing_prefix(path: &Path) -> io::Result<PathBuf> {
    let mut ancestor = std::path::absolute(path)?;
    let mut missing = Vec::new();
    loop {
        match canonical_project_root(&ancestor) {
            Ok(mut canonical) => {
                canonical.extend(missing.iter().rev());
                return Ok(canonical);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling symlink is an existing node, not a directory to create.
                if !matches!(
                    fs::symlink_metadata(&ancestor),
                    Err(ref error) if error.kind() == io::ErrorKind::NotFound
                ) {
                    return Err(error);
                }
                let name = ancestor.file_name().ok_or(error)?.to_owned();
                missing.push(name);
                ancestor.pop();
            }
            Err(error) => return Err(error),
        }
    }
}

fn same_directory(left: &Path, right: &Path) -> io::Result<bool> {
    let Some(right) = directory_identity(right)? else {
        return Ok(false);
    };
    Ok(directory_identity(left)? == Some(right))
}

fn changed_directory() -> io::Error {
    io::Error::other("agents scope directory changed or is a link")
}

struct Pending<'a> {
    directory: &'a Directory,
    name: String,
    removed: bool,
}

impl<'a> Pending<'a> {
    fn create(directory: &'a Directory, private: bool) -> io::Result<(Self, File)> {
        loop {
            let name = crate::atomic::tmp_path(Path::new(".agent"))
                .into_os_string()
                .into_string()
                .expect("temporary agent filename is ASCII");
            match directory.create_temp(&name, private) {
                Ok(file) => {
                    return Ok((
                        Self {
                            directory,
                            name,
                            removed: false,
                        },
                        file,
                    ));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn clean(&mut self) -> io::Result<()> {
        self.directory.remove_temp(&self.name)?;
        self.removed = true;
        Ok(())
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if !self.removed {
            let _ = self.directory.remove_temp(&self.name);
        }
    }
}

#[cfg(unix)]
use unix::{Directory, directory_identity};
#[cfg(windows)]
use windows::{Directory, directory_identity};

#[cfg(unix)]
#[path = "agentsmgr/unix.rs"]
mod unix;
#[cfg(windows)]
#[path = "agentsmgr/windows.rs"]
mod windows;
