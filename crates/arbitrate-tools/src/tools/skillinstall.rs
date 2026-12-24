//! Session-local skill staging and separately approved installation.

use std::path::PathBuf;
use std::sync::Arc;

use arbitrate_state::skill::is_valid_skill_name;
use arbitrate_state::skillmgr::{
    CommitOptions, GitFetcher, SkillMgrError, SourceType, StageOptions, StagePreview, StageStore,
    TarballFetcher, detect_source_type, prepare_install_target,
};
use serde::{Deserialize, Deserializer, Serialize};

use crate::cancel::ExecContext;
use crate::permission::{Action, Display, EffectPermit, Kind, PermissionError, Workflow};
use crate::registry::{
    Tool, ToolError, ToolFuture, missing_field, truncate_args, unmarshal_strict,
};

use super::session_tasks::SessionTasks;

const FETCH: &str = "skill_fetch";
const COMMIT: &str = "skill_commit";

const FETCH_SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "source":{"type":"string","description":"A local skill directory, a Git URL (optionally with #ref), or an HTTPS archive."},
    "name":{"type":"string","description":"Optional override for the skill name."},
    "subpath":{"type":"string","description":"Package directory within a Git checkout."},
    "sha256":{"type":"string","description":"Expected SHA-256 of an HTTPS archive."}
  },
  "required":["source"],"additionalProperties":false
}"#;

const COMMIT_SCHEMA: &str = r#"{
  "type":"object",
  "properties":{
    "stage_id":{"type":"string","description":"Opaque stage_id returned by skill_fetch in this session."},
    "name":{"type":"string","description":"The exact name returned by skill_fetch."},
    "source":{"type":"string","description":"The exact source returned by skill_fetch."},
    "scope":{"type":"string","enum":["user","project"],"description":"User or project scope chosen by the user."},
    "force":{"type":"boolean","description":"Allow replacing an existing skill of the same name."}
  },
  "required":["stage_id","name","source","scope"],"additionalProperties":false
}"#;

#[derive(Clone)]
pub struct SkillInstallOptions {
    /// Canonical session working directory, captured during tool assembly.
    pub cwd: PathBuf,
    /// Configured user skills directory, which may not exist yet.
    pub user_skills_dir: PathBuf,
    pub tarball_fetcher: Option<Arc<dyn TarballFetcher>>,
    pub git_fetcher: Option<Arc<dyn GitFetcher>>,
}

pub struct SkillInstallTools {
    options: SkillInstallOptions,
    stages: Arc<StageStore>,
    tasks: Arc<SessionTasks>,
}

impl SkillInstallTools {
    pub fn new(options: SkillInstallOptions) -> Self {
        Self {
            options,
            stages: Arc::new(StageStore::new()),
            tasks: Arc::default(),
        }
    }

    pub(super) fn with_session_tasks(mut self, tasks: Arc<SessionTasks>) -> Self {
        self.tasks = tasks;
        self
    }

    /// Both operations share the same private stage store.
    pub fn into_tools(self) -> [Arc<dyn Tool>; 2] {
        let session = Arc::new(self);
        [
            Arc::new(Fetch(Arc::clone(&session))),
            Arc::new(Commit(session)),
        ]
    }

    async fn fetch(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        const FIELDS: &[&str] = &["source", "name", "subpath", "sha256"];
        let args: FetchArgs = unmarshal_strict(FETCH, raw, FIELDS)?;
        let source = args.source.trim();
        require_field(FETCH, "source", source, raw, FIELDS)?;
        if source.len() > 4096 || source.chars().any(char::is_control) {
            return Err(ToolError::InvalidArgs("skill_fetch: invalid source".into()));
        }
        if let Some(name) = &args.name
            && !is_valid_skill_name(name)
        {
            return Err(ToolError::InvalidArgs(
                "skill_fetch: invalid skill name".into(),
            ));
        }
        let source_type = detect_source_type(source);
        if let Some(subpath) = &args.subpath
            && (subpath.trim().is_empty() || source_type != SourceType::Git)
        {
            return Err(ToolError::InvalidArgs(
                "skill_fetch: subpath requires a nonempty Git package path".into(),
            ));
        }
        if let Some(digest) = &args.sha256
            && (digest.len() != 64
                || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
                || source_type != SourceType::Https)
        {
            return Err(ToolError::InvalidArgs(
                "skill_fetch: sha256 requires a 64-digit hexadecimal archive digest".into(),
            ));
        }
        check_workflow(ctx, FETCH)?;
        let policy_cwd = ctx.policy().cwd();
        let source = if source_type == SourceType::Local {
            self.options
                .cwd
                .join(source)
                .into_os_string()
                .into_string()
                .map_err(|_| {
                    ToolError::InvalidArgs("skill_fetch: local source must be UTF-8".into())
                })?
        } else {
            source.to_owned()
        };
        let action = Action {
            kind: Kind::SkillInstall,
            path: None,
            command: Some("stage only".into()),
            read_only: false,
            display: Display {
                skill_name: Some(args.name.clone().unwrap_or_else(|| "skill package".into())),
                skill_source: Some(source.clone()),
                ..Display::default()
            },
        };
        let permit =
            wait_for_approval(ctx, FETCH, ctx.policy().authorize_skill_stage(&action)).await?;
        check_approved_cwd(&permit, &policy_cwd)?;
        let opts = StageOptions {
            source,
            source_type,
            name: args.name,
            subpath: args.subpath,
            sha256: args.sha256,
            tarball_fetcher: self.options.tarball_fetcher.clone(),
            git_fetcher: self.options.git_fetcher.clone(),
        };
        let stages = Arc::clone(&self.stages);
        let work = self.tasks.run(
            FETCH,
            ctx,
            move |ctx| {
                let preview = run_checked(ctx, FETCH, &permit, |gate| {
                    stages.stage_checked(&opts, gate)
                })?;
                // Keep staging private until the result is delivered. Dropping the
                // dispatch causes the staging handle to clean up the preview.
                let staged = UndeliveredStage {
                    stages,
                    preview,
                    delivered: false,
                };
                check_permit(ctx, FETCH, &permit)?;
                Ok((staged, permit))
            },
            |_| "staging finished".into(),
        );
        let (mut stage, permit) = if let Some(signal) = ctx.cancel() {
            tokio::select! {
                biased;
                () = signal.cancelled() => return Err(ToolError::Cancelled(FETCH.into())),
                result = work => result,
            }
        } else {
            work.await
        }?;
        let preview = &stage.preview;
        let result = serde_json::to_string_pretty(&FetchResult {
            name: &preview.name,
            description: truncate_args(&preview.description, 2048),
            source: &preview.source,
            source_type: preview.source_type.label(),
            files: &preview.files,
            body_preview: &preview.body_preview,
            stage_id: &preview.stage_id,
        })
        .map_err(|_| ToolError::Execution("skill_fetch: could not encode preview".into()))?;
        check_permit(ctx, FETCH, &permit)?;
        stage.delivered = true;
        Ok(result)
    }

    async fn commit(&self, ctx: &ExecContext, raw: &str) -> Result<String, ToolError> {
        const FIELDS: &[&str] = &["stage_id", "name", "source", "scope", "force"];
        let args: CommitArgs = unmarshal_strict(COMMIT, raw, FIELDS)?;
        for (field, value) in [
            ("stage_id", &args.stage_id),
            ("name", &args.name),
            ("source", &args.source),
            ("scope", &args.scope),
        ] {
            require_field(COMMIT, field, value, raw, FIELDS)?;
        }
        let project = match args.scope.as_str() {
            "user" => false,
            "project" => true,
            _ => {
                return Err(ToolError::InvalidArgs(
                    "skill_commit: scope must be 'user' or 'project'".into(),
                ));
            }
        };
        if args.stage_id.len() != 32
            || !args
                .stage_id
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(ToolError::InvalidArgs(
                "skill_commit: invalid stage_id".into(),
            ));
        }
        check_workflow(ctx, COMMIT)?;
        let preview = self
            .stages
            .peek(&args.stage_id)
            .map_err(|err| state_error(COMMIT, err))?;
        if args.name != preview.name {
            return Err(ToolError::InvalidArgs(
                "skill_commit: name mismatch with staged skill".into(),
            ));
        }
        if args.source != preview.source {
            return Err(ToolError::InvalidArgs(
                "skill_commit: source mismatch with staged skill".into(),
            ));
        }
        let policy_cwd = ctx.policy().cwd();
        let base = if project {
            self.options.cwd.clone()
        } else {
            self.options.user_skills_dir.clone()
        };
        let name = preview.name.clone();
        let prepare_ctx = ctx.clone();
        let target = tokio::task::spawn_blocking(move || {
            check_workflow(&prepare_ctx, COMMIT)?;
            prepare_install_target(&name, project, &base).map_err(|err| state_error(COMMIT, err))
        })
        .await
        .map_err(|_| worker_error(COMMIT))??;
        let physical = target.path().to_owned();
        let action = Action {
            kind: Kind::SkillInstall,
            command: Some(format!("overwrite: {}", args.force)),
            path: Some(physical.clone()),
            read_only: false,
            display: Display {
                skill_name: Some(preview.name.clone()),
                skill_source: Some(preview.source.clone()),
                skill_target: Some(physical.display().to_string()),
                ..Display::default()
            },
        };
        let permit = wait_for_approval(
            ctx,
            COMMIT,
            ctx.policy().authorize_skill_commit(&action, args.force),
        )
        .await?;
        check_approved_cwd(&permit, &policy_cwd)?;
        let opts = CommitOptions {
            expected_name: Some(preview.name.clone()),
            expected_source: Some(preview.source),
            expected_content_digest: Some(preview.content_digest),
            project,
            force: args.force,
            ..CommitOptions::default()
        };
        let stages = Arc::clone(&self.stages);
        let report_path = physical.clone();
        let installed = self
            .tasks
            .run(
                COMMIT,
                ctx,
                move |ctx| {
                    run_checked(ctx, COMMIT, &permit, |gate| {
                        stages.commit_prepared(&args.stage_id, &opts, target, gate)
                    })
                },
                move |installed| {
                    format!(
                        "installed {:?} at {}",
                        installed.name,
                        report_path.display()
                    )
                },
            )
            .await?;
        let scope = if project { "project" } else { "user" };
        let mut output = format!(
            "Installed {:?} at {} ({scope} scope). Run /new or restart to use the skill.",
            installed.name,
            physical.display()
        );
        for warning in &installed.warnings {
            let message = if warning.starts_with("could not remove skill staging") {
                "staged package cleanup failed"
            } else if warning.starts_with("could not clean up published skill") {
                "installation transaction cleanup failed"
            } else {
                "package had both SKILL.md and lowercase skill.md; used SKILL.md"
            };
            output.push_str("\nWarning: ");
            output.push_str(message);
        }
        Ok(output)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchArgs {
    #[serde(default)]
    source: String,
    #[serde(default, deserialize_with = "present_string")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    subpath: Option<String>,
    #[serde(default, deserialize_with = "present_string")]
    sha256: Option<String>,
}

fn present_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Serialize)]
struct FetchResult<'a> {
    name: &'a str,
    description: String,
    source: &'a str,
    source_type: &'static str,
    files: &'a [String],
    body_preview: &'a str,
    stage_id: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitArgs {
    #[serde(default)]
    stage_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    force: bool,
}

struct UndeliveredStage {
    stages: Arc<StageStore>,
    preview: StagePreview,
    delivered: bool,
}

impl Drop for UndeliveredStage {
    fn drop(&mut self) {
        if !self.delivered {
            let _ = self.stages.discard(&self.preview.stage_id);
        }
    }
}

struct Fetch(Arc<SkillInstallTools>);
struct Commit(Arc<SkillInstallTools>);

impl Tool for Fetch {
    fn name(&self) -> &str {
        FETCH
    }
    fn description(&self) -> &str {
        "Stage and validate a skill package for review. Returns a private stage_id and preview for use with skill_commit."
    }
    fn schema_json(&self) -> &str {
        FETCH_SCHEMA
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.0.fetch(ctx, raw))
    }
}

impl Tool for Commit {
    fn name(&self) -> &str {
        COMMIT
    }
    fn description(&self) -> &str {
        "Install a staged skill in the scope chosen by the user. The new skill is available after /new or a restart."
    }
    fn schema_json(&self) -> &str {
        COMMIT_SCHEMA
    }
    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(self.0.commit(ctx, raw))
    }
}

fn require_field(
    tool: &str,
    field: &str,
    value: &str,
    raw: &str,
    fields: &[&str],
) -> Result<(), ToolError> {
    if value.trim().is_empty() {
        return Err(missing_field(tool, field, raw, fields));
    }
    Ok(())
}

fn check_cancel(ctx: &ExecContext, tool: &str) -> Result<(), ToolError> {
    if ctx.is_cancelled() {
        return Err(ToolError::Cancelled(tool.into()));
    }
    Ok(())
}

fn check_workflow(ctx: &ExecContext, tool: &str) -> Result<(), ToolError> {
    check_cancel(ctx, tool)?;
    if ctx.workflow() == Workflow::PlanAnalyze {
        return Err(PermissionError::denied(format!("plan mode: {tool} is not allowed")).into());
    }
    Ok(())
}

fn check_permit(ctx: &ExecContext, tool: &str, permit: &EffectPermit) -> Result<(), ToolError> {
    check_cancel(ctx, tool)?;
    permit.verify()?;
    Ok(())
}

fn run_checked<T>(
    ctx: &ExecContext,
    tool: &str,
    permit: &EffectPermit,
    run: impl FnOnce(&mut dyn FnMut() -> Result<(), SkillMgrError>) -> Result<T, SkillMgrError>,
) -> Result<T, ToolError> {
    let mut interruption = None;
    let result = run(&mut || {
        check_permit(ctx, tool, permit).map_err(|err| {
            interruption = Some(err);
            SkillMgrError::EffectInterrupted
        })
    });
    match result {
        Err(SkillMgrError::EffectInterrupted) if interruption.is_some() => {
            Err(interruption.expect("recorded policy or cancellation failure"))
        }
        Err(err) => Err(state_error(tool, err)),
        Ok(result) => Ok(result),
    }
}

fn check_approved_cwd(
    permit: &EffectPermit,
    requested_cwd: &std::path::Path,
) -> Result<(), ToolError> {
    if permit.cwd() != requested_cwd {
        return Err(
            PermissionError::denied("session directory changed before skill approval").into(),
        );
    }
    Ok(())
}

async fn wait_for_approval(
    ctx: &ExecContext,
    tool: &str,
    approve: impl Future<Output = Result<EffectPermit, PermissionError>>,
) -> Result<EffectPermit, ToolError> {
    check_workflow(ctx, tool)?;
    let permit = if let Some(signal) = ctx.cancel() {
        tokio::select! {
            biased;
            () = signal.cancelled() => return Err(ToolError::Cancelled(tool.into())),
            result = approve => result?,
        }
    } else {
        approve.await?
    };
    Ok(permit)
}

fn worker_error(tool: &str) -> ToolError {
    ToolError::Execution(format!("{tool}: blocking skill operation failed"))
}

fn state_error(tool: &str, err: SkillMgrError) -> ToolError {
    // Manager diagnostics can contain private checkout, package or transaction paths.
    // Project only the failure category and safe OS error kind.
    let category = match err {
        SkillMgrError::InvalidInput(_) => "invalid skill source, options, or install target",
        SkillMgrError::InvalidName(_) => "invalid skill name",
        SkillMgrError::NameMismatch { .. } => "staged skill name mismatch",
        SkillMgrError::AlreadyExists(_) => "target already exists; overwrite requires approval",
        SkillMgrError::NotFound(_) => "skill or install directory not found",
        SkillMgrError::BuiltinProtected(_) => "built-in skill is protected",
        SkillMgrError::MissingSidecar(_) => "missing installation metadata",
        SkillMgrError::InvalidSidecar { .. } => "invalid installation metadata",
        SkillMgrError::InvalidSkill(_) => "source does not contain a valid skill package",
        SkillMgrError::Fetch(_) => "source fetch failed",
        SkillMgrError::ChecksumMismatch { .. } => "archive checksum mismatch",
        SkillMgrError::UnsafeArchivePath(_) => "unsafe path in skill package",
        SkillMgrError::ArchiveLimitExceeded(_) => "skill package exceeds archive limits",
        SkillMgrError::UnsupportedArchive(_) => "unsupported skill archive format",
        SkillMgrError::UnknownStageId(_) => "unknown stage_id for this session",
        SkillMgrError::StageBusy(_) => "stage is already being committed",
        SkillMgrError::TargetChanged(_) => "installation target changed",
        SkillMgrError::EffectInterrupted => "installation was interrupted before publication",
        SkillMgrError::ReservedMetadata(_) => {
            "skill package contains reserved installation metadata"
        }
        SkillMgrError::RecoveryRequired(_) => "installation recovery is required",
        SkillMgrError::PublishRollback { .. } => {
            "publication and rollback failed; installation recovery is required"
        }
        SkillMgrError::StageDigestMismatch { .. } => "staged skill content digest mismatch",
        SkillMgrError::Io { source, .. } => {
            return ToolError::Execution(format!("{tool}: skill I/O failed ({})", source.kind()));
        }
    };
    ToolError::Execution(format!("{tool}: {category}"))
}
