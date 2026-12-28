//! Two-axis permission policy (`Preference` x `Workflow`) and handle-anchored
//! two-phase filesystem path authorization.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use crate::callbacks::{ApprovalCallback, ApprovalDecision, ApprovalRequest};

#[cfg(test)]
mod effects_tests;

/// Frozen protocol prefix for all permission denials.
pub const ERR_DENIED_PREFIX: &str = "permission denied";

const MAX_SYMLINK_HOPS: usize = 40;

/// Category of a guarded tool action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Bash,
    Write,
    Edit,
    Read,
    MemoryRemember,
    SkillInstall,
    Git,
    EnterWorktree,
    ExitWorktree,
    DiscardWorktree,
}

impl Kind {
    /// Returns the frozen wire/protocol string name for this action kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Read => "read",
            Self::MemoryRemember => "memory_remember",
            Self::SkillInstall => "skill_install",
            Self::Git => "git",
            Self::EnterWorktree => "enter_worktree",
            Self::ExitWorktree => "exit_worktree",
            Self::DiscardWorktree => "discard_worktree",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// User-intent strictness axis (`Deny < Ask < Yolo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Preference {
    Deny = 0,
    Ask = 1,
    Yolo = 2,
}

impl Preference {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Ask => "ask",
            Self::Yolo => "yolo",
        }
    }
}

impl fmt::Display for Preference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Orthogonal workflow ceremony axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Workflow {
    None = 0,
    PlanAnalyze = 1,
    PlanExecute = 2,
}

impl Workflow {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::PlanAnalyze => "plan-analyze",
            Self::PlanExecute => "plan-execute",
        }
    }
}

impl fmt::Display for Workflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Rendering hints surfaced to interactive approval callbacks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Display {
    pub diff: Option<String>,
    pub memory_name: Option<String>,
    pub memory_tagline: Option<String>,
    pub skill_name: Option<String>,
    pub skill_source: Option<String>,
    pub skill_target: Option<String>,
}

/// Single guarded action evaluated by [`Policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub kind: Kind,
    pub path: Option<PathBuf>,
    pub command: Option<String>,
    pub read_only: bool,
    pub display: Display,
}

impl Action {
    /// Projects this action into the M2.0 frozen [`ApprovalRequest`] DTO.
    pub fn to_approval_request(&self) -> ApprovalRequest {
        let summary = match self.kind {
            Kind::Bash => {
                let cmd = self.command.as_deref().unwrap_or("");
                format!("bash: {}", shorten(cmd, 80))
            }
            Kind::Write | Kind::Edit | Kind::Read => match &self.path {
                Some(p) => format!("{}: {}", self.kind.as_str(), p.display()),
                None => self.kind.as_str().to_string(),
            },
            Kind::MemoryRemember => {
                let name = self.display.memory_name.as_deref().unwrap_or("");
                match self.display.memory_tagline.as_deref() {
                    Some(tag) if !tag.is_empty() => format!("save memory: {name} — {tag}"),
                    _ => format!("save memory: {name}"),
                }
            }
            Kind::SkillInstall => {
                let name = self.display.skill_name.as_deref().unwrap_or("");
                let src = self.display.skill_source.as_deref().unwrap_or("");
                let dst = self.display.skill_target.as_deref().unwrap_or("");
                if !dst.is_empty() {
                    format!("install {name} from {src} to {dst}")
                } else if !src.is_empty() {
                    format!("install {name} from {src}")
                } else {
                    format!("install {name}")
                }
            }
            Kind::Git => "git".to_string(),
            Kind::EnterWorktree => format!(
                "create worktree ({})",
                self.command.as_deref().unwrap_or("")
            ),
            Kind::ExitWorktree => format!(
                "exit worktree ({}): {}",
                self.command.as_deref().unwrap_or("keep"),
                self.path
                    .as_deref()
                    .unwrap_or_else(|| Path::new(""))
                    .display()
            ),
            Kind::DiscardWorktree => format!(
                "exit worktree ({}): {}",
                self.command.as_deref().unwrap_or("discard"),
                self.path
                    .as_deref()
                    .unwrap_or_else(|| Path::new(""))
                    .display()
            ),
        };

        ApprovalRequest {
            kind: self.kind.as_str().to_string(),
            path: self.path.clone(),
            command: self.command.clone(),
            diff: self.display.diff.clone(),
            summary,
        }
    }
}

/// Cross-platform handle-bound file identity used to tie pre-reads to writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl FileIdentity {
    /// Extracts handle-bound identity directly from an open [`File`].
    pub fn from_file(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        let size = meta.len();
        let modified = meta.modified().ok();
        let (dev, ino) = platform_file_id(file, &meta)?;
        Ok(Self {
            dev,
            ino,
            size,
            modified,
        })
    }

    /// Returns `true` iff both identities refer to the same file and version.
    ///
    /// Fails closed (`false`) when either side has `modified == None`.
    pub fn matches(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (self.modified, other.modified) else {
            return false;
        };
        self.dev == other.dev && self.ino == other.ino && self.size == other.size && a == b
    }
}

/// Shallow directory entry returned by [`PreparedTarget::open_read_or_list_dir_verified`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Unified safe read result produced from a handle-anchored [`PreparedTarget`].
#[derive(Debug)]
pub enum VerifiedRead {
    File { file: File, identity: FileIdentity },
    Dir { entries: Vec<VerifiedDirEntry> },
}

pub(crate) struct VerifiedDirectory {
    anchor: TargetAnchor,
}

pub(crate) struct DirectoryEntry {
    pub(crate) name: OsString,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    is_regular: bool,
}

pub(crate) enum ReadNode {
    File { file: File, identity: FileIdentity },
    Directory(VerifiedDirectory),
}

impl ReadNode {
    pub(crate) fn verify_scope(&self, boundary: Option<&Path>) -> Result<(), PermissionError> {
        match self {
            Self::File { file, .. } => verify_file_scope(file, boundary),
            Self::Directory(dir) => dir.verify_scope(boundary),
        }
    }
}

impl VerifiedDirectory {
    pub(crate) fn verify_scope(&self, boundary: Option<&Path>) -> Result<(), PermissionError> {
        if let Some(root) = boundary {
            verify_inside(root, &platform_anchor_current_path(&self.anchor)?)?;
        }
        Ok(())
    }

    pub(crate) fn entries(
        &self,
        boundary: Option<&Path>,
    ) -> Result<Vec<DirectoryEntry>, PermissionError> {
        self.verify_scope(boundary)?;
        let mut entries = platform_directory_entries(&self.anchor)?;
        self.verify_scope(boundary)?;
        entries.retain(|e| e.is_regular);
        Ok(entries)
    }

    pub(crate) fn open_child(
        &self,
        name: &std::ffi::OsStr,
        boundary: Option<&Path>,
    ) -> Result<ReadNode, PermissionError> {
        self.verify_scope(boundary)?;
        let child = platform_open_child(&self.anchor, name)?;
        child.verify_scope(boundary)?;
        Ok(child)
    }
}

/// Monotonic restriction applied by [`Policy::spawn`] and [`Policy::tighten`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Restriction {
    pub pref: Option<Preference>,
    pub workflow: Option<Workflow>,
}

/// Error returned by [`Policy`] and [`PreparedTarget`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionError {
    Denied(String),
    InvalidPolicy(String),
}

impl PermissionError {
    /// Constructs a [`PermissionError::Denied`] error.
    pub fn denied(detail: impl Into<String>) -> Self {
        Self::Denied(detail.into())
    }

    /// Reports whether this error represents a policy denial.
    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Denied(_))
    }
}

impl fmt::Display for PermissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied(detail) => write!(f, "{ERR_DENIED_PREFIX}: {detail}"),
            Self::InvalidPolicy(detail) => write!(f, "invalid permission policy: {detail}"),
        }
    }
}

impl std::error::Error for PermissionError {}

/// Best-effort checkpoint hook fired immediately before allowing a destructive action.
pub type DestructiveHook = Arc<dyn Fn(&Action) + Send + Sync>;

/// Phase-1 handle-anchored path target produced by [`Policy::prepare_path`].
#[derive(Debug)]
pub struct PreparedTarget {
    physical: PathBuf,
    phys_root: Option<PathBuf>,
    within_cwd: bool,
    cwd_snapshot: PathBuf,
    cwd_generation: u64,
    anchor: TargetAnchor,
}

pub(crate) struct PreparedCreate {
    anchor: TargetAnchor,
    physical_parent: PathBuf,
}

#[derive(Debug)]
pub(crate) enum CreateFileError {
    AlreadyExists(PermissionError),
    NotCreated(PermissionError),
    Other(PermissionError),
}

impl From<PermissionError> for CreateFileError {
    fn from(error: PermissionError) -> Self {
        Self::Other(error)
    }
}

impl PreparedCreate {
    pub(crate) fn handle(&self) -> Result<File, PermissionError> {
        platform_fs::duplicate_dir(&self.anchor)
    }

    pub(crate) fn create(&self, permit: &EffectPermit) -> Result<File, CreateFileError> {
        let verify = || {
            permit.verify()?;
            let actual = platform_anchor_current_path(&self.anchor)?;
            verify_same_path(&self.physical_parent, &actual)
        };
        verify().map_err(CreateFileError::NotCreated)?;
        platform_fs::create_leaf(&self.anchor)
    }
}

impl PreparedTarget {
    /// Returns the resolved physical path (anchored existing directory + validated tail).
    pub fn physical(&self) -> &Path {
        &self.physical
    }

    /// Reports whether this target resolved inside the policy working directory.
    pub fn within_cwd(&self) -> bool {
        self.within_cwd
    }

    /// Opens an existing regular file strictly through the anchored directory handle.
    pub fn open_read_verified(&self) -> Result<(File, FileIdentity), PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        if self.anchor.tail.is_empty() {
            return Err(PermissionError::denied(
                "target path is a directory, not a regular file",
            ));
        }
        platform_open_read_verified(&self.anchor)
    }

    /// Opens an existing regular file OR lists a directory strictly through the anchored handle.
    pub fn open_read_or_list_dir_verified(&self) -> Result<VerifiedRead, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        platform_open_read_or_list_dir_verified(&self.anchor)
    }

    pub(crate) fn read_boundary(
        &self,
        permit: &EffectPermit,
    ) -> Result<Option<&Path>, PermissionError> {
        permit.verify()?;
        if permit.workflow() != Workflow::PlanAnalyze {
            return Ok(None);
        }
        self.workspace_read_boundary()
    }

    pub(crate) fn direct_read_boundary(
        &self,
        permit: &EffectPermit,
    ) -> Result<Option<&Path>, PermissionError> {
        permit.verify()?;
        if !self.within_cwd {
            return Ok(None);
        }
        self.workspace_read_boundary()
    }

    fn workspace_read_boundary(&self) -> Result<Option<&Path>, PermissionError> {
        let root = self
            .phys_root
            .as_deref()
            .ok_or_else(|| PermissionError::denied("missing physical root for workspace read"))?;
        verify_inside(root, &platform_anchor_current_path(&self.anchor)?)?;
        Ok(Some(root))
    }

    pub(crate) fn open_read_node(
        &self,
        boundary: Option<&Path>,
    ) -> Result<ReadNode, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        if let Some(root) = boundary {
            verify_inside(root, &platform_anchor_current_path(&self.anchor)?)?;
        }
        let node = platform_open_read_node(&self.anchor)?;
        node.verify_scope(boundary)?;
        Ok(node)
    }

    /// Creates missing parent directories and a brand-new file strictly under the anchored handle.
    pub fn open_create_new_verified(&self) -> Result<File, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        if self.anchor.tail.is_empty() {
            return Err(PermissionError::denied(
                "cannot create file: target path points to an existing directory",
            ));
        }
        self.verify_anchor_still_within_cwd()?;
        platform_open_create_new_verified(&self.anchor)
    }

    pub(crate) fn prepare_create_parent(
        &self,
        permit: &EffectPermit,
    ) -> Result<PreparedCreate, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        let parent = self
            .physical
            .parent()
            .filter(|_| !self.anchor.tail.is_empty())
            .ok_or_else(|| {
                PermissionError::denied("cannot create a file at an existing directory")
            })?;
        let anchor = platform_fs::prepare_create_parent(&self.anchor, |current, remaining| {
            permit.verify()?;
            let expected = parent
                .ancestors()
                .nth(remaining)
                .ok_or_else(|| PermissionError::denied("invalid anchored parent depth"))?;
            verify_same_path(expected, current)
        })?;
        let actual = platform_anchor_current_path(&anchor)?;
        verify_same_path(parent, &actual)?;
        Ok(PreparedCreate {
            anchor,
            physical_parent: parent.into(),
        })
    }

    pub(crate) fn parent_handle(&self) -> Result<File, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        if self.anchor.tail.is_empty() {
            return Err(PermissionError::denied("file path points to a directory"));
        }
        platform_fs::open_parent(&self.anchor)
    }

    pub(crate) fn verify_write_handle(&self, file: &File) -> Result<(), PermissionError> {
        let actual = platform_file_current_path(file)?;
        verify_same_path(&self.physical, &actual)
    }

    pub(crate) fn open_edit_existing_verified(
        &self,
        expected: &FileIdentity,
    ) -> Result<File, PermissionError> {
        self.open_existing_for_change(expected, true)
    }

    /// Opens an existing regular file for writing through the anchored handle and verifies
    /// that its live handle identity still matches `expected`.
    pub fn open_write_existing_verified(
        &self,
        expected: &FileIdentity,
    ) -> Result<File, PermissionError> {
        self.open_existing_for_change(expected, false)
    }

    fn open_existing_for_change(
        &self,
        expected: &FileIdentity,
        read: bool,
    ) -> Result<File, PermissionError> {
        validate_tail_segments(&self.anchor.tail)?;
        if self.anchor.tail.is_empty() {
            return Err(PermissionError::denied(
                "target path is a directory, not a regular file",
            ));
        }
        self.verify_anchor_still_within_cwd()?;
        let file = platform_fs::open_write_existing_verified(&self.anchor, read)?;
        let current = FileIdentity::from_file(&file)
            .map_err(|e| PermissionError::denied(format!("stat opened file: {e}")))?;
        if !expected.matches(&current) {
            return Err(PermissionError::denied(
                "file changed between pre-read and write; refusing to overwrite",
            ));
        }
        Ok(file)
    }

    fn verify_anchor_still_within_cwd(&self) -> Result<(), PermissionError> {
        if !self.within_cwd {
            return Ok(());
        }
        let Some(phys_root) = &self.phys_root else {
            return Err(PermissionError::denied(
                "missing physical root for in-workspace pre-write check",
            ));
        };
        let current_anchor_path = platform_anchor_current_path(&self.anchor)?;
        if !is_path_within(phys_root, &current_anchor_path) {
            return Err(PermissionError::denied(format!(
                "anchored directory moved outside working directory {}",
                phys_root.display()
            )));
        }
        Ok(())
    }
}

struct PolicyState {
    pref: Preference,
    workflow: Workflow,
    cwd: PathBuf,
    confine_writes: bool,
    approval_cb: Option<Arc<dyn ApprovalCallback>>,
    on_destructive: Option<DestructiveHook>,
    pre_approved: bool,
    always_allow: HashSet<Kind>,
    generation: u64,
    cwd_generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Evaluation {
    Legacy,
    Effect,
    FileChange { generation: u64 },
    SkillStage,
    ForceInstall,
}

impl Evaluation {
    fn uses_session_grant(self) -> bool {
        !matches!(self, Self::SkillStage | Self::ForceInstall)
    }
}

#[derive(Debug)]
struct PolicySnapshot {
    generation: u64,
    cwd: PathBuf,
    workflow: Workflow,
}

/// Approval and the policy generation it covered. Check at each effect boundary.
#[derive(Debug)]
pub(crate) struct EffectPermit {
    policy: Arc<Policy>,
    snapshot: PolicySnapshot,
}

impl EffectPermit {
    pub(crate) fn verify(&self) -> Result<(), PermissionError> {
        let state = self.policy.state.read().unwrap_or_else(|e| e.into_inner());
        if state.generation != self.snapshot.generation || state.cwd != self.snapshot.cwd {
            return Err(PermissionError::denied(
                "policy changed after tool authorization",
            ));
        }
        Ok(())
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.snapshot.cwd
    }

    pub(crate) fn workflow(&self) -> Workflow {
        self.snapshot.workflow
    }
}

/// Thread-safe, two-axis permission policy for an agent or subagent session.
pub struct Policy {
    state: RwLock<PolicyState>,
}

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("Policy")
            .field("pref", &guard.pref)
            .field("workflow", &guard.workflow)
            .field("cwd", &guard.cwd)
            .field("pre_approved", &guard.pre_approved)
            .field("always_allow", &guard.always_allow)
            .field("generation", &guard.generation)
            .field("has_approval_cb", &guard.approval_cb.is_some())
            .field("has_on_destructive", &guard.on_destructive.is_some())
            .finish()
    }
}

impl Policy {
    /// Creates a new policy anchored at `cwd` with initial [`Workflow::None`].
    pub fn new(cwd: impl AsRef<Path>, pref: Preference) -> Result<Self, PermissionError> {
        let abs = absolutize_cwd(cwd.as_ref())?;
        Ok(Self {
            state: RwLock::new(PolicyState {
                pref,
                workflow: Workflow::None,
                cwd: abs,
                confine_writes: false,
                approval_cb: None,
                on_destructive: None,
                pre_approved: false,
                always_allow: HashSet::new(),
                generation: 0,
                cwd_generation: 0,
            }),
        })
    }

    /// Re-points the policy working directory (used by ACP `session/new` handshake).
    pub fn reanchor(&self, cwd: impl AsRef<Path>) -> Result<(), PermissionError> {
        let abs = absolutize_cwd(cwd.as_ref())?;
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if guard.confine_writes && abs != guard.cwd {
            return Err(PermissionError::denied(
                "cannot change an unattended worktree boundary",
            ));
        }
        guard.cwd = abs;
        guard.generation = guard.generation.wrapping_add(1);
        guard.cwd_generation = guard.cwd_generation.wrapping_add(1);
        Ok(())
    }

    /// Registers or clears the interactive [`ApprovalCallback`].
    pub fn set_approval_callback(&self, cb: Option<Arc<dyn ApprovalCallback>>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.approval_cb = cb;
    }

    /// Registers or clears the destructive-action checkpoint hook.
    pub fn set_on_destructive(&self, hook: Option<DestructiveHook>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.on_destructive = hook;
    }

    pub fn pref(&self) -> Preference {
        self.state.read().unwrap_or_else(|e| e.into_inner()).pref
    }

    /// Updates [`Preference`], clears per-kind session grants, and bumps generation.
    pub fn set_pref(&self, pref: Preference) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.pref = pref;
        guard.always_allow.clear();
        guard.generation = guard.generation.wrapping_add(1);
    }

    pub fn workflow(&self) -> Workflow {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .workflow
    }

    /// Updates [`Workflow`], resets `pre_approved` and `always_allow`, and bumps generation.
    pub fn set_workflow(&self, workflow: Workflow) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.workflow = workflow;
        guard.pre_approved = false;
        guard.always_allow.clear();
        guard.generation = guard.generation.wrapping_add(1);
    }

    pub fn pre_approved(&self) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .pre_approved
    }

    pub fn set_pre_approved(&self, approved: bool) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.pre_approved = approved;
        guard.generation = guard.generation.wrapping_add(1);
    }

    pub fn set_always_allow(&self, kind: Kind) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.always_allow.insert(kind);
    }

    pub fn always_allowed(&self, kind: Kind) -> bool {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .always_allow
            .contains(&kind)
    }

    pub fn cwd(&self) -> PathBuf {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .cwd
            .clone()
    }

    pub fn is_yolo(&self) -> bool {
        self.pref() == Preference::Yolo
    }

    pub fn is_plan(&self) -> bool {
        self.workflow() != Workflow::None
    }

    /// Resolves `path` lexically against this policy's `cwd` (without touching process cwd).
    pub fn resolve(&self, path: impl AsRef<Path>) -> Result<PathBuf, PermissionError> {
        let raw = path.as_ref();
        if raw.as_os_str().is_empty() {
            return Err(PermissionError::denied("path cannot be empty"));
        }
        let cwd = self.cwd();
        let combined = join_against_cwd(&cwd, raw)?;
        Ok(lexical_clean(&combined))
    }

    /// Phase 1: performs a single-pass component-by-component handle walk to anchor
    /// the deepest existing directory handle and compute `physical` and `within_cwd`.
    pub fn prepare_path(
        &self,
        raw_path: impl AsRef<Path>,
    ) -> Result<PreparedTarget, PermissionError> {
        let raw = raw_path.as_ref();
        if raw.as_os_str().is_empty() {
            return Err(PermissionError::denied("path cannot be empty"));
        }
        let (cwd_snapshot, cwd_generation) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            (guard.cwd.clone(), guard.cwd_generation)
        };

        let abs_target = join_against_cwd(&cwd_snapshot, raw)?;
        platform_prepare_path(&cwd_snapshot, &abs_target, cwd_generation)
    }

    /// Phase 2: runs the full permission decision against an already-prepared target.
    ///
    /// Always derives the evaluated/displayed file path from `target.physical()`,
    /// and validates `cwd` atomically under the same policy read lock as the
    /// decision snapshot so a concurrent [`Policy::reanchor`] cannot mix an old
    /// `within_cwd` boundary with a new policy snapshot.
    pub async fn approve_prepared_path(
        &self,
        target: &PreparedTarget,
        action: &Action,
    ) -> Result<(), PermissionError> {
        let mut effective = action.clone();
        effective.path = Some(target.physical.clone());
        self.evaluate(&effective, Some(target), Evaluation::Legacy)
            .await
            .map(|_| ())
    }

    /// Convenience single-phase wrapper combining [`Policy::prepare_path`] and
    /// [`Policy::approve_prepared_path`].
    pub async fn authorize_path(&self, action: &Action) -> Result<PreparedTarget, PermissionError> {
        let Some(raw) = &action.path else {
            return Err(PermissionError::denied(format!(
                "{} requires a path",
                action.kind.as_str()
            )));
        };
        let target = self.prepare_path(raw)?;
        self.approve_prepared_path(&target, action).await?;
        Ok(target)
    }

    /// Spawns a child [`Policy`] rooted at `cwd` with monotonic restrictions.
    ///
    /// Never inherits `pre_approved`, `always_allow`, `approval_cb`, or `on_destructive`.
    pub fn spawn(
        &self,
        cwd: impl AsRef<Path>,
        restriction: Restriction,
    ) -> Result<Self, PermissionError> {
        let (parent_pref, parent_wf, write_boundary) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            (
                guard.pref,
                guard.workflow,
                guard.confine_writes.then(|| guard.cwd.clone()),
            )
        };

        let child_pref = restriction.pref.unwrap_or(parent_pref);
        let child_wf = restriction.workflow.unwrap_or(parent_wf);

        if child_pref > parent_pref {
            return Err(PermissionError::InvalidPolicy(format!(
                "spawn would loosen Preference (parent={parent_pref}, child={child_pref})"
            )));
        }

        match parent_wf {
            Workflow::PlanAnalyze => {
                if child_wf != Workflow::PlanAnalyze {
                    return Err(PermissionError::InvalidPolicy(format!(
                        "spawn under {parent_wf} must stay {parent_wf} (got {child_wf})"
                    )));
                }
            }
            Workflow::PlanExecute => {
                if child_wf != Workflow::PlanExecute && child_wf != Workflow::PlanAnalyze {
                    return Err(PermissionError::InvalidPolicy(format!(
                        "spawn under {parent_wf} cannot escape to {child_wf}"
                    )));
                }
            }
            Workflow::None => {}
        }

        let abs = absolutize_cwd(cwd.as_ref())?;
        if write_boundary
            .as_ref()
            .is_some_and(|boundary| *boundary != abs)
        {
            return Err(PermissionError::denied(
                "cannot change an unattended worktree boundary",
            ));
        }
        Ok(Self {
            state: RwLock::new(PolicyState {
                pref: child_pref,
                workflow: child_wf,
                cwd: abs,
                confine_writes: write_boundary.is_some(),
                approval_cb: None,
                on_destructive: None,
                pre_approved: false,
                always_allow: HashSet::new(),
                generation: 0,
                cwd_generation: 0,
            }),
        })
    }

    /// Gives an unattended child a fixed checkout and restricts file changes to it.
    pub fn spawn_confined(
        &self,
        cwd: impl AsRef<Path>,
        restriction: Restriction,
    ) -> Result<Self, PermissionError> {
        let mut child = self.spawn(cwd, restriction)?;
        child
            .state
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .confine_writes = true;
        Ok(child)
    }

    /// Convenience wrapper for `self.spawn(self.cwd(), restriction)`.
    pub fn tighten(&self, restriction: Restriction) -> Result<Self, PermissionError> {
        self.spawn(self.cwd(), restriction)
    }

    /// Evaluates `action` against the two-axis policy and invokes `on_destructive` on allow.
    pub async fn check(&self, action: &Action) -> Result<(), PermissionError> {
        self.evaluate(action, None, Evaluation::Legacy)
            .await
            .map(|_| ())
    }

    pub(crate) async fn authorize_effect(
        self: &Arc<Self>,
        action: &Action,
    ) -> Result<EffectPermit, PermissionError> {
        self.issue_permit(action, None, Evaluation::Effect).await
    }

    pub(crate) async fn authorize_prepared_read(
        self: &Arc<Self>,
        target: &PreparedTarget,
    ) -> Result<EffectPermit, PermissionError> {
        let action = Action {
            kind: Kind::Read,
            path: Some(target.physical.clone()),
            command: None,
            read_only: true,
            display: Display::default(),
        };
        self.issue_permit(&action, Some(target), Evaluation::Effect)
            .await
    }

    /// Issues a permit for a tool's optional read without prompting for access.
    pub(crate) fn authorize_direct_read(
        self: &Arc<Self>,
        target: &PreparedTarget,
    ) -> Result<EffectPermit, PermissionError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        verify_prepared_cwd(target, &guard)?;
        let allowed = target.within_cwd
            || (guard.workflow != Workflow::PlanAnalyze
                && (guard.pref == Preference::Yolo
                    || (guard.pref == Preference::Ask
                        && guard.always_allow.contains(&Kind::Read))));
        if !allowed {
            return Err(PermissionError::denied("additional read requires approval"));
        }
        Ok(EffectPermit {
            policy: Arc::clone(self),
            snapshot: PolicySnapshot {
                generation: guard.generation,
                cwd: guard.cwd.clone(),
                workflow: guard.workflow,
            },
        })
    }

    pub(crate) fn preflight_file_change(
        self: &Arc<Self>,
        target: &PreparedTarget,
    ) -> Result<EffectPermit, PermissionError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        verify_prepared_cwd(target, &guard)?;
        verify_file_change_scope(target, &guard)?;
        Ok(EffectPermit {
            policy: Arc::clone(self),
            snapshot: PolicySnapshot {
                generation: guard.generation,
                cwd: guard.cwd.clone(),
                workflow: guard.workflow,
            },
        })
    }

    pub(crate) async fn approve_file_change(
        self: &Arc<Self>,
        target: &PreparedTarget,
        action: &Action,
        preflight: &EffectPermit,
    ) -> Result<EffectPermit, PermissionError> {
        if !Arc::ptr_eq(self, &preflight.policy) {
            return Err(PermissionError::denied(
                "file preview belongs to another policy",
            ));
        }
        let mut effective = action.clone();
        effective.path = Some(target.physical.clone());
        self.issue_permit(
            &effective,
            Some(target),
            Evaluation::FileChange {
                generation: preflight.snapshot.generation,
            },
        )
        .await
    }

    pub(crate) async fn authorize_skill_stage(
        self: &Arc<Self>,
        action: &Action,
    ) -> Result<EffectPermit, PermissionError> {
        self.issue_permit(action, None, Evaluation::SkillStage)
            .await
    }

    pub(crate) async fn authorize_skill_commit(
        self: &Arc<Self>,
        action: &Action,
        force: bool,
    ) -> Result<EffectPermit, PermissionError> {
        let mode = if force {
            Evaluation::ForceInstall
        } else {
            Evaluation::Effect
        };
        self.issue_permit(action, None, mode).await
    }

    /// Runs a short non-reentrant automatic effect while its workflow permits it.
    pub(crate) fn allow_automatic_effect<T>(&self, effect: impl FnOnce() -> T) -> Option<T> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        (guard.workflow != Workflow::PlanAnalyze && !guard.confine_writes).then(effect)
    }

    async fn issue_permit(
        self: &Arc<Self>,
        action: &Action,
        prepared: Option<&PreparedTarget>,
        mode: Evaluation,
    ) -> Result<EffectPermit, PermissionError> {
        let snapshot = self.evaluate(action, prepared, mode).await?;
        let permit = EffectPermit {
            policy: Arc::clone(self),
            snapshot,
        };
        permit.verify()?;
        Ok(permit)
    }

    /// Reports whether `action` is destructive (triggers checkpoint hook when allowed).
    pub fn is_destructive(action: &Action) -> bool {
        match action.kind {
            Kind::Write | Kind::Edit => true,
            Kind::Bash => !action.read_only,
            Kind::Read
            | Kind::MemoryRemember
            | Kind::SkillInstall
            | Kind::Git
            | Kind::EnterWorktree
            | Kind::ExitWorktree
            | Kind::DiscardWorktree => false,
        }
    }

    async fn evaluate(
        &self,
        action: &Action,
        prepared: Option<&PreparedTarget>,
        mode: Evaluation,
    ) -> Result<PolicySnapshot, PermissionError> {
        // Validate prepared target cwd & snapshot mutable policy state under ONE read lock
        // and release before any I/O or `.await`.
        let (
            pref,
            workflow,
            cwd,
            approval_cb,
            pre_approved,
            kind_granted,
            on_destructive,
            generation,
        ) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            if let Some(target) = prepared {
                verify_prepared_cwd(target, &guard)?;
                if let Evaluation::FileChange { generation } = mode {
                    if guard.generation != generation {
                        return Err(PermissionError::denied("policy changed after file preview"));
                    }
                    verify_file_change_scope(target, &guard)?;
                }
            }
            (
                guard.pref,
                guard.workflow,
                guard.cwd.clone(),
                guard.approval_cb.clone(),
                guard.pre_approved,
                mode.uses_session_grant() && guard.always_allow.contains(&action.kind),
                guard.on_destructive.clone(),
                guard.generation,
            )
        };
        let precomputed_within_cwd = prepared.map(|t| t.within_cwd);

        let decision = match workflow {
            // Read-only bash is a zero-process lookup, including during analysis.
            _ if action.kind == Kind::Bash && action.read_only => Ok(()),
            Workflow::PlanAnalyze => self.plan_analyze_gate(action, &cwd, precomputed_within_cwd),
            Workflow::PlanExecute
                if pre_approved && matches!(action.kind, Kind::Bash | Kind::Write | Kind::Edit) =>
            {
                Ok(())
            }
            Workflow::None | Workflow::PlanExecute => {
                self.pref_gate(
                    pref,
                    action,
                    &cwd,
                    approval_cb,
                    kind_granted,
                    generation,
                    precomputed_within_cwd,
                    mode,
                )
                .await
            }
        };

        decision?;
        if mode == Evaluation::Legacy
            && Self::is_destructive(action)
            && let Some(hook) = on_destructive
        {
            let _ = catch_unwind(AssertUnwindSafe(|| hook(action)));
        }

        Ok(PolicySnapshot {
            generation,
            cwd,
            workflow,
        })
    }

    fn plan_analyze_gate(
        &self,
        action: &Action,
        cwd: &Path,
        precomputed_within_cwd: Option<bool>,
    ) -> Result<(), PermissionError> {
        match action.kind {
            Kind::Read => {
                let inside = self.check_action_within_cwd(action, cwd, precomputed_within_cwd)?;
                if !inside {
                    return Err(PermissionError::denied(format!(
                        "plan mode: {} outside working directory {:?}",
                        action.kind.as_str(),
                        cwd
                    )));
                }
                Ok(())
            }
            Kind::Bash => Err(PermissionError::denied(
                "plan mode: bash is not allowed for this command — explore with read/grep/list_dir/git, or run a read-only inspector",
            )),
            Kind::Git => Ok(()),
            Kind::EnterWorktree | Kind::ExitWorktree | Kind::DiscardWorktree => Err(
                PermissionError::denied("worktree changes are unavailable during plan analysis"),
            ),
            Kind::Write | Kind::Edit => Err(PermissionError::denied(format!(
                "plan mode: {} is not allowed — produce a plan in your response instead",
                action.kind.as_str()
            ))),
            Kind::MemoryRemember => Err(PermissionError::denied(
                "plan mode: memory_remember is not allowed",
            )),
            Kind::SkillInstall => Err(PermissionError::denied(
                "plan mode: skill_install is not allowed — plan mode is read-only",
            )),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn pref_gate(
        &self,
        pref: Preference,
        action: &Action,
        cwd: &Path,
        approval_cb: Option<Arc<dyn ApprovalCallback>>,
        kind_granted: bool,
        snap_generation: u64,
        precomputed_within_cwd: Option<bool>,
        mode: Evaluation,
    ) -> Result<(), PermissionError> {
        if pref == Preference::Yolo {
            return Ok(());
        }

        let dangerous = match action.kind {
            Kind::Bash => true,
            Kind::Write | Kind::Edit | Kind::Read => {
                !self.check_action_within_cwd(action, cwd, precomputed_within_cwd)?
            }
            Kind::MemoryRemember => {
                if action
                    .display
                    .memory_name
                    .as_deref()
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(PermissionError::denied("memory_remember requires a name"));
                }
                true
            }
            Kind::SkillInstall => {
                if action
                    .display
                    .skill_name
                    .as_deref()
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(PermissionError::denied(
                        "skill_install requires a skill name",
                    ));
                }
                true
            }
            Kind::EnterWorktree | Kind::ExitWorktree | Kind::DiscardWorktree => true,
            Kind::Git => false,
        };

        if !dangerous {
            return Ok(());
        }

        // Per-kind session grant skips the interactive callback ONLY in Preference::Ask.
        if pref == Preference::Ask && kind_granted {
            return Ok(());
        }

        if pref == Preference::Ask
            && let Some(cb) = approval_cb
        {
            let mut req = action.to_approval_request();
            match mode {
                Evaluation::SkillStage => {
                    let name = action.display.skill_name.as_deref().unwrap_or("");
                    let source = action.display.skill_source.as_deref().unwrap_or("");
                    req.summary = format!("stage {name} from {source}");
                }
                Evaluation::ForceInstall => req.summary.push_str(" (force overwrite)"),
                _ => {}
            }
            let outcome = cb.approve(&req).await;
            return match outcome {
                Ok(ApprovalDecision::AllowOnce) => {
                    self.verify_unchanged_after_approval(snap_generation, cwd, None)
                }
                Ok(ApprovalDecision::AllowKindForSession) => self.verify_unchanged_after_approval(
                    snap_generation,
                    cwd,
                    mode.uses_session_grant().then_some(action.kind),
                ),
                Ok(ApprovalDecision::Deny { reason }) => {
                    let detail = match reason.as_deref() {
                        Some(r) if !r.is_empty() => {
                            format!("user declined {}: {r}", action.kind.as_str())
                        }
                        _ => format!("user declined {}", action.kind.as_str()),
                    };
                    Err(PermissionError::denied(detail))
                }
                Err(err) => Err(PermissionError::denied(format!(
                    "approval callback failed for {}: {err}",
                    action.kind.as_str()
                ))),
            };
        }

        Err(match action.kind {
            Kind::Bash => PermissionError::denied(format!(
                "bash is gated; re-run arbitrate with --yolo, or run the command yourself: {}",
                shorten(action.command.as_deref().unwrap_or(""), 80)
            )),
            Kind::MemoryRemember => PermissionError::denied(format!(
                "memory_remember {:?} is gated; re-run arbitrate with --yolo, or save the entry yourself",
                action.display.memory_name.as_deref().unwrap_or("")
            )),
            Kind::SkillInstall => {
                let name = action.display.skill_name.as_deref().unwrap_or("");
                let src = action.display.skill_source.as_deref().unwrap_or("");
                PermissionError::denied(format!(
                    "skill_install {name:?} from {src:?} is gated; re-run arbitrate with --yolo, or install the skill yourself with `arbitrate skill install {src}`"
                ))
            }
            Kind::EnterWorktree | Kind::ExitWorktree | Kind::DiscardWorktree => {
                PermissionError::denied(format!(
                    "{} requires approval or --yolo",
                    action.kind.as_str()
                ))
            }
            _ => PermissionError::denied(format!(
                "{} on {:?} is outside the working directory {:?} — re-run arbitrate with --yolo to allow",
                action.kind.as_str(),
                action.path.as_deref().unwrap_or_else(|| Path::new("")),
                cwd
            )),
        })
    }

    fn verify_unchanged_after_approval(
        &self,
        snap_generation: u64,
        snap_cwd: &Path,
        grant_kind: Option<Kind>,
    ) -> Result<(), PermissionError> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if guard.generation != snap_generation || guard.cwd != snap_cwd {
            return Err(PermissionError::denied(
                "policy state changed while awaiting approval",
            ));
        }
        if let Some(kind) = grant_kind {
            guard.always_allow.insert(kind);
        }
        Ok(())
    }

    fn check_action_within_cwd(
        &self,
        action: &Action,
        cwd: &Path,
        precomputed_within_cwd: Option<bool>,
    ) -> Result<bool, PermissionError> {
        if let Some(inside) = precomputed_within_cwd {
            return Ok(inside);
        }
        let Some(raw) = &action.path else {
            return Err(PermissionError::denied(format!(
                "{} requires a path",
                action.kind.as_str()
            )));
        };
        if raw.as_os_str().is_empty() {
            return Err(PermissionError::denied(format!(
                "{} requires a path",
                action.kind.as_str()
            )));
        }
        let abs_target = join_against_cwd(cwd, raw)?;
        let prepared = platform_prepare_path(cwd, &abs_target, 0)?;
        Ok(prepared.within_cwd)
    }
}

// ---------------------------------------------------------------------------
// Shared path helpers
// ---------------------------------------------------------------------------

fn verify_inside(root: &Path, path: &Path) -> Result<(), PermissionError> {
    if !is_path_within(root, path) {
        return Err(PermissionError::denied(format!(
            "anchored target moved outside working directory {}",
            root.display()
        )));
    }
    Ok(())
}

fn verify_same_path(expected: &Path, actual: &Path) -> Result<(), PermissionError> {
    if !is_path_within(expected, actual) || !is_path_within(actual, expected) {
        return Err(PermissionError::denied(
            "anchored path moved after authorization",
        ));
    }
    Ok(())
}

pub(crate) fn verify_file_scope(
    file: &File,
    boundary: Option<&Path>,
) -> Result<(), PermissionError> {
    if let Some(root) = boundary {
        verify_inside(root, &platform_file_current_path(file)?)?;
    }
    Ok(())
}

fn verify_prepared_cwd(
    target: &PreparedTarget,
    state: &PolicyState,
) -> Result<(), PermissionError> {
    if state.cwd != target.cwd_snapshot || state.cwd_generation != target.cwd_generation {
        return Err(PermissionError::denied(
            "working directory changed after prepare_path",
        ));
    }
    Ok(())
}

fn verify_file_change_scope(
    target: &PreparedTarget,
    state: &PolicyState,
) -> Result<(), PermissionError> {
    if state.workflow == Workflow::PlanAnalyze {
        return Err(PermissionError::denied(
            "plan mode: file changes are not allowed",
        ));
    }
    if !target.within_cwd && state.confine_writes {
        return Err(PermissionError::denied(
            "file changes outside the unattended worktree are not allowed",
        ));
    }
    if !target.within_cwd && state.pref != Preference::Yolo {
        return Err(PermissionError::denied(
            "file changes outside the working directory require --yolo",
        ));
    }
    Ok(())
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut i = max_bytes;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn shorten(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let cut = floor_char_boundary(trimmed, max_bytes);
    format!("{}…", &trimmed[..cut])
}

fn absolutize_cwd(cwd: &Path) -> Result<PathBuf, PermissionError> {
    if cwd.as_os_str().is_empty() {
        return Err(PermissionError::InvalidPolicy("cwd cannot be empty".into()));
    }
    let abs = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| PermissionError::InvalidPolicy(format!("resolve cwd: {e}")))?
            .join(cwd)
    };
    Ok(lexical_clean(&abs))
}

fn join_against_cwd(cwd: &Path, raw: &Path) -> Result<PathBuf, PermissionError> {
    #[cfg(windows)]
    {
        if is_windows_drive_relative(raw) {
            return Err(PermissionError::denied(format!(
                "drive-relative path is not supported: {:?}",
                raw
            )));
        }
        if is_windows_root_relative(raw) {
            // `\foo` resets against the cwd's drive/UNC prefix.
            if let Some(Component::Prefix(prefix)) = cwd.components().next() {
                let mut out = PathBuf::from(prefix.as_os_str());
                out.push(raw);
                return Ok(out);
            }
        }
    }
    if raw.is_absolute() {
        Ok(raw.to_path_buf())
    } else {
        Ok(cwd.join(raw))
    }
}

#[cfg(windows)]
fn is_windows_drive_relative(path: &Path) -> bool {
    let mut comps = path.components();
    matches!(comps.next(), Some(Component::Prefix(_)))
        && !matches!(comps.next(), Some(Component::RootDir))
}

#[cfg(windows)]
fn is_windows_root_relative(path: &Path) -> bool {
    let mut comps = path.components();
    matches!(comps.next(), Some(Component::RootDir))
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut has_root = false;
    let mut normal_depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                has_root = true;
                out.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !has_root {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Validates that every segment in `tail` is a single normal filename component
/// for the current target platform.
fn validate_tail_segments(tail: &[OsString]) -> Result<(), PermissionError> {
    for seg in tail {
        if seg.is_empty() {
            return Err(PermissionError::denied(
                "empty path segment after missing component",
            ));
        }
        if seg == "." || seg == ".." {
            return Err(PermissionError::denied(
                "unresolved parent directory segment '..' after missing component",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bytes = seg.as_bytes();
            if bytes.contains(&0) {
                return Err(PermissionError::denied("path segment contains NUL byte"));
            }
            if bytes.contains(&b'/') {
                return Err(PermissionError::denied(
                    "path segment contains path separator '/'",
                ));
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            for unit in seg.encode_wide() {
                if unit == 0 {
                    return Err(PermissionError::denied("path segment contains NUL byte"));
                }
                if unit == u16::from(b'/') || unit == u16::from(b'\\') {
                    return Err(PermissionError::denied(
                        "path segment contains path separator",
                    ));
                }
            }
            let p = Path::new(seg);
            let mut comps = p.components();
            match (comps.next(), comps.next()) {
                (Some(Component::Normal(_)), None) => {}
                _ => {
                    return Err(PermissionError::denied(
                        "invalid non-normal path segment after missing component",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Component-wise boundary check (`target` is `root` or strictly beneath `root`).
fn is_path_within(root: &Path, target: &Path) -> bool {
    #[cfg(unix)]
    {
        let mut r_iter = root.components();
        let mut t_iter = target.components();
        for r in &mut r_iter {
            match t_iter.next() {
                Some(t) if t == r => {}
                _ => return false,
            }
        }
        true
    }
    #[cfg(windows)]
    {
        let r_norm = windows_fs::normalize_for_compare(root);
        let t_norm = windows_fs::normalize_for_compare(target);
        if r_norm.is_empty() || t_norm.len() < r_norm.len() {
            return false;
        }
        r_norm
            .iter()
            .zip(t_norm.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

#[cfg(unix)]
use unix_fs as platform_fs;
#[cfg(windows)]
use windows_fs as platform_fs;

fn platform_open_read_node(anchor: &TargetAnchor) -> Result<ReadNode, PermissionError> {
    platform_fs::open_read_node(anchor)
}

fn platform_directory_entries(
    anchor: &TargetAnchor,
) -> Result<Vec<DirectoryEntry>, PermissionError> {
    platform_fs::directory_entries(anchor)
}

fn platform_file_current_path(file: &File) -> Result<PathBuf, PermissionError> {
    platform_fs::file_current_path(file)
}

fn platform_open_child(
    anchor: &TargetAnchor,
    name: &std::ffi::OsStr,
) -> Result<ReadNode, PermissionError> {
    let tail = vec![name.to_os_string()];
    validate_tail_segments(&tail)?;
    #[cfg(unix)]
    let child = TargetAnchor {
        dir_fd: anchor
            .dir_fd
            .try_clone()
            .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))?,
        tail,
    };
    #[cfg(windows)]
    let child = TargetAnchor {
        dir_handle: anchor
            .dir_handle
            .try_clone()
            .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))?,
        tail,
    };
    platform_open_read_node(&child)
}

fn legacy_entries(entries: Vec<DirectoryEntry>) -> Vec<VerifiedDirEntry> {
    let mut entries: Vec<_> = entries
        .into_iter()
        .map(|entry| VerifiedDirEntry {
            name: entry.name.to_string_lossy().into_owned(),
            is_dir: entry.is_dir,
            size: entry.size,
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
}

// ---------------------------------------------------------------------------
// Unix platform implementation
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[derive(Debug)]
struct TargetAnchor {
    dir_fd: std::os::fd::OwnedFd,
    tail: Vec<OsString>,
}

#[cfg(unix)]
fn platform_file_id(_file: &File, meta: &std::fs::Metadata) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(unix)]
fn platform_prepare_path(
    cwd: &Path,
    abs_target: &Path,
    cwd_generation: u64,
) -> Result<PreparedTarget, PermissionError> {
    unix_fs::prepare_path(cwd, abs_target, cwd_generation)
}

#[cfg(unix)]
fn platform_open_read_verified(
    anchor: &TargetAnchor,
) -> Result<(File, FileIdentity), PermissionError> {
    unix_fs::open_read_verified(anchor)
}

#[cfg(unix)]
fn platform_open_read_or_list_dir_verified(
    anchor: &TargetAnchor,
) -> Result<VerifiedRead, PermissionError> {
    unix_fs::open_read_or_list_dir_verified(anchor)
}

#[cfg(unix)]
fn platform_open_create_new_verified(anchor: &TargetAnchor) -> Result<File, PermissionError> {
    unix_fs::open_create_new_verified(anchor)
}

#[cfg(unix)]
fn platform_anchor_current_path(anchor: &TargetAnchor) -> Result<PathBuf, PermissionError> {
    unix_fs::anchor_current_path(anchor)
}

#[cfg(unix)]
mod unix_fs {
    use std::collections::VecDeque;
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::fs::File;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Path, PathBuf};

    use super::{
        CreateFileError, DirectoryEntry, FileIdentity, MAX_SYMLINK_HOPS, PermissionError,
        PreparedTarget, ReadNode, TargetAnchor, VerifiedDirectory, VerifiedRead, is_path_within,
        legacy_entries, validate_tail_segments,
    };

    fn os_to_cstring(s: &OsStr) -> Result<CString, PermissionError> {
        CString::new(s.as_bytes())
            .map_err(|_| PermissionError::denied("path contains interior NUL byte"))
    }

    fn open_root() -> Result<OwnedFd, PermissionError> {
        let fd = unsafe {
            libc::open(
                c"/".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        #[cfg(target_os = "macos")]
        {
            let fd2 = unsafe {
                libc::open(
                    c"/".as_ptr(),
                    libc::O_SEARCH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd2 >= 0 {
                return Ok(unsafe { OwnedFd::from_raw_fd(fd2) });
            }
        }
        #[cfg(target_os = "linux")]
        {
            let fd2 = unsafe {
                libc::open(
                    c"/".as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd2 >= 0 {
                return Ok(unsafe { OwnedFd::from_raw_fd(fd2) });
            }
        }
        Err(PermissionError::denied(format!(
            "open root directory: {}",
            io::Error::last_os_error()
        )))
    }

    fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        let rc = unsafe { libc::fstat(fd, st.as_mut_ptr()) };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { st.assume_init() })
    }

    fn fstatat_nofollow(dir_fd: RawFd, name: &CStr) -> io::Result<libc::stat> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        let rc = unsafe {
            libc::fstatat(
                dir_fd,
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { st.assume_init() })
    }

    fn readlinkat_os(dir_fd: RawFd, name: &CStr) -> io::Result<OsString> {
        let mut cap = 512usize;
        loop {
            let mut buf = vec![0u8; cap];
            let n = unsafe {
                libc::readlinkat(
                    dir_fd,
                    name.as_ptr(),
                    buf.as_mut_ptr().cast::<libc::c_char>(),
                    buf.len(),
                )
            };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                return Ok(OsString::from_vec(buf));
            }
            if cap >= 64 * 1024 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "symlink target exceeds 64 KiB",
                ));
            }
            cap *= 2;
        }
    }

    fn openat_dir_nofollow(dir_fd: RawFd, name: &CStr) -> io::Result<OwnedFd> {
        let fd = unsafe {
            libc::openat(
                dir_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::EPERM) || raw == Some(libc::EACCES) {
            #[cfg(target_os = "macos")]
            {
                let fd2 = unsafe {
                    libc::openat(
                        dir_fd,
                        name.as_ptr(),
                        libc::O_SEARCH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd2 >= 0 {
                    return Ok(unsafe { OwnedFd::from_raw_fd(fd2) });
                }
            }
            #[cfg(target_os = "linux")]
            {
                let fd2 = unsafe {
                    libc::openat(
                        dir_fd,
                        name.as_ptr(),
                        libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd2 >= 0 {
                    return Ok(unsafe { OwnedFd::from_raw_fd(fd2) });
                }
            }
        }
        Err(err)
    }

    fn clear_nonblock(fd: RawFd) -> Result<(), PermissionError> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 {
            return Err(PermissionError::denied(format!(
                "fcntl(F_GETFL): {}",
                io::Error::last_os_error()
            )));
        }
        if (flags & libc::O_NONBLOCK) != 0 {
            let rc = unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) };
            if rc < 0 {
                return Err(PermissionError::denied(format!(
                    "fcntl(F_SETFL): {}",
                    io::Error::last_os_error()
                )));
            }
        }
        Ok(())
    }

    fn push_path_segments(path: &Path) -> Vec<OsString> {
        let mut segs = Vec::new();
        for comp in path.components() {
            match comp {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => segs.push(OsString::from("..")),
                Component::Normal(s) => segs.push(s.to_os_string()),
                Component::Prefix(p) => segs.push(p.as_os_str().to_os_string()),
            }
        }
        segs
    }

    struct WalkResult {
        dir_fd: OwnedFd,
        dir_path: PathBuf,
        tail: Vec<OsString>,
    }

    fn walk_path_anchored(abs_path: &Path) -> Result<WalkResult, PermissionError> {
        if !abs_path.is_absolute() {
            return Err(PermissionError::denied(
                "internal error: expected absolute path for handle walk",
            ));
        }

        let mut cur_fd = open_root()?;
        let mut cur_path = PathBuf::from("/");
        let mut queue: VecDeque<OsString> = push_path_segments(abs_path).into();
        let mut symlink_target_remaining: usize = 0;
        let mut hops: usize = 0;
        let mut retry_budget: usize = 0;

        while let Some(seg) = queue.pop_front() {
            let from_symlink = symlink_target_remaining > 0;
            if from_symlink {
                symlink_target_remaining -= 1;
            }

            if seg == "." {
                continue;
            }
            if seg == ".." {
                let parent_fd = openat_dir_nofollow(cur_fd.as_raw_fd(), c"..").map_err(|e| {
                    PermissionError::denied(format!("traverse parent directory: {e}"))
                })?;
                cur_fd = parent_fd;
                cur_path.pop();
                continue;
            }

            let c_seg = os_to_cstring(&seg)?;
            match openat_dir_nofollow(cur_fd.as_raw_fd(), &c_seg) {
                Ok(next_fd) => {
                    cur_fd = next_fd;
                    cur_path.push(&seg);
                }
                Err(err) => {
                    let raw_os = err.raw_os_error();
                    if raw_os == Some(libc::ENOENT) {
                        if from_symlink {
                            return Err(PermissionError::denied(format!(
                                "dangling symlink target {:?}",
                                seg
                            )));
                        }
                        let mut tail = Vec::with_capacity(1 + queue.len());
                        tail.push(seg);
                        tail.extend(queue);
                        validate_tail_segments(&tail)?;
                        return Ok(WalkResult {
                            dir_fd: cur_fd,
                            dir_path: cur_path,
                            tail,
                        });
                    }
                    if raw_os == Some(libc::ELOOP) || raw_os == Some(libc::ENOTDIR) {
                        let st = fstatat_nofollow(cur_fd.as_raw_fd(), &c_seg).map_err(|e| {
                            PermissionError::denied(format!("fstatat {:?}: {e}", seg))
                        })?;
                        let file_type = st.st_mode & libc::S_IFMT;
                        if file_type == libc::S_IFLNK {
                            hops += 1;
                            if hops > MAX_SYMLINK_HOPS {
                                return Err(PermissionError::denied("too many symbolic link hops"));
                            }
                            let target_os =
                                readlinkat_os(cur_fd.as_raw_fd(), &c_seg).map_err(|e| {
                                    PermissionError::denied(format!("readlinkat {:?}: {e}", seg))
                                })?;
                            let target_path = Path::new(&target_os);
                            if target_path.is_absolute() {
                                cur_fd = open_root()?;
                                cur_path = PathBuf::from("/");
                            }
                            let target_segs = push_path_segments(target_path);
                            symlink_target_remaining += target_segs.len();
                            for ts in target_segs.into_iter().rev() {
                                queue.push_front(ts);
                            }
                            continue;
                        }
                        if file_type == libc::S_IFDIR {
                            retry_budget += 1;
                            if retry_budget > 8 {
                                return Err(PermissionError::denied(
                                    "directory changed concurrently during resolution",
                                ));
                            }
                            if from_symlink {
                                symlink_target_remaining += 1;
                            }
                            queue.push_front(seg);
                            continue;
                        }
                        // Existing non-directory (regular file, FIFO, socket, device).
                        if queue.is_empty() {
                            let tail = vec![seg];
                            validate_tail_segments(&tail)?;
                            return Ok(WalkResult {
                                dir_fd: cur_fd,
                                dir_path: cur_path,
                                tail,
                            });
                        }
                        return Err(PermissionError::denied(format!(
                            "not a directory: {:?}",
                            cur_path.join(&seg)
                        )));
                    }
                    return Err(PermissionError::denied(format!(
                        "resolve path {:?}: {err}",
                        cur_path.join(&seg)
                    )));
                }
            }
        }

        Ok(WalkResult {
            dir_fd: cur_fd,
            dir_path: cur_path,
            tail: Vec::new(),
        })
    }

    pub(super) fn prepare_path(
        cwd: &Path,
        abs_target: &Path,
        generation: u64,
    ) -> Result<PreparedTarget, PermissionError> {
        let cwd_walk = walk_path_anchored(cwd)?;
        if !cwd_walk.tail.is_empty() {
            return Err(PermissionError::denied(format!(
                "working directory does not exist: {}",
                cwd.display()
            )));
        }
        let phys_root = cwd_walk.dir_path;

        let target_walk = walk_path_anchored(abs_target)?;
        let mut physical = target_walk.dir_path.clone();
        for seg in &target_walk.tail {
            physical.push(seg);
        }
        let within_cwd = is_path_within(&phys_root, &physical);

        Ok(PreparedTarget {
            physical,
            phys_root: Some(phys_root),
            within_cwd,
            cwd_snapshot: cwd.to_path_buf(),
            cwd_generation: generation,
            anchor: TargetAnchor {
                dir_fd: target_walk.dir_fd,
                tail: target_walk.tail,
            },
        })
    }

    pub(super) fn anchor_current_path(anchor: &TargetAnchor) -> Result<PathBuf, PermissionError> {
        current_path(anchor.dir_fd.as_raw_fd())
    }

    pub(super) fn file_current_path(file: &File) -> Result<PathBuf, PermissionError> {
        current_path(file.as_raw_fd())
    }

    fn current_path(fd: RawFd) -> Result<PathBuf, PermissionError> {
        let st = fstat_fd(fd)
            .map_err(|e| PermissionError::denied(format!("fstat anchor directory: {e}")))?;
        if st.st_nlink == 0 {
            return Err(PermissionError::denied(
                "anchored directory has been unlinked",
            ));
        }

        #[cfg(target_os = "macos")]
        {
            let mut buf = vec![0u8; libc::PATH_MAX as usize];
            let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
            if rc < 0 {
                return Err(PermissionError::denied(format!(
                    "fcntl(F_GETPATH) failed: {}",
                    io::Error::last_os_error()
                )));
            }
            let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            buf.truncate(nul);
            Ok(PathBuf::from(OsString::from_vec(buf)))
        }

        #[cfg(target_os = "linux")]
        {
            let link = std::fs::read_link(format!("/proc/self/fd/{fd}"))
                .map_err(|e| PermissionError::denied(format!("readlink /proc/self/fd: {e}")))?;
            if link.as_os_str().as_bytes().ends_with(b" (deleted)") {
                return Err(PermissionError::denied(
                    "anchored directory has been deleted",
                ));
            }
            Ok(link)
        }

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err(PermissionError::denied(
                "anchor path re-verification unsupported on this Unix target",
            ))
        }
    }

    fn walk_tail_parents(
        anchor: &TargetAnchor,
    ) -> Result<(RawFd, Option<OwnedFd>), PermissionError> {
        let parent_count = anchor.tail.len().saturating_sub(1);
        if parent_count == 0 {
            return Ok((anchor.dir_fd.as_raw_fd(), None));
        }
        let mut owned: Option<OwnedFd> = None;
        for seg in &anchor.tail[..parent_count] {
            let cur = owned
                .as_ref()
                .map_or_else(|| anchor.dir_fd.as_raw_fd(), AsRawFd::as_raw_fd);
            let c_seg = os_to_cstring(seg)?;
            let next = openat_dir_nofollow(cur, &c_seg).map_err(|e| {
                PermissionError::denied(format!("open parent segment {:?}: {e}", seg))
            })?;
            owned = Some(next);
        }
        let fd = owned.as_ref().expect("parent_count > 0").as_raw_fd();
        Ok((fd, owned))
    }

    pub(super) fn open_read_verified(
        anchor: &TargetAnchor,
    ) -> Result<(File, FileIdentity), PermissionError> {
        let (parent_fd, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail checked");
        let c_leaf = os_to_cstring(leaf)?;
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(PermissionError::denied(format!(
                "open {:?} for read: {}",
                leaf,
                io::Error::last_os_error()
            )));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let st = fstat_fd(owned.as_raw_fd())
            .map_err(|e| PermissionError::denied(format!("fstat {:?}: {e}", leaf)))?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(PermissionError::denied(format!(
                "refusing to open non-regular file {:?}",
                leaf
            )));
        }
        clear_nonblock(owned.as_raw_fd())?;
        let file = File::from(owned);
        let identity = FileIdentity::from_file(&file)
            .map_err(|e| PermissionError::denied(format!("stat file {:?}: {e}", leaf)))?;
        Ok((file, identity))
    }

    pub(super) fn directory_entries(
        anchor: &TargetAnchor,
    ) -> Result<Vec<DirectoryEntry>, PermissionError> {
        let fd = unsafe {
            libc::openat(
                anchor.dir_fd.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(PermissionError::denied(format!(
                "reopen anchor directory for listing: {}",
                io::Error::last_os_error()
            )));
        }
        list_dir_from_fd(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn list_dir_from_fd(dir_fd: OwnedFd) -> Result<Vec<DirectoryEntry>, PermissionError> {
        let raw = dir_fd.into_raw_fd();
        let dir = unsafe { libc::fdopendir(raw) };
        if dir.is_null() {
            let err = io::Error::last_os_error();
            unsafe { libc::close(raw) };
            return Err(PermissionError::denied(format!("fdopendir failed: {err}")));
        }

        struct DirGuard(*mut libc::DIR);
        impl Drop for DirGuard {
            fn drop(&mut self) {
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let guard = DirGuard(dir);
        let dir_raw_fd = unsafe { libc::dirfd(guard.0) };

        let mut entries = Vec::new();
        loop {
            clear_errno();
            let ent = unsafe { libc::readdir(guard.0) };
            if ent.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error().unwrap_or(0) != 0 {
                    return Err(PermissionError::denied(format!("readdir failed: {err}")));
                }
                break;
            }
            let c_name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let bytes = c_name.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let st = match fstatat_nofollow(dir_raw_fd, c_name) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let kind = st.st_mode & libc::S_IFMT;
            let is_dir = kind == libc::S_IFDIR;
            let size = u64::try_from(st.st_size).unwrap_or(0);
            let name = OsString::from_vec(bytes.to_vec());
            entries.push(DirectoryEntry {
                name,
                is_dir,
                size,
                is_regular: is_dir || kind == libc::S_IFREG,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn clear_errno() {
        #[cfg(target_os = "macos")]
        unsafe {
            *libc::__error() = 0;
        }
        #[cfg(target_os = "linux")]
        unsafe {
            *libc::__errno_location() = 0;
        }
    }

    pub(super) fn open_read_or_list_dir_verified(
        anchor: &TargetAnchor,
    ) -> Result<VerifiedRead, PermissionError> {
        match open_read_node(anchor)? {
            ReadNode::File { file, identity } => Ok(VerifiedRead::File { file, identity }),
            ReadNode::Directory(dir) => Ok(VerifiedRead::Dir {
                entries: legacy_entries(directory_entries(&dir.anchor)?),
            }),
        }
    }

    pub(super) fn open_read_node(anchor: &TargetAnchor) -> Result<ReadNode, PermissionError> {
        if anchor.tail.is_empty() {
            let fd = unsafe {
                libc::openat(
                    anchor.dir_fd.as_raw_fd(),
                    c".".as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                return Err(PermissionError::denied(format!(
                    "reopen anchor dir fd for listing: {}",
                    io::Error::last_os_error()
                )));
            }
            let owned = unsafe { OwnedFd::from_raw_fd(fd) };
            return Ok(ReadNode::Directory(VerifiedDirectory {
                anchor: TargetAnchor {
                    dir_fd: owned,
                    tail: Vec::new(),
                },
            }));
        }

        let (parent_fd, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail");
        let c_leaf = os_to_cstring(leaf)?;
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_leaf.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(PermissionError::denied(format!(
                "open {:?}: {}",
                leaf,
                io::Error::last_os_error()
            )));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let st = fstat_fd(owned.as_raw_fd())
            .map_err(|e| PermissionError::denied(format!("fstat {:?}: {e}", leaf)))?;
        match st.st_mode & libc::S_IFMT {
            libc::S_IFREG => {
                clear_nonblock(owned.as_raw_fd())?;
                let file = File::from(owned);
                let identity = FileIdentity::from_file(&file)
                    .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
                Ok(ReadNode::File { file, identity })
            }
            libc::S_IFDIR => Ok(ReadNode::Directory(VerifiedDirectory {
                anchor: TargetAnchor {
                    dir_fd: owned,
                    tail: Vec::new(),
                },
            })),
            _ => Err(PermissionError::denied(format!(
                "refusing to read special file {:?}",
                leaf
            ))),
        }
    }

    pub(super) fn duplicate_dir(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        anchor
            .dir_fd
            .try_clone()
            .map(File::from)
            .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))
    }

    pub(super) fn open_parent(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        let (_, owned) = walk_tail_parents(anchor)?;
        match owned {
            Some(parent) => Ok(File::from(parent)),
            None => duplicate_dir(anchor),
        }
    }

    pub(super) fn open_create_new_verified(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        let parent = prepare_create_parent(anchor, |_, _| Ok(()))?;
        create_leaf(&parent).map_err(|error| match error {
            CreateFileError::AlreadyExists(error)
            | CreateFileError::NotCreated(error)
            | CreateFileError::Other(error) => error,
        })
    }

    pub(super) fn prepare_create_parent(
        anchor: &TargetAnchor,
        mut verify: impl FnMut(&Path, usize) -> Result<(), PermissionError>,
    ) -> Result<TargetAnchor, PermissionError> {
        let mut current = TargetAnchor {
            dir_fd: anchor
                .dir_fd
                .try_clone()
                .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))?,
            tail: vec![anchor.tail.last().expect("non-empty tail").clone()],
        };
        let parent_count = anchor.tail.len().saturating_sub(1);
        for (i, seg) in anchor.tail[..parent_count].iter().enumerate() {
            verify(&anchor_current_path(&current)?, parent_count - i)?;
            let cur = current.dir_fd.as_raw_fd();
            let c_seg = os_to_cstring(seg)?;
            let rc = unsafe { libc::mkdirat(cur, c_seg.as_ptr(), 0o755) };
            if rc != 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EEXIST) {
                    return Err(PermissionError::denied(format!("mkdirat {:?}: {err}", seg)));
                }
            }
            let next = openat_dir_nofollow(cur, &c_seg).map_err(|e| {
                PermissionError::denied(format!("open created parent {:?}: {e}", seg))
            })?;
            current.dir_fd = next;
        }
        Ok(current)
    }

    pub(super) fn create_leaf(anchor: &TargetAnchor) -> Result<File, CreateFileError> {
        let parent_fd = anchor.dir_fd.as_raw_fd();
        let leaf = anchor.tail.last().expect("non-empty tail");
        let c_leaf = os_to_cstring(leaf)?;
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_leaf.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o644 as libc::c_uint,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            let denied = PermissionError::denied(format!("create {:?}: {error}", leaf));
            return Err(match error.kind() {
                io::ErrorKind::AlreadyExists => CreateFileError::AlreadyExists(denied),
                io::ErrorKind::PermissionDenied => CreateFileError::NotCreated(denied),
                _ if error.raw_os_error() == Some(libc::EROFS) => {
                    CreateFileError::NotCreated(denied)
                }
                _ => denied.into(),
            });
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(File::from(owned))
    }

    pub(super) fn open_write_existing_verified(
        anchor: &TargetAnchor,
        read: bool,
    ) -> Result<File, PermissionError> {
        let (parent_fd, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail");
        let c_leaf = os_to_cstring(leaf)?;
        let fd = unsafe {
            libc::openat(
                parent_fd,
                c_leaf.as_ptr(),
                (if read { libc::O_RDWR } else { libc::O_WRONLY })
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK,
            )
        };
        if fd < 0 {
            return Err(PermissionError::denied(format!(
                "open {:?} for write: {}",
                leaf,
                io::Error::last_os_error()
            )));
        }
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        let st = fstat_fd(owned.as_raw_fd())
            .map_err(|e| PermissionError::denied(format!("fstat {:?}: {e}", leaf)))?;
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Err(PermissionError::denied(format!(
                "refusing to write non-regular file {:?}",
                leaf
            )));
        }
        clear_nonblock(owned.as_raw_fd())?;
        Ok(File::from(owned))
    }
}

// ---------------------------------------------------------------------------
// Windows platform implementation (native ntdll + kernel32 FFI, zero new crates)
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[derive(Debug)]
struct TargetAnchor {
    dir_handle: std::os::windows::io::OwnedHandle,
    tail: Vec<OsString>,
}

#[cfg(windows)]
fn platform_file_id(file: &File, _meta: &std::fs::Metadata) -> io::Result<(u64, u64)> {
    windows_fs::file_id_from_file(file)
}

#[cfg(windows)]
fn platform_prepare_path(
    cwd: &Path,
    abs_target: &Path,
    cwd_generation: u64,
) -> Result<PreparedTarget, PermissionError> {
    windows_fs::prepare_path(cwd, abs_target, cwd_generation)
}

#[cfg(windows)]
fn platform_open_read_verified(
    anchor: &TargetAnchor,
) -> Result<(File, FileIdentity), PermissionError> {
    windows_fs::open_read_verified(anchor)
}

#[cfg(windows)]
fn platform_open_read_or_list_dir_verified(
    anchor: &TargetAnchor,
) -> Result<VerifiedRead, PermissionError> {
    windows_fs::open_read_or_list_dir_verified(anchor)
}

#[cfg(windows)]
fn platform_open_create_new_verified(anchor: &TargetAnchor) -> Result<File, PermissionError> {
    windows_fs::open_create_new_verified(anchor)
}

#[cfg(windows)]
fn platform_anchor_current_path(anchor: &TargetAnchor) -> Result<PathBuf, PermissionError> {
    windows_fs::anchor_current_path(anchor)
}

#[cfg(windows)]
mod windows_fs {
    use std::collections::VecDeque;
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::ptr;

    use super::{
        CreateFileError, DirectoryEntry, FileIdentity, MAX_SYMLINK_HOPS, PermissionError,
        PreparedTarget, ReadNode, TargetAnchor, VerifiedDirectory, VerifiedRead, is_path_within,
        legacy_entries, validate_tail_segments,
    };

    type Handle = *mut c_void;
    type NtStatus = i32;

    const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
    const FILE_OPEN: u32 = 0x0000_0001;
    const FILE_CREATE: u32 = 0x0000_0002;
    const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
    const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
    const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
    const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x0000_4000;
    const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

    const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
    const FILE_GENERIC_READ: u32 = 0x0012_0089;
    const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
    const SYNCHRONIZE: u32 = 0x0010_0000;

    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    const STATUS_ACCESS_DENIED: NtStatus = 0xC000_0022_u32 as i32;
    const STATUS_OBJECT_NAME_NOT_FOUND: NtStatus = 0xC000_0034_u32 as i32;
    const STATUS_MEDIA_WRITE_PROTECTED: NtStatus = 0xC000_00A2_u32 as i32;
    const STATUS_OBJECT_PATH_NOT_FOUND: NtStatus = 0xC000_003A_u32 as i32;
    const STATUS_OBJECT_NAME_COLLISION: NtStatus = 0xC000_0035_u32 as i32;
    const STATUS_NOT_A_DIRECTORY: NtStatus = 0xC000_0103_u32 as i32;

    const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const SYMLINK_FLAG_RELATIVE: u32 = 0x0000_0001;

    const FILE_ID_BOTH_DIRECTORY_INFO: u32 = 10;
    const FILE_ID_BOTH_DIRECTORY_RESTART_INFO: u32 = 11;
    const ERROR_NO_MORE_FILES: u32 = 18;
    const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;

    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    #[repr(C)]
    struct ObjectAttributes {
        length: u32,
        root_directory: Handle,
        object_name: *const UnicodeString,
        attributes: u32,
        security_descriptor: *mut c_void,
        security_quality_of_service: *mut c_void,
    }

    #[repr(C)]
    struct IoStatusBlock {
        status_or_ptr: usize,
        information: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[repr(C)]
    struct FileIdBothDirInfo {
        next_entry_offset: u32,
        file_index: u32,
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        end_of_file: i64,
        allocation_size: i64,
        file_attributes: u32,
        file_name_length: u32,
        ea_size: u32,
        short_name_length: i8,
        short_name: [u16; 12],
        file_id: i64,
        file_name: [u16; 1],
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtCreateFile(
            file_handle: *mut Handle,
            desired_access: u32,
            object_attributes: *const ObjectAttributes,
            io_status_block: *mut IoStatusBlock,
            allocation_size: *const i64,
            file_attributes: u32,
            share_access: u32,
            create_disposition: u32,
            create_options: u32,
            ea_buffer: *mut c_void,
            ea_length: u32,
        ) -> NtStatus;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: Handle, info: *mut ByHandleFileInformation) -> i32;
        fn GetFileInformationByHandleEx(
            file: Handle,
            info_class: u32,
            buf: *mut c_void,
            buf_size: u32,
        ) -> i32;
        fn GetFinalPathNameByHandleW(
            file: Handle,
            path: *mut u16,
            path_len: u32,
            flags: u32,
        ) -> u32;
        fn DeviceIoControl(
            device: Handle,
            io_control_code: u32,
            in_buf: *mut c_void,
            in_buf_size: u32,
            out_buf: *mut c_void,
            out_buf_size: u32,
            bytes_returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn DuplicateHandle(
            src_proc: Handle,
            src_handle: Handle,
            dst_proc: Handle,
            dst_handle: *mut Handle,
            desired_access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn GetLastError() -> u32;
    }

    fn nt_create_file(
        root: Handle,
        name: &OsStr,
        desired_access: u32,
        file_attributes: u32,
        create_disposition: u32,
        create_options: u32,
    ) -> Result<OwnedHandle, NtStatus> {
        let mut wide: Vec<u16> = name.encode_wide().collect();
        let byte_len = u16::try_from(wide.len().saturating_mul(2)).map_err(|_| -1)?;
        let unicode = UnicodeString {
            length: byte_len,
            maximum_length: byte_len,
            buffer: wide.as_mut_ptr(),
        };
        let attrs = ObjectAttributes {
            length: std::mem::size_of::<ObjectAttributes>() as u32,
            root_directory: root,
            object_name: &unicode,
            attributes: OBJ_CASE_INSENSITIVE,
            security_descriptor: ptr::null_mut(),
            security_quality_of_service: ptr::null_mut(),
        };
        let mut iosb = IoStatusBlock {
            status_or_ptr: 0,
            information: 0,
        };
        let mut out: Handle = ptr::null_mut();
        let status = unsafe {
            NtCreateFile(
                &mut out,
                desired_access,
                &attrs,
                &mut iosb,
                ptr::null(),
                file_attributes,
                FILE_SHARE_ALL,
                create_disposition,
                create_options,
                ptr::null_mut(),
                0,
            )
        };
        if status < 0 {
            Err(status)
        } else {
            Ok(unsafe { OwnedHandle::from_raw_handle(out as RawHandle) })
        }
    }

    fn get_file_info(handle: RawHandle) -> io::Result<ByHandleFileInformation> {
        let mut info = ByHandleFileInformation::default();
        let ok = unsafe { GetFileInformationByHandle(handle as Handle, &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    pub(super) fn file_id_from_file(file: &File) -> io::Result<(u64, u64)> {
        let info = get_file_info(file.as_raw_handle())?;
        let dev = u64::from(info.volume_serial_number);
        let ino = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
        Ok((dev, ino))
    }

    fn final_path_from_handle(handle: RawHandle) -> Result<PathBuf, PermissionError> {
        let mut buf = vec![0u16; 512];
        loop {
            let n = unsafe {
                GetFinalPathNameByHandleW(handle as Handle, buf.as_mut_ptr(), buf.len() as u32, 0)
            };
            if n == 0 {
                return Err(PermissionError::denied(format!(
                    "GetFinalPathNameByHandleW failed: {}",
                    io::Error::last_os_error()
                )));
            }
            let n = n as usize;
            if n < buf.len() {
                buf.truncate(n);
                let os = OsString::from_wide(&buf);
                return Ok(strip_dos_verbatim(&PathBuf::from(os)));
            }
            buf.resize(n + 1, 0);
        }
    }

    fn strip_dos_verbatim(path: &Path) -> PathBuf {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\??\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
        if let Some(rest) = s.strip_prefix(r"\??\") {
            return PathBuf::from(rest);
        }
        path.to_path_buf()
    }

    pub(super) fn normalize_for_compare(path: &Path) -> Vec<String> {
        let cleaned = strip_dos_verbatim(path);
        let mut out = Vec::new();
        for comp in cleaned.components() {
            match comp {
                Component::Prefix(p) => match p.kind() {
                    Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                        out.push(format!("{}:", (d as char).to_ascii_uppercase()));
                    }
                    Prefix::UNC(srv, share) | Prefix::VerbatimUNC(srv, share) => {
                        out.push(format!(
                            "\\\\{}\\{}",
                            srv.to_string_lossy().to_ascii_lowercase(),
                            share.to_string_lossy().to_ascii_lowercase()
                        ));
                    }
                    _ => out.push(p.as_os_str().to_string_lossy().into_owned()),
                },
                Component::RootDir => {}
                Component::CurDir => {}
                Component::ParentDir => {
                    out.push("..".to_string());
                }
                Component::Normal(seg) => out.push(seg.to_string_lossy().into_owned()),
            }
        }
        out
    }

    fn nt_root_and_segments(path: &Path) -> Result<(OsString, Vec<OsString>), PermissionError> {
        let stripped = strip_dos_verbatim(path);
        let mut comps = stripped.components();
        let nt_root = match comps.next() {
            Some(Component::Prefix(p)) => match p.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => {
                    OsString::from(format!(r"\??\{}:\", d as char))
                }
                Prefix::UNC(srv, share) | Prefix::VerbatimUNC(srv, share) => {
                    OsString::from(format!(
                        r"\??\UNC\{}\{}\",
                        srv.to_string_lossy(),
                        share.to_string_lossy()
                    ))
                }
                _ => {
                    return Err(PermissionError::denied(format!(
                        "unsupported Windows path prefix: {:?}",
                        stripped
                    )));
                }
            },
            _ => {
                return Err(PermissionError::denied(format!(
                    "expected absolute Windows path: {:?}",
                    stripped
                )));
            }
        };
        let mut segs = Vec::new();
        for c in comps {
            match c {
                Component::RootDir | Component::CurDir => {}
                Component::ParentDir => segs.push(OsString::from("..")),
                Component::Normal(s) => segs.push(s.to_os_string()),
                Component::Prefix(_) => {
                    return Err(PermissionError::denied("unexpected interior path prefix"));
                }
            }
        }
        Ok((nt_root, segs))
    }

    fn read_reparse_target(handle: RawHandle) -> Result<(PathBuf, bool), PermissionError> {
        let mut buf = vec![0u8; 16 * 1024];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle as Handle,
                FSCTL_GET_REPARSE_POINT,
                ptr::null_mut(),
                0,
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len() as u32,
                &mut returned,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(PermissionError::denied(format!(
                "FSCTL_GET_REPARSE_POINT failed: {}",
                io::Error::last_os_error()
            )));
        }
        let len = returned as usize;
        if len < 16 {
            return Err(PermissionError::denied("truncated reparse buffer"));
        }
        let tag = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let sub_offset = u16::from_le_bytes([buf[8], buf[9]]) as usize;
        let sub_len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
        let (path_base, relative) = match tag {
            IO_REPARSE_TAG_SYMLINK => {
                if len < 20 {
                    return Err(PermissionError::denied("truncated symlink reparse buffer"));
                }
                let flags = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
                (20usize, (flags & SYMLINK_FLAG_RELATIVE) != 0)
            }
            IO_REPARSE_TAG_MOUNT_POINT => (16usize, false),
            _ => {
                return Err(PermissionError::denied(format!(
                    "unsupported reparse tag 0x{tag:08x}"
                )));
            }
        };
        let start = path_base.saturating_add(sub_offset);
        let end = start.saturating_add(sub_len);
        if end > len || !sub_len.is_multiple_of(2) {
            return Err(PermissionError::denied("invalid reparse target bounds"));
        }
        let wide: Vec<u16> = buf[start..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let target = strip_dos_verbatim(&PathBuf::from(OsString::from_wide(&wide)));
        Ok((target, relative))
    }

    struct WalkResult {
        dir_handle: OwnedHandle,
        dir_path: PathBuf,
        tail: Vec<OsString>,
    }

    fn open_nt_root(nt_root: &OsStr) -> Result<OwnedHandle, PermissionError> {
        nt_create_file(
            ptr::null_mut(),
            nt_root,
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            0,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_OPEN_REPARSE_POINT
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(|st| {
            PermissionError::denied(format!(
                "open volume root {:?}: NTSTATUS 0x{:08x}",
                nt_root, st as u32
            ))
        })
    }

    fn walk_path_anchored(abs_path: &Path) -> Result<WalkResult, PermissionError> {
        let (nt_root, initial_segs) = nt_root_and_segments(abs_path)?;
        let mut stack: Vec<OwnedHandle> = vec![open_nt_root(&nt_root)?];
        let mut queue: VecDeque<OsString> = initial_segs.into();
        let mut symlink_target_remaining: usize = 0;
        let mut hops: usize = 0;

        while let Some(seg) = queue.pop_front() {
            let from_symlink = symlink_target_remaining > 0;
            if from_symlink {
                symlink_target_remaining -= 1;
            }
            if seg == "." {
                continue;
            }
            if seg == ".." {
                if stack.len() > 1 {
                    stack.pop();
                }
                continue;
            }

            let cur_handle = stack.last().expect("non-empty stack").as_raw_handle() as Handle;
            let open_res = nt_create_file(
                cur_handle,
                &seg,
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                FILE_OPEN,
                FILE_OPEN_REPARSE_POINT
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_SYNCHRONOUS_IO_NONALERT,
            );
            match open_res {
                Ok(child) => {
                    let info = get_file_info(child.as_raw_handle())
                        .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", seg)))?;
                    if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(PermissionError::denied("too many reparse point hops"));
                        }
                        let (target_path, relative) = read_reparse_target(child.as_raw_handle())?;
                        if !relative && target_path.is_absolute() {
                            let (new_root, new_segs) = nt_root_and_segments(&target_path)?;
                            stack.clear();
                            stack.push(open_nt_root(&new_root)?);
                            symlink_target_remaining += new_segs.len();
                            for ts in new_segs.into_iter().rev() {
                                queue.push_front(ts);
                            }
                        } else {
                            let mut rel_segs = Vec::new();
                            for c in target_path.components() {
                                match c {
                                    Component::CurDir => {}
                                    Component::ParentDir => rel_segs.push(OsString::from("..")),
                                    Component::Normal(s) => rel_segs.push(s.to_os_string()),
                                    _ => {
                                        return Err(PermissionError::denied(
                                            "invalid relative reparse target",
                                        ));
                                    }
                                }
                            }
                            symlink_target_remaining += rel_segs.len();
                            for ts in rel_segs.into_iter().rev() {
                                queue.push_front(ts);
                            }
                        }
                        continue;
                    }
                    if (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                        stack.push(child);
                    } else if queue.is_empty() {
                        let dir_handle = stack.pop().expect("non-empty stack");
                        let dir_path = final_path_from_handle(dir_handle.as_raw_handle())?;
                        let tail = vec![seg];
                        validate_tail_segments(&tail)?;
                        return Ok(WalkResult {
                            dir_handle,
                            dir_path,
                            tail,
                        });
                    } else {
                        return Err(PermissionError::denied(format!(
                            "not a directory: {:?}",
                            seg
                        )));
                    }
                }
                Err(status)
                    if status == STATUS_OBJECT_NAME_NOT_FOUND
                        || status == STATUS_OBJECT_PATH_NOT_FOUND =>
                {
                    if from_symlink {
                        return Err(PermissionError::denied(format!(
                            "dangling reparse target {:?}",
                            seg
                        )));
                    }
                    let dir_handle = stack.pop().expect("non-empty stack");
                    let dir_path = final_path_from_handle(dir_handle.as_raw_handle())?;
                    let mut tail = Vec::with_capacity(1 + queue.len());
                    tail.push(seg);
                    tail.extend(queue);
                    validate_tail_segments(&tail)?;
                    return Ok(WalkResult {
                        dir_handle,
                        dir_path,
                        tail,
                    });
                }
                Err(status) => {
                    return Err(PermissionError::denied(format!(
                        "NtCreateFile {:?} failed: NTSTATUS 0x{:08x}",
                        seg, status as u32
                    )));
                }
            }
        }

        let dir_handle = stack.pop().expect("non-empty stack");
        let dir_path = final_path_from_handle(dir_handle.as_raw_handle())?;
        Ok(WalkResult {
            dir_handle,
            dir_path,
            tail: Vec::new(),
        })
    }

    pub(super) fn prepare_path(
        cwd: &Path,
        abs_target: &Path,
        generation: u64,
    ) -> Result<PreparedTarget, PermissionError> {
        let cwd_walk = walk_path_anchored(cwd)?;
        if !cwd_walk.tail.is_empty() {
            return Err(PermissionError::denied(format!(
                "working directory does not exist: {}",
                cwd.display()
            )));
        }
        let phys_root = cwd_walk.dir_path;

        let target_walk = walk_path_anchored(abs_target)?;
        let mut physical = target_walk.dir_path.clone();
        for seg in &target_walk.tail {
            physical.push(seg);
        }
        let within_cwd = is_path_within(&phys_root, &physical);

        Ok(PreparedTarget {
            physical,
            phys_root: Some(phys_root),
            within_cwd,
            cwd_snapshot: cwd.to_path_buf(),
            cwd_generation: generation,
            anchor: TargetAnchor {
                dir_handle: target_walk.dir_handle,
                tail: target_walk.tail,
            },
        })
    }

    pub(super) fn anchor_current_path(anchor: &TargetAnchor) -> Result<PathBuf, PermissionError> {
        final_path_from_handle(anchor.dir_handle.as_raw_handle())
    }

    fn walk_tail_parents(
        anchor: &TargetAnchor,
    ) -> Result<(RawHandle, Option<OwnedHandle>), PermissionError> {
        let parent_count = anchor.tail.len().saturating_sub(1);
        if parent_count == 0 {
            return Ok((anchor.dir_handle.as_raw_handle(), None));
        }
        let mut owned: Option<OwnedHandle> = None;
        for seg in &anchor.tail[..parent_count] {
            let cur = owned.as_ref().map_or_else(
                || anchor.dir_handle.as_raw_handle(),
                AsRawHandle::as_raw_handle,
            );
            let next = nt_create_file(
                cur as Handle,
                seg,
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                0,
                FILE_OPEN,
                FILE_DIRECTORY_FILE
                    | FILE_OPEN_REPARSE_POINT
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_SYNCHRONOUS_IO_NONALERT,
            )
            .map_err(|st| {
                PermissionError::denied(format!(
                    "open parent {:?}: NTSTATUS 0x{:08x}",
                    seg, st as u32
                ))
            })?;
            let info = get_file_info(next.as_raw_handle())
                .map_err(|e| PermissionError::denied(format!("stat parent {:?}: {e}", seg)))?;
            if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(PermissionError::denied(format!(
                    "refusing to traverse reparse point {:?}",
                    seg
                )));
            }
            owned = Some(next);
        }
        let handle = owned.as_ref().expect("parent_count > 0").as_raw_handle();
        Ok((handle, owned))
    }

    pub(super) fn open_read_verified(
        anchor: &TargetAnchor,
    ) -> Result<(File, FileIdentity), PermissionError> {
        let (parent_handle, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail");
        let handle = nt_create_file(
            parent_handle as Handle,
            leaf,
            FILE_GENERIC_READ | SYNCHRONIZE,
            0,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(|st| {
            PermissionError::denied(format!(
                "open {:?} for read: NTSTATUS 0x{:08x}",
                leaf, st as u32
            ))
        })?;
        let info = get_file_info(handle.as_raw_handle())
            .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(PermissionError::denied(format!(
                "refusing to read reparse point {:?}",
                leaf
            )));
        }
        let file = File::from(handle);
        let identity = FileIdentity::from_file(&file)
            .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
        Ok((file, identity))
    }

    pub(super) fn file_current_path(file: &File) -> Result<PathBuf, PermissionError> {
        final_path_from_handle(file.as_raw_handle())
    }

    pub(super) fn directory_entries(
        anchor: &TargetAnchor,
    ) -> Result<Vec<DirectoryEntry>, PermissionError> {
        let handle = anchor.dir_handle.as_raw_handle();
        let mut buf = vec![0u8; 64 * 1024];
        let mut entries = Vec::new();
        let mut first = true;
        loop {
            let class = if first {
                FILE_ID_BOTH_DIRECTORY_RESTART_INFO
            } else {
                FILE_ID_BOTH_DIRECTORY_INFO
            };
            first = false;
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle as Handle,
                    class,
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf.len() as u32,
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_MORE_FILES {
                    break;
                }
                return Err(PermissionError::denied(format!(
                    "GetFileInformationByHandleEx failed: win32 error {err}"
                )));
            }

            let mut offset = 0usize;
            loop {
                if offset + std::mem::size_of::<FileIdBothDirInfo>() > buf.len() {
                    break;
                }
                let entry_ptr = unsafe { buf.as_ptr().add(offset).cast::<FileIdBothDirInfo>() };
                // The system fills a byte buffer, with per-entry offsets and a variable name.
                let entry = unsafe { entry_ptr.read_unaligned() };
                let name_start = offset + std::mem::offset_of!(FileIdBothDirInfo, file_name);
                let name_len = entry.file_name_length as usize;
                let name_end = name_start
                    .checked_add(name_len)
                    .filter(|&end| end <= buf.len());
                let Some(name_end) = name_end.filter(|_| name_len.is_multiple_of(2)) else {
                    return Err(PermissionError::denied(
                        "invalid directory entry name length",
                    ));
                };
                let name_units: Vec<_> = buf[name_start..name_end]
                    .chunks_exact(2)
                    .map(|bytes| u16::from_ne_bytes([bytes[0], bytes[1]]))
                    .collect();
                let name = OsString::from_wide(&name_units);
                if name != "." && name != ".." {
                    let is_dir = (entry.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                    let is_regular = (entry.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) == 0;
                    let size = u64::try_from(entry.end_of_file).unwrap_or(0);
                    entries.push(DirectoryEntry {
                        name,
                        is_dir,
                        size,
                        is_regular,
                    });
                }
                if entry.next_entry_offset == 0 {
                    break;
                }
                let next = entry.next_entry_offset as usize;
                if next < name_end - offset || next > buf.len() - offset {
                    return Err(PermissionError::denied("invalid directory entry offset"));
                }
                offset += next;
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub(super) fn open_read_or_list_dir_verified(
        anchor: &TargetAnchor,
    ) -> Result<VerifiedRead, PermissionError> {
        match open_read_node(anchor)? {
            ReadNode::File { file, identity } => Ok(VerifiedRead::File { file, identity }),
            ReadNode::Directory(dir) => Ok(VerifiedRead::Dir {
                entries: legacy_entries(directory_entries(&dir.anchor)?),
            }),
        }
    }

    pub(super) fn open_read_node(anchor: &TargetAnchor) -> Result<ReadNode, PermissionError> {
        if anchor.tail.is_empty() {
            let mut dup: Handle = ptr::null_mut();
            let ok = unsafe {
                let proc_h = GetCurrentProcess();
                DuplicateHandle(
                    proc_h,
                    anchor.dir_handle.as_raw_handle() as Handle,
                    proc_h,
                    &mut dup,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if ok == 0 {
                return Err(PermissionError::denied(format!(
                    "DuplicateHandle failed: {}",
                    io::Error::last_os_error()
                )));
            }
            let owned = unsafe { OwnedHandle::from_raw_handle(dup as RawHandle) };
            return Ok(ReadNode::Directory(VerifiedDirectory {
                anchor: TargetAnchor {
                    dir_handle: owned,
                    tail: Vec::new(),
                },
            }));
        }

        let (parent_handle, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail");
        let handle = nt_create_file(
            parent_handle as Handle,
            leaf,
            FILE_GENERIC_READ | FILE_LIST_DIRECTORY | SYNCHRONIZE,
            0,
            FILE_OPEN,
            FILE_OPEN_REPARSE_POINT | FILE_OPEN_FOR_BACKUP_INTENT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(|st| {
            PermissionError::denied(format!("open {:?}: NTSTATUS 0x{:08x}", leaf, st as u32))
        })?;
        let info = get_file_info(handle.as_raw_handle())
            .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(PermissionError::denied(format!(
                "refusing to read reparse point {:?}",
                leaf
            )));
        }
        if (info.file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Ok(ReadNode::Directory(VerifiedDirectory {
                anchor: TargetAnchor {
                    dir_handle: handle,
                    tail: Vec::new(),
                },
            }));
        }
        let file = File::from(handle);
        let identity = FileIdentity::from_file(&file)
            .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
        Ok(ReadNode::File { file, identity })
    }

    pub(super) fn duplicate_dir(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        anchor
            .dir_handle
            .try_clone()
            .map(File::from)
            .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))
    }

    pub(super) fn open_parent(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        let (_, owned) = walk_tail_parents(anchor)?;
        match owned {
            Some(parent) => Ok(File::from(parent)),
            None => duplicate_dir(anchor),
        }
    }

    pub(super) fn open_create_new_verified(anchor: &TargetAnchor) -> Result<File, PermissionError> {
        let parent = prepare_create_parent(anchor, |_, _| Ok(()))?;
        create_leaf(&parent).map_err(|error| match error {
            CreateFileError::AlreadyExists(error)
            | CreateFileError::NotCreated(error)
            | CreateFileError::Other(error) => error,
        })
    }

    pub(super) fn prepare_create_parent(
        anchor: &TargetAnchor,
        mut verify: impl FnMut(&Path, usize) -> Result<(), PermissionError>,
    ) -> Result<TargetAnchor, PermissionError> {
        let mut current = TargetAnchor {
            dir_handle: anchor
                .dir_handle
                .try_clone()
                .map_err(|e| PermissionError::denied(format!("clone directory handle: {e}")))?,
            tail: vec![anchor.tail.last().expect("non-empty tail").clone()],
        };
        let parent_count = anchor.tail.len().saturating_sub(1);
        for (i, seg) in anchor.tail[..parent_count].iter().enumerate() {
            verify(&anchor_current_path(&current)?, parent_count - i)?;
            let cur = current.dir_handle.as_raw_handle();
            let next = match nt_create_file(
                cur as Handle,
                seg,
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_ATTRIBUTE_DIRECTORY,
                FILE_CREATE,
                FILE_DIRECTORY_FILE
                    | FILE_OPEN_REPARSE_POINT
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_SYNCHRONOUS_IO_NONALERT,
            ) {
                Ok(h) => h,
                Err(STATUS_OBJECT_NAME_COLLISION) => nt_create_file(
                    cur as Handle,
                    seg,
                    FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    0,
                    FILE_OPEN,
                    FILE_DIRECTORY_FILE
                        | FILE_OPEN_REPARSE_POINT
                        | FILE_OPEN_FOR_BACKUP_INTENT
                        | FILE_SYNCHRONOUS_IO_NONALERT,
                )
                .map_err(|st| {
                    PermissionError::denied(format!(
                        "open existing parent {:?}: NTSTATUS 0x{:08x}",
                        seg, st as u32
                    ))
                })?,
                Err(st) => {
                    return Err(PermissionError::denied(format!(
                        "create parent {:?}: NTSTATUS 0x{:08x}",
                        seg, st as u32
                    )));
                }
            };
            let info = get_file_info(next.as_raw_handle())
                .map_err(|e| PermissionError::denied(format!("stat parent {:?}: {e}", seg)))?;
            if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return Err(PermissionError::denied(format!(
                    "refusing to traverse reparse point {:?}",
                    seg
                )));
            }
            current.dir_handle = next;
        }
        Ok(current)
    }

    pub(super) fn create_leaf(anchor: &TargetAnchor) -> Result<File, CreateFileError> {
        let parent_handle = anchor.dir_handle.as_raw_handle();
        let leaf = anchor.tail.last().expect("non-empty tail");
        let handle = nt_create_file(
            parent_handle as Handle,
            leaf,
            FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_ATTRIBUTE_NORMAL,
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(|st| {
            let denied =
                PermissionError::denied(format!("create {:?}: NTSTATUS 0x{:08x}", leaf, st as u32));
            match st {
                STATUS_OBJECT_NAME_COLLISION => CreateFileError::AlreadyExists(denied),
                STATUS_ACCESS_DENIED | STATUS_MEDIA_WRITE_PROTECTED => {
                    CreateFileError::NotCreated(denied)
                }
                _ => denied.into(),
            }
        })?;
        Ok(File::from(handle))
    }

    pub(super) fn open_write_existing_verified(
        anchor: &TargetAnchor,
        read: bool,
    ) -> Result<File, PermissionError> {
        let (parent_handle, _guard) = walk_tail_parents(anchor)?;
        let leaf = anchor.tail.last().expect("non-empty tail");
        let handle = nt_create_file(
            parent_handle as Handle,
            leaf,
            FILE_GENERIC_WRITE
                | FILE_READ_ATTRIBUTES
                | SYNCHRONIZE
                | if read { FILE_GENERIC_READ } else { 0 },
            0,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT,
        )
        .map_err(|st| {
            let extra = if st == STATUS_NOT_A_DIRECTORY {
                " (not a directory)"
            } else {
                ""
            };
            PermissionError::denied(format!(
                "open {:?} for write{extra}: NTSTATUS 0x{:08x}",
                leaf, st as u32
            ))
        })?;
        let info = get_file_info(handle.as_raw_handle())
            .map_err(|e| PermissionError::denied(format!("stat {:?}: {e}", leaf)))?;
        if (info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(PermissionError::denied(format!(
                "refusing to write reparse point {:?}",
                leaf
            )));
        }
        Ok(File::from(handle))
    }
}
