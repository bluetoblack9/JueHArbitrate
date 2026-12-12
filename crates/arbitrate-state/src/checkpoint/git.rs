use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    ActionSummary, CheckpointError, CheckpointEvent, CheckpointEventKind, CheckpointManager,
    GIT_REF_PREFIX, GitCheckpoint, GitOutput, LABEL_MAX_CHARS, Object, RestoreOptions,
    RestoreResult, SCHEMA_VERSION, SystemGitRunner, corrupt_json, encode_row, is_link, read_index,
    reject_pending, write_index,
};
use crate::fs_atomic::atomic_write_bytes;

const PENDING_FILE: &str = "git-checkpoint-pending.json";

pub(super) struct GitState {
    available: Option<bool>,
    armed: bool,
    generation: u64,
    last_committed: u64,
    pending: Option<PendingCapture>,
}

impl Default for GitState {
    fn default() -> Self {
        Self {
            available: None,
            armed: true,
            generation: 0,
            last_committed: 0,
            pending: None,
        }
    }
}

struct PendingCapture {
    generation: u64,
    record: GitCheckpoint,
    ref_changed: bool,
}

impl GitState {
    fn confirm_capture(&mut self, pending: PendingCapture) -> CheckpointEvent {
        self.last_committed = self.last_committed.max(pending.record.turn);
        if pending.generation == self.generation {
            self.armed = false;
        }
        CheckpointEvent {
            kind: CheckpointEventKind::Git,
            turn: pending.record.turn,
            path: None,
            seq: 0,
            label: pending.record.label,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GitIntentOp {
    Create,
    Prune,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitCheckpointIntent {
    schema_version: u32,
    op: GitIntentOp,
    ref_name: String,
    #[serde(deserialize_with = "super::required_nullable")]
    old_oid: Option<String>,
    #[serde(deserialize_with = "super::required_nullable")]
    new_oid: Option<String>,
    #[serde(deserialize_with = "super::deserialize_object")]
    record: GitCheckpoint,
}

impl GitCheckpointIntent {
    fn new(op: GitIntentOp, record: GitCheckpoint) -> Self {
        let oid = Some(record.commit_sha.clone());
        let (old_oid, new_oid) = match op {
            GitIntentOp::Create => (None, oid),
            GitIntentOp::Prune => (oid, None),
        };
        Self {
            schema_version: SCHEMA_VERSION,
            op,
            ref_name: record.ref_name.clone(),
            old_oid,
            new_oid,
            record,
        }
    }

    fn write(&self, path: &Path) -> Result<(), CheckpointError> {
        let bytes = serde_json::to_vec(self).map_err(|err| corrupt_json(path, 1, err))?;
        atomic_write_bytes(path, &bytes, true)?;
        Ok(())
    }
}

enum RefTarget {
    Missing,
    Direct(String),
    Symbolic,
}

impl RefTarget {
    fn matches(&self, expected: Option<&str>) -> bool {
        match self {
            Self::Missing => expected.is_none(),
            Self::Direct(oid) => Some(oid.as_str()) == expected,
            Self::Symbolic => false,
        }
    }
}

struct GitPaths {
    index: PathBuf,
    pending: PathBuf,
}

impl CheckpointManager {
    /// Allows a checkpoint before the next destructive action.
    pub fn on_pre_turn(&self) {
        let mut state = self.git_state.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.armed = true;
    }

    /// Captures tracked working-tree changes before the first destructive action in a turn.
    pub fn maybe_create_git(&self, summary: &ActionSummary) {
        self.maybe_create_git_gated(summary, || true);
    }

    /// Checks the caller's authorization under the project lock, before Git or recovery runs.
    pub fn maybe_create_git_gated(&self, summary: &ActionSummary, allow: impl FnOnce() -> bool) {
        let mut events = Vec::new();
        let result = self.create_git(summary, &mut events, allow);
        if let Err(err) = result {
            self.warn(&format!("git checkpoint: {err}"));
        }
        for event in &events {
            self.emit(event);
        }
    }

    /// Reads the session index offline. An unfinished transaction requires a write operation to recover.
    pub fn list_git_checkpoints(&self) -> Result<Vec<GitCheckpoint>, CheckpointError> {
        let paths = self.git_paths()?;
        self.with_read_lock(|| {
            reject_pending(&paths.pending)?;
            self.read_git_index(&paths.index)
        })
    }

    /// Restores the worktree and index from an owned checkpoint ref without moving HEAD.
    pub fn restore_git(&self, opts: RestoreOptions) -> Result<RestoreResult, CheckpointError> {
        let mut events = Vec::new();
        let result = self.restore_git_locked(opts, &mut events);
        for event in &events {
            self.emit(event);
        }
        result
    }

    /// Deletes checkpoints strictly older than the provided Unix epoch.
    pub fn prune_git(&self, before_epoch: i64) -> Result<usize, CheckpointError> {
        let paths = self.git_paths()?;
        if before_epoch <= 0 {
            return Ok(0);
        }
        let mut events = Vec::new();
        let mut warnings = Vec::new();
        let result = self.prune_git_locked(&paths, before_epoch, &mut events, &mut warnings);
        for warning in &warnings {
            self.warn(warning);
        }
        for event in &events {
            self.emit(event);
        }
        result
    }

    fn create_git(
        &self,
        summary: &ActionSummary,
        events: &mut Vec<CheckpointEvent>,
        allow: impl FnOnce() -> bool,
    ) -> Result<(), CheckpointError> {
        let paths = self.git_paths()?;
        let _lock = self.project_lock()?;
        if !allow() {
            return Ok(());
        }
        let available = {
            let state = self.git_state.lock().unwrap();
            if !state.armed {
                return Ok(());
            }
            state.available
        };
        match available {
            Some(true) => {}
            Some(false) => return Ok(()),
            None => {
                let available = self
                    .git_command(&["rev-parse", "--is-inside-work-tree"])
                    .is_ok_and(|output| output.stdout.trim() == "true");
                self.git_state.lock().unwrap().available = Some(available);
                if !available {
                    return Err(git_error(
                        "Git checkpoint disabled because the working tree or Git executable is unavailable",
                    ));
                }
            }
        }

        let mut rows = self.recover_git(&paths, events)?;
        let (generation, last_committed) = {
            let state = self.git_state.lock().unwrap();
            if !state.armed {
                return Ok(());
            }
            (state.generation, state.last_committed)
        };
        let turn = rows
            .iter()
            .map(|row| row.turn)
            .max()
            .unwrap_or_default()
            .max(last_committed)
            .checked_add(1)
            .ok_or_else(|| git_error("checkpoint turn number is exhausted"))?;
        let label = short_label(&summary.label);
        let head_before = self.optional_git_stdout(&["rev-parse", "HEAD"]);
        let branch = self.optional_git_stdout(&["symbolic-ref", "--quiet", "--short", "HEAD"]);
        let message = format!("arbitrate checkpoint turn {turn}: {label}");
        let sha = self.git_command(&["stash", "create", &message])?.stdout;
        let sha = sha.trim();
        if sha.is_empty() {
            return Ok(());
        }
        if !valid_oid(sha) || (!head_before.is_empty() && !valid_oid(&head_before)) {
            return Err(git_error("expected a full lowercase Git object ID"));
        }

        let record = GitCheckpoint {
            schema_version: SCHEMA_VERSION,
            turn,
            ref_name: self.git_ref(turn),
            commit_sha: sha.into(),
            kind: summary.kind,
            label,
            created_at: self.now(),
            head_before,
            branch,
        };
        encode_row(&paths.index, rows.len() + 1, &record)?;
        if !matches!(self.ref_target(&record.ref_name)?, RefTarget::Missing) {
            return Err(git_error(format!(
                "checkpoint ref {} already exists",
                record.ref_name
            )));
        }
        let intent = GitCheckpointIntent::new(GitIntentOp::Create, record.clone());
        intent.write(&paths.pending)?;
        self.git_state.lock().unwrap().pending = Some(PendingCapture {
            generation,
            record: record.clone(),
            ref_changed: false,
        });
        let absent = "0".repeat(sha.len());
        self.git_command(&["update-ref", "--no-deref", &record.ref_name, sha, &absent])?;
        if let Some(pending) = &mut self.git_state.lock().unwrap().pending {
            pending.ref_changed = true;
        }
        rows.push(record);
        write_index(&paths.index, &rows)?;
        fs::remove_file(&paths.pending)?;
        self.confirm_pending_capture(&rows, true, events);
        Ok(())
    }

    fn restore_git_locked(
        &self,
        opts: RestoreOptions,
        events: &mut Vec<CheckpointEvent>,
    ) -> Result<RestoreResult, CheckpointError> {
        if opts.dry_run {
            let paths = self.git_paths()?;
            return self.with_read_lock(|| {
                reject_pending(&paths.pending)?;
                let rows = self.read_git_index(&paths.index)?;
                self.plan_git_restore(&rows, &opts)
            });
        }

        let paths = self.git_paths()?;
        let _lock = self.project_lock()?;
        let rows = self.recover_git(&paths, events)?;
        let result = self.plan_git_restore(&rows, &opts)?;
        self.git_command(&["read-tree", "--reset", "-u", &result.checkpoint.commit_sha])?;
        Ok(result)
    }

    fn plan_git_restore(
        &self,
        rows: &[GitCheckpoint],
        opts: &RestoreOptions,
    ) -> Result<RestoreResult, CheckpointError> {
        let last = rows.last().ok_or(CheckpointError::NoGitCheckpoints)?;
        let target = if opts.turn == 0 {
            last
        } else {
            rows.iter()
                .find(|row| row.turn == opts.turn)
                .ok_or(CheckpointError::TurnNotFound(opts.turn))?
        };

        self.verify_git_ref(target)?;
        let affected_files = if opts.dry_run {
            self.git_command(&[
                "--no-optional-locks",
                "diff",
                "--name-only",
                &target.commit_sha,
            ])
        } else {
            self.git_command(&["diff", "--name-only", &target.commit_sha])
        }
        .map(|out| {
            out.stdout
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
        if !opts.force {
            let status = if opts.dry_run {
                self.git_command(&["--no-optional-locks", "status", "--porcelain"])?
            } else {
                self.git_command(&["status", "--porcelain"])?
            }
            .stdout;
            if !status.is_empty() {
                return Err(CheckpointError::DirtyWorkingTree(status.trim_end().into()));
            }
        }

        Ok(RestoreResult {
            checkpoint: target.clone(),
            affected_files,
            dry_run: opts.dry_run,
        })
    }

    fn prune_git_locked(
        &self,
        paths: &GitPaths,
        before_epoch: i64,
        events: &mut Vec<CheckpointEvent>,
        warnings: &mut Vec<String>,
    ) -> Result<usize, CheckpointError> {
        let _lock = self.project_lock()?;
        let mut rows = self.recover_git(paths, events)?;
        let mut deleted = 0;
        let mut position = 0;
        while let Some(record) = rows.get(position) {
            if record.created_at >= before_epoch {
                position += 1;
                continue;
            }
            self.verify_git_ref(record)?;
            let intent = GitCheckpointIntent::new(GitIntentOp::Prune, record.clone());
            intent.write(&paths.pending)?;
            if let Err(err) = self.git_command(&[
                "update-ref",
                "--no-deref",
                "-d",
                &record.ref_name,
                &record.commit_sha,
            ]) {
                match self.ref_target(&record.ref_name)? {
                    RefTarget::Missing => {}
                    RefTarget::Direct(oid) if oid == record.commit_sha => {
                        fs::remove_file(&paths.pending)?;
                        warnings.push(format!("git checkpoint prune {}: {err}", record.ref_name));
                        position += 1;
                        continue;
                    }
                    RefTarget::Direct(_) | RefTarget::Symbolic => {
                        return Err(CheckpointError::RecoveryRequired(paths.pending.clone()));
                    }
                }
            }
            rows.remove(position);
            write_index(&paths.index, &rows)?;
            fs::remove_file(&paths.pending)?;
            deleted += 1;
        }
        Ok(deleted)
    }

    fn recover_git(
        &self,
        paths: &GitPaths,
        events: &mut Vec<CheckpointEvent>,
    ) -> Result<Vec<GitCheckpoint>, CheckpointError> {
        let mut rows = self.read_git_index(&paths.index)?;
        let pending = read_git_intent(&paths.pending)?;
        let own_intent = pending.as_ref().is_some_and(|intent| {
            matches!(intent.op, GitIntentOp::Create)
                && self
                    .git_state
                    .lock()
                    .unwrap()
                    .pending
                    .as_ref()
                    .is_some_and(|capture| capture.record == intent.record)
        });
        if let Some(intent) = pending {
            let recovery_required = || CheckpointError::RecoveryRequired(paths.pending.clone());
            let oid = Some(intent.record.commit_sha.as_str());
            let expected = match intent.op {
                GitIntentOp::Create => (None, oid),
                GitIntentOp::Prune => (oid, None),
            };
            if intent.schema_version != SCHEMA_VERSION
                || !self.valid_git_record(&intent.record)
                || intent.ref_name != intent.record.ref_name
                || (intent.old_oid.as_deref(), intent.new_oid.as_deref()) != expected
            {
                return Err(recovery_required());
            }
            encode_row(&paths.index, 1, &intent.record).map_err(|_| recovery_required())?;
            let position = rows.iter().position(|row| row.turn == intent.record.turn);
            if position.is_some_and(|i| rows[i] != intent.record) {
                return Err(recovery_required());
            }
            if matches!(intent.op, GitIntentOp::Create)
                && rows.iter().any(|row| row.turn > intent.record.turn)
            {
                return Err(recovery_required());
            }

            let current = self.ref_target(&intent.ref_name)?;
            let changed = if current.matches(intent.new_oid.as_deref()) {
                match (intent.op, position) {
                    (GitIntentOp::Create, None) => {
                        rows.push(intent.record);
                        true
                    }
                    (GitIntentOp::Prune, Some(i)) => {
                        rows.remove(i);
                        true
                    }
                    _ => false,
                }
            } else if current.matches(intent.old_oid.as_deref()) {
                match (intent.op, position) {
                    (GitIntentOp::Create, None) | (GitIntentOp::Prune, Some(_)) => false,
                    _ => return Err(recovery_required()),
                }
            } else {
                return Err(recovery_required());
            };

            if changed {
                write_index(&paths.index, &rows)?;
            }
            fs::remove_file(&paths.pending)?;
        }
        self.confirm_pending_capture(&rows, own_intent, events);
        Ok(rows)
    }

    fn confirm_pending_capture(
        &self,
        rows: &[GitCheckpoint],
        own_intent: bool,
        events: &mut Vec<CheckpointEvent>,
    ) {
        let mut state = self.git_state.lock().unwrap();
        if let Some(pending) = state.pending.take()
            && (rows.contains(&pending.record) || (pending.ref_changed && !own_intent))
        {
            events.push(state.confirm_capture(pending));
        }
    }

    fn git_paths(&self) -> Result<GitPaths, CheckpointError> {
        let dir = self.checkpoint_dir()?;
        Ok(GitPaths {
            index: dir.join("checkpoints.jsonl"),
            pending: dir.join(PENDING_FILE),
        })
    }

    fn git_ref(&self, turn: u64) -> String {
        format!("{GIT_REF_PREFIX}/{}/{turn}", self.session_id())
    }

    fn read_git_index(&self, path: &Path) -> Result<Vec<GitCheckpoint>, CheckpointError> {
        let rows: Vec<GitCheckpoint> = read_index(path)?;
        let mut turns = BTreeSet::new();
        for (offset, row) in rows.iter().enumerate() {
            if !self.valid_git_record(row) || !turns.insert(row.turn) {
                return Err(corrupt_json(path, offset + 1, "invalid Git checkpoint row"));
            }
        }
        Ok(rows)
    }

    fn valid_git_record(&self, row: &GitCheckpoint) -> bool {
        row.schema_version == SCHEMA_VERSION
            && row.turn > 0
            && row.ref_name == self.git_ref(row.turn)
            && valid_oid(&row.commit_sha)
            && (row.head_before.is_empty() || valid_oid(&row.head_before))
    }

    fn verify_git_ref(&self, record: &GitCheckpoint) -> Result<(), CheckpointError> {
        let name = &record.ref_name;
        match self.ref_target(name)? {
            RefTarget::Direct(oid) if oid == record.commit_sha => Ok(()),
            RefTarget::Direct(_) => Err(git_error(format!("checkpoint ref {name} changed"))),
            RefTarget::Symbolic => Err(git_error(format!("checkpoint ref {name} is symbolic"))),
            RefTarget::Missing => Err(git_error(format!("checkpoint ref {name} is missing"))),
        }
    }

    fn ref_target(&self, name: &str) -> Result<RefTarget, CheckpointError> {
        // Unlike rev-parse, for-each-ref does not expand a fully spelled ref via Git's DWIM rules.
        let args = [
            "for-each-ref",
            "--format=%(objectname)%09%(refname)%09%(symref)",
            "--",
            name,
        ];
        let out = self.git_command(&args)?;
        if !out.stderr.is_empty() {
            return Err(git_error(format!(
                "git {}: {}",
                args.join(" "),
                out.stderr.trim()
            )));
        }
        for line in out.stdout.lines() {
            let mut fields = line.split('\t');
            let (Some(oid), Some(found), Some(symbolic), None) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(git_error("invalid Git ref lookup response"));
            };
            if found == name {
                if !symbolic.is_empty() {
                    return Ok(RefTarget::Symbolic);
                }
                if !valid_oid(oid) {
                    return Err(git_error("invalid Git object ID in ref lookup response"));
                }
                return Ok(RefTarget::Direct(oid.into()));
            }
        }

        // for-each-ref omits dangling symbolic refs regardless of whether the name exists.
        let args = ["symbolic-ref", "--quiet", name];
        let out = self.run_git(&args)?;
        match out.status {
            0 => Ok(RefTarget::Symbolic),
            1 if out.stdout.is_empty() && out.stderr.is_empty() => Ok(RefTarget::Missing),
            _ => Err(command_error(&args, &out)),
        }
    }

    fn optional_git_stdout(&self, args: &[&str]) -> String {
        self.git_command(args)
            .map(|out| out.stdout.trim().into())
            .unwrap_or_default()
    }

    fn git_command(&self, args: &[&str]) -> Result<GitOutput, CheckpointError> {
        let out = self.run_git(args)?;
        if out.status != 0 {
            return Err(command_error(args, &out));
        }
        Ok(out)
    }

    fn run_git(&self, args: &[&str]) -> Result<GitOutput, CheckpointError> {
        self.cfg
            .git
            .as_deref()
            .unwrap_or(&SystemGitRunner)
            .run(&self.cfg.cwd, args)
            .map_err(|err| git_error(format!("git {}: {err}", args.join(" "))))
    }
}

fn read_git_intent(path: &Path) -> Result<Option<GitCheckpointIntent>, CheckpointError> {
    let recovery_required = || CheckpointError::RecoveryRequired(path.to_owned());
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && !is_link(&meta) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(recovery_required()),
    }
    let bytes = fs::read(path).map_err(|_| recovery_required())?;
    serde_json::from_slice::<Object<GitCheckpointIntent>>(&bytes)
        .map(|intent| Some(intent.0))
        .map_err(|_| recovery_required())
}

fn valid_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        && value.bytes().any(|byte| byte != b'0')
}

fn short_label(label: &str) -> String {
    let label = label.trim();
    if label.chars().nth(LABEL_MAX_CHARS).is_some() {
        let mut short: String = label.chars().take(LABEL_MAX_CHARS - 1).collect();
        short.push('…');
        short
    } else {
        label.into()
    }
}

fn git_error(detail: impl Into<String>) -> CheckpointError {
    CheckpointError::GitCommand(detail.into())
}

fn command_error(args: &[&str], output: &GitOutput) -> CheckpointError {
    git_error(format!(
        "git {} exited with status {}: {}",
        args.join(" "),
        output.status,
        output.stderr.trim(),
    ))
}
