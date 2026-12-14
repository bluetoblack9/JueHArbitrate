use std::path::Path;
use std::time::Duration;

use arbitrate_core::paths::{Paths, project_hooks_toml};
use arbitrate_state::atomic;
use arbitrate_tools::{cancel::CancelSignal, mcpconfig};
use sha2::{Digest, Sha256};

use super::{Config, Scope, Source, SyntaxCheck, SyntaxChecker, TrustStore};

/// Approval material. Hook previews come from the same byte snapshot used for
/// the digest. MCP previews expose only the resource identity and digest.
pub struct TrustPreview<'a> {
    pub scope: Scope,
    pub project: &'a Path,
    pub path: &'a Path,
    pub sha256: &'a str,
    pub hooks: Option<&'a Config>,
}

pub type ApproveProject<'a> = dyn for<'p> FnMut(TrustPreview<'p>) -> bool + Send + 'a;

#[derive(Debug)]
pub struct HookLoad {
    pub config: Config,
    pub diagnostics: Vec<String>,
}

#[derive(Debug)]
pub struct McpLoad {
    pub config: mcpconfig::ProjectConfig,
    pub diagnostics: Vec<String>,
}

/// Applies the same persisted trust decision to each project resource domain.
pub struct ProjectGate<'a> {
    paths: &'a Paths,
    project: &'a Path,
    store: TrustStore,
    save: bool,
}

impl<'a> ProjectGate<'a> {
    /// `project` is the physical path returned by `canonical_project_root`.
    pub fn new(paths: &'a Paths, project: &'a Path, save: bool) -> Self {
        Self {
            paths,
            project,
            store: TrustStore::new(paths),
            save,
        }
    }

    pub async fn load_hooks(
        &self,
        approve: Option<&mut ApproveProject<'_>>,
        syntax: &dyn SyntaxChecker,
        cancel: Option<&CancelSignal>,
    ) -> HookLoad {
        let user_path = self.paths.user_hooks_toml();
        let project_path = project_hooks_toml(self.project);
        let mut diagnostics = Vec::new();
        let user = read_config(&user_path, Source::User, &mut diagnostics)
            .map(|(_, config)| config)
            .unwrap_or_default();
        let project = read_config(&project_path, Source::Project, &mut diagnostics)
            .and_then(|(bytes, config)| {
                let digest = format!("{:x}", Sha256::digest(bytes));
                let preview = TrustPreview {
                    scope: Scope::Hooks,
                    project: self.project,
                    path: &project_path,
                    sha256: &digest,
                    hooks: Some(&config),
                };
                match self.authorize(preview, approve, &mut diagnostics) {
                    mcpconfig::Authorization::Approved => Some(config),
                    mcpconfig::Authorization::Skip(reason) => {
                        diagnostics.push(reason);
                        None
                    }
                }
            })
            .unwrap_or_default();
        let mut config = Config::merge(project, user);
        for hook in config.0.values_mut().flatten() {
            if cancel.is_some_and(CancelSignal::is_cancelled) {
                diagnostics.push("syntax check cancelled".into());
                break;
            }
            let result = syntax
                .check(
                    self.project,
                    &hook.command,
                    Duration::from_millis(hook.timeout_ms),
                    cancel,
                )
                .await;
            let label = || {
                format!(
                    "{} {} hook {:?}",
                    hook.source.as_str(),
                    hook.event.as_str(),
                    hook.name
                )
            };
            match result {
                SyntaxCheck::Valid => {}
                SyntaxCheck::Invalid(reason) => {
                    diagnostics.push(format!("skipping {}: {reason}", label()));
                    hook.skip_reason = Some(reason);
                }
                SyntaxCheck::Unavailable(reason) => {
                    diagnostics.push(format!("could not check {}: {reason}", label()));
                }
            }
        }
        HookLoad {
            config,
            diagnostics,
        }
    }

    pub fn load_mcp(&self, approve: Option<&mut ApproveProject<'_>>) -> McpLoad {
        let mut diagnostics = Vec::new();
        let config = mcpconfig::load_project(self.project, |project, path, sha256| {
            self.authorize(
                TrustPreview {
                    scope: Scope::Mcp,
                    project,
                    path,
                    sha256,
                    hooks: None,
                },
                approve,
                &mut diagnostics,
            )
        });
        McpLoad {
            config,
            diagnostics,
        }
    }

    fn authorize(
        &self,
        preview: TrustPreview<'_>,
        approve: Option<&mut ApproveProject<'_>>,
        diagnostics: &mut Vec<String>,
    ) -> mcpconfig::Authorization {
        let (matched, warning) =
            self.store
                .matches_canonical(preview.scope, preview.project, preview.sha256);
        diagnostics.extend(warning);
        if matched {
            return mcpconfig::Authorization::Approved;
        }
        let scope = preview.scope;
        let project = preview.project;
        let path = preview.path;
        let digest = preview.sha256;
        if self.save && approve.is_some_and(|approve| approve(preview)) {
            return match self.store.approve_canonical(
                scope,
                project,
                digest,
                atomic::unix_now_secs(),
            ) {
                Ok(()) => mcpconfig::Authorization::Approved,
                Err(err) => mcpconfig::Authorization::Skip(format!(
                    "could not record approval for {}: {err}",
                    path.display()
                )),
            };
        }
        mcpconfig::Authorization::Skip(format!(
            "{} has no matching project approval",
            path.display()
        ))
    }
}

fn read_config(
    path: &Path,
    source: Source,
    diagnostics: &mut Vec<String>,
) -> Option<(Vec<u8>, Config)> {
    let bytes = match mcpconfig::read_config_file(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return None,
        Err((_, err)) => {
            diagnostics.push(format!("could not read {}: {err}", path.display()));
            return None;
        }
    };
    match Config::decode(&bytes, source) {
        Ok((config, warnings)) => {
            diagnostics.extend(
                warnings
                    .into_iter()
                    .map(|warning| format!("{}: {warning}", path.display())),
            );
            Some((bytes, config))
        }
        Err(err) => {
            diagnostics.push(format!("could not parse {}: {err}", path.display()));
            None
        }
    }
}
