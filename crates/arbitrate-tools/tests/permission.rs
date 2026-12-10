use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::SystemTime;

use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest,
};
use arbitrate_tools::cancel::{CancelSource, ExecContext};
#[cfg(unix)]
use arbitrate_tools::permission::VerifiedRead;
use arbitrate_tools::permission::{
    Action, Display, ERR_DENIED_PREFIX, FileIdentity, Kind, Policy, Preference, Restriction,
    Workflow,
};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "arbitrate-perm-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct RecordingApproval {
    decision: ApprovalDecision,
    calls: AtomicUsize,
    seen: Mutex<Vec<ApprovalRequest>>,
    delay: Duration,
    on_call: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl RecordingApproval {
    fn new(decision: ApprovalDecision) -> Arc<Self> {
        Arc::new(Self {
            decision,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            delay: Duration::ZERO,
            on_call: None,
        })
    }

    fn with_hook(decision: ApprovalDecision, hook: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            decision,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(Vec::new()),
            delay: Duration::ZERO,
            on_call: Some(Arc::new(hook)),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn last_request(&self) -> Option<ApprovalRequest> {
        self.seen.lock().unwrap().last().cloned()
    }
}

impl ApprovalCallback for RecordingApproval {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(request.clone());
        let decision = self.decision.clone();
        let delay = self.delay;
        let on_call = self.on_call.clone();
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if let Some(hook) = on_call {
                hook();
            }
            Ok(decision)
        })
    }
}

struct FailingApproval;

impl ApprovalCallback for FailingApproval {
    fn approve<'a>(&'a self, _request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async { Err("callback transport disconnected".into()) })
    }
}

fn action_bash(cmd: &str, read_only: bool) -> Action {
    Action {
        kind: Kind::Bash,
        path: None,
        command: Some(cmd.into()),
        read_only,
        display: Display::default(),
    }
}

fn action_path(kind: Kind, path: impl Into<PathBuf>) -> Action {
    Action {
        kind,
        path: Some(path.into()),
        command: None,
        read_only: false,
        display: Display::default(),
    }
}

// ---------------------------------------------------------------------------
// CancelSource / CancelSignal / ExecContext
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_signal_triggers_and_dropped_source_does_not_false_trigger() {
    let (src, sig) = CancelSource::new();
    assert!(!src.is_cancelled());
    assert!(!sig.is_cancelled());

    let sig2 = src.signal();
    src.cancel();
    assert!(src.is_cancelled());
    assert!(sig.is_cancelled());
    assert!(sig2.is_cancelled());
    // cancelled() must resolve immediately even when cancelled before awaiting
    tokio::time::timeout(Duration::from_millis(100), sig.cancelled())
        .await
        .expect("cancelled signal should resolve immediately");

    // Dropping an uncancelled source must NOT resolve cancelled()
    let (src_drop, sig_drop) = CancelSource::new();
    drop(src_drop);
    assert!(!sig_drop.is_cancelled());
    let timed = tokio::time::timeout(Duration::from_millis(50), sig_drop.cancelled()).await;
    assert!(
        timed.is_err(),
        "dropping uncancelled source must not trigger cancelled()"
    );
}

#[test]
fn exec_context_shares_policy_and_cancel() {
    let root = TempDirGuard::new("exec-ctx");
    let policy = Arc::new(Policy::new(root.path(), Preference::Ask).unwrap());
    let (src, sig) = CancelSource::new();
    let ctx = ExecContext::with_cancel(Arc::clone(&policy), sig);
    assert_eq!(ctx.workflow(), Workflow::None);
    assert!(!ctx.is_cancelled());

    policy.set_workflow(Workflow::PlanAnalyze);
    assert_eq!(ctx.workflow(), Workflow::PlanAnalyze);

    src.cancel();
    assert!(ctx.is_cancelled());
    assert!(ctx.cancel().is_some());

    let ctx_plain = ExecContext::new(policy);
    assert!(!ctx_plain.is_cancelled());
    assert!(ctx_plain.cancel().is_none());
}

// ---------------------------------------------------------------------------
// Preference(3) x Workflow(3) full matrix + upstream parity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn yolo_allows_everything_under_workflow_none() {
    let root = TempDirGuard::new("yolo");
    let p = Policy::new(root.path(), Preference::Yolo).unwrap();
    for a in [
        action_bash("rm -rf /", false),
        action_path(Kind::Write, "/etc/hosts"),
        action_path(Kind::Edit, "/no/such/place/file"),
    ] {
        p.check(&a)
            .await
            .unwrap_or_else(|e| panic!("yolo denied {a:?}: {e}"));
    }
}

#[tokio::test]
async fn bash_requires_yolo_under_deny() {
    let root = TempDirGuard::new("bash-deny");
    let p = Policy::new(root.path(), Preference::Deny).unwrap();
    let err = p.check(&action_bash("ls", false)).await.unwrap_err();
    assert!(err.is_denied());
    assert!(err.to_string().starts_with(ERR_DENIED_PREFIX));
    assert!(err.to_string().contains("re-run arbitrate with --yolo"));
}

#[tokio::test]
async fn write_inside_and_outside_cwd_under_deny() {
    let root = TempDirGuard::new("write-in");
    let other = TempDirGuard::new("write-out");
    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    for path in [
        root.path().join("a.txt"),
        root.path().join("deep/nested/b.txt"),
        root.path().to_path_buf(),
        root.path().join("..foo"),
    ] {
        p.check(&action_path(Kind::Write, path))
            .await
            .expect("in-cwd write should be allowed");
    }

    let err = p
        .check(&action_path(Kind::Write, other.path().join("x.txt")))
        .await
        .unwrap_err();
    assert!(err.is_denied());

    let err = p
        .check(&action_path(Kind::Edit, other.path().join("y.txt")))
        .await
        .unwrap_err();
    assert!(err.is_denied());
}

#[tokio::test]
async fn ask_mode_callback_decisions_and_safe_action_bypass() {
    let root = TempDirGuard::new("ask-cb");
    let p = Policy::new(root.path(), Preference::Ask).unwrap();

    // No callback -> fail-closed deny mentioning --yolo
    let err = p.check(&action_bash("ls", false)).await.unwrap_err();
    assert!(err.is_denied());
    assert!(err.to_string().contains("--yolo"));

    // AllowOnce
    let allow_cb = RecordingApproval::new(ApprovalDecision::AllowOnce);
    p.set_approval_callback(Some(allow_cb.clone()));
    p.check(&action_bash("ls -la", false)).await.unwrap();
    assert_eq!(allow_cb.calls(), 1);
    assert_eq!(
        allow_cb.last_request().unwrap().command.as_deref(),
        Some("ls -la")
    );

    // Safe action inside cwd skips callback
    p.check(&action_path(Kind::Write, root.path().join("safe.txt")))
        .await
        .unwrap();
    assert_eq!(allow_cb.calls(), 1);

    // Deny decision attributes to user
    let deny_cb = RecordingApproval::new(ApprovalDecision::Deny {
        reason: Some("too risky".into()),
    });
    p.set_approval_callback(Some(deny_cb));
    let err = p.check(&action_bash("rm -rf /", false)).await.unwrap_err();
    assert!(err.is_denied());
    assert!(err.to_string().contains("user declined"));
    assert!(err.to_string().contains("too risky"));

    // Callback error fails closed
    p.set_approval_callback(Some(Arc::new(FailingApproval)));
    let err = p.check(&action_bash("ls", false)).await.unwrap_err();
    assert!(err.is_denied());
}

#[tokio::test]
async fn always_allow_semantics_and_reset_boundaries() {
    let root = TempDirGuard::new("always-allow");
    let other = TempDirGuard::new("always-allow-other");
    let p = Policy::new(root.path(), Preference::Ask).unwrap();

    let cb = RecordingApproval::new(ApprovalDecision::AllowKindForSession);
    p.set_approval_callback(Some(cb.clone()));

    // First outside edit asks and grants Kind::Edit for session
    p.check(&action_path(Kind::Edit, other.path().join("a.txt")))
        .await
        .unwrap();
    assert_eq!(cb.calls(), 1);
    assert!(p.always_allowed(Kind::Edit));

    // Second outside edit skips callback
    p.check(&action_path(Kind::Edit, other.path().join("b.txt")))
        .await
        .unwrap();
    assert_eq!(cb.calls(), 1);

    // Other kind (Bash) still consults callback
    let deny_cb = RecordingApproval::new(ApprovalDecision::Deny { reason: None });
    p.set_approval_callback(Some(deny_cb.clone()));
    let err = p.check(&action_bash("echo hi", false)).await.unwrap_err();
    assert!(err.is_denied());
    assert_eq!(deny_cb.calls(), 1);

    // AlwaysAllow NEVER bypasses PrefDeny
    p.set_pref(Preference::Deny);
    p.set_always_allow(Kind::Edit);
    let err = p
        .check(&action_path(Kind::Edit, other.path().join("c.txt")))
        .await
        .unwrap_err();
    assert!(err.is_denied());

    // SetPref and SetWorkflow clear always_allow
    p.set_pref(Preference::Ask);
    assert!(!p.always_allowed(Kind::Edit));
    p.set_always_allow(Kind::Bash);
    assert!(p.always_allowed(Kind::Bash));
    p.set_workflow(Workflow::PlanAnalyze);
    assert!(!p.always_allowed(Kind::Bash));

    // Even if re-granted during PlanAnalyze, workflow trumps always_allow
    p.set_always_allow(Kind::Edit);
    let err = p
        .check(&action_path(Kind::Edit, root.path().join("x.rs")))
        .await
        .unwrap_err();
    assert!(err.is_denied());

    // Spawn does NOT inherit always_allow
    p.set_workflow(Workflow::None);
    p.set_always_allow(Kind::Edit);
    let child = p.spawn(root.path(), Restriction::default()).unwrap();
    assert!(!child.always_allowed(Kind::Edit));
}

#[tokio::test]
async fn workflow_matrix_plan_analyze_and_plan_execute_pre_approved() {
    let root = TempDirGuard::new("wf-matrix");
    let other = TempDirGuard::new("wf-matrix-other");

    // PrefYolo + PlanAnalyze MUST stay read-only
    let p = Policy::new(root.path(), Preference::Yolo).unwrap();
    p.set_workflow(Workflow::PlanAnalyze);
    assert!(p.is_plan());
    assert!(p.is_yolo());

    // Allowed in PlanAnalyze: Read inside cwd, Git, ReadOnly Bash
    p.check(&action_path(Kind::Read, root.path().join("lib.rs")))
        .await
        .unwrap();
    p.check(&Action {
        kind: Kind::Git,
        path: None,
        command: None,
        read_only: true,
        display: Display::default(),
    })
    .await
    .unwrap();
    p.check(&action_bash("cargo check", true)).await.unwrap();

    // Denied in PlanAnalyze: Read outside cwd, non-ReadOnly Bash, Write, Edit, MemoryRemember, SkillInstall
    assert!(
        p.check(&action_path(Kind::Read, other.path().join("secret")))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        p.check(&action_bash("rm -rf .", false))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        p.check(&action_path(Kind::Write, root.path().join("a.rs")))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        p.check(&action_path(Kind::Edit, root.path().join("a.rs")))
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        p.check(&Action {
            kind: Kind::MemoryRemember,
            path: None,
            command: None,
            read_only: false,
            display: Display {
                memory_name: Some("fact".into()),
                ..Display::default()
            },
        })
        .await
        .unwrap_err()
        .is_denied()
    );
    assert!(
        p.check(&Action {
            kind: Kind::SkillInstall,
            path: None,
            command: None,
            read_only: false,
            display: Display {
                skill_name: Some("demo".into()),
                ..Display::default()
            },
        })
        .await
        .unwrap_err()
        .is_denied()
    );

    // PlanExecute + pre_approved bypasses ask callback for Bash/Write/Edit but NOT MemoryRemember/SkillInstall
    let p_exec = Policy::new(root.path(), Preference::Ask).unwrap();
    let deny_cb = RecordingApproval::new(ApprovalDecision::Deny { reason: None });
    p_exec.set_approval_callback(Some(deny_cb.clone()));
    p_exec.set_workflow(Workflow::PlanExecute);
    p_exec.set_pre_approved(true);

    p_exec
        .check(&action_bash("cargo test", false))
        .await
        .unwrap();
    p_exec
        .check(&action_path(Kind::Write, other.path().join("w.txt")))
        .await
        .unwrap();
    p_exec
        .check(&action_path(Kind::Edit, other.path().join("e.txt")))
        .await
        .unwrap();
    assert_eq!(deny_cb.calls(), 0);

    assert!(
        p_exec
            .check(&Action {
                kind: Kind::MemoryRemember,
                path: None,
                command: None,
                read_only: false,
                display: Display {
                    memory_name: Some("m".into()),
                    ..Display::default()
                },
            })
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(
        p_exec
            .check(&Action {
                kind: Kind::SkillInstall,
                path: None,
                command: None,
                read_only: false,
                display: Display {
                    skill_name: Some("s".into()),
                    ..Display::default()
                },
            })
            .await
            .unwrap_err()
            .is_denied()
    );

    // SetPref does NOT clear pre_approved, SetWorkflow DOES
    p_exec.set_pref(Preference::Yolo);
    assert!(p_exec.pre_approved());
    p_exec.set_workflow(Workflow::None);
    assert!(!p_exec.pre_approved());

    // ReadOnly bash allowed across all Preference x Workflow combinations
    for pref in [Preference::Deny, Preference::Ask, Preference::Yolo] {
        for wf in [Workflow::None, Workflow::PlanAnalyze, Workflow::PlanExecute] {
            let pol = Policy::new(root.path(), pref).unwrap();
            pol.set_workflow(wf);
            let cb = RecordingApproval::new(ApprovalDecision::Deny { reason: None });
            pol.set_approval_callback(Some(cb.clone()));
            pol.check(&action_bash("cargo check", true)).await.unwrap();
            assert_eq!(cb.calls(), 0);
        }
    }
}

#[tokio::test]
async fn spawn_and_tighten_enforce_monotonic_restrictions() {
    let root = TempDirGuard::new("spawn");
    let wt = TempDirGuard::new("spawn-wt");

    // Preference monotonic table
    let pref_cases = [
        (Preference::Deny, None, Some(Preference::Deny)),
        (Preference::Ask, None, Some(Preference::Ask)),
        (Preference::Yolo, None, Some(Preference::Yolo)),
        (
            Preference::Deny,
            Some(Preference::Deny),
            Some(Preference::Deny),
        ),
        (
            Preference::Ask,
            Some(Preference::Ask),
            Some(Preference::Ask),
        ),
        (
            Preference::Yolo,
            Some(Preference::Yolo),
            Some(Preference::Yolo),
        ),
        (
            Preference::Ask,
            Some(Preference::Deny),
            Some(Preference::Deny),
        ),
        (
            Preference::Yolo,
            Some(Preference::Ask),
            Some(Preference::Ask),
        ),
        (
            Preference::Yolo,
            Some(Preference::Deny),
            Some(Preference::Deny),
        ),
        (Preference::Deny, Some(Preference::Ask), None),
        (Preference::Deny, Some(Preference::Yolo), None),
        (Preference::Ask, Some(Preference::Yolo), None),
    ];
    for (parent_pref, child_pref, want) in pref_cases {
        let parent = Policy::new(root.path(), parent_pref).unwrap();
        let res = parent.spawn(
            wt.path(),
            Restriction {
                pref: child_pref,
                workflow: None,
            },
        );
        match want {
            Some(expected) => assert_eq!(res.unwrap().pref(), expected),
            None => assert!(
                res.is_err(),
                "expected loosen error for {parent_pref:?} -> {child_pref:?}"
            ),
        }
    }

    // Workflow monotonic table
    let wf_cases = [
        (Workflow::None, None, Some(Workflow::None)),
        (
            Workflow::None,
            Some(Workflow::PlanAnalyze),
            Some(Workflow::PlanAnalyze),
        ),
        (
            Workflow::None,
            Some(Workflow::PlanExecute),
            Some(Workflow::PlanExecute),
        ),
        (Workflow::PlanAnalyze, None, Some(Workflow::PlanAnalyze)),
        (
            Workflow::PlanAnalyze,
            Some(Workflow::PlanAnalyze),
            Some(Workflow::PlanAnalyze),
        ),
        (Workflow::PlanAnalyze, Some(Workflow::PlanExecute), None),
        (Workflow::PlanAnalyze, Some(Workflow::None), None),
        (Workflow::PlanExecute, None, Some(Workflow::PlanExecute)),
        (
            Workflow::PlanExecute,
            Some(Workflow::PlanExecute),
            Some(Workflow::PlanExecute),
        ),
        (
            Workflow::PlanExecute,
            Some(Workflow::PlanAnalyze),
            Some(Workflow::PlanAnalyze),
        ),
        (Workflow::PlanExecute, Some(Workflow::None), None),
    ];
    for (parent_wf, child_wf, want) in wf_cases {
        let parent = Policy::new(root.path(), Preference::Yolo).unwrap();
        parent.set_workflow(parent_wf);
        let res = parent.tighten(Restriction {
            pref: None,
            workflow: child_wf,
        });
        match want {
            Some(expected) => assert_eq!(res.unwrap().workflow(), expected),
            None => assert!(
                res.is_err(),
                "expected workflow escape error for {parent_wf:?} -> {child_wf:?}"
            ),
        }
    }

    // pre_approved and callbacks are NEVER inherited by spawn
    let parent = Policy::new(root.path(), Preference::Ask).unwrap();
    parent.set_workflow(Workflow::PlanExecute);
    parent.set_pre_approved(true);
    parent.set_approval_callback(Some(RecordingApproval::new(ApprovalDecision::AllowOnce)));
    let child = parent.spawn(wt.path(), Restriction::default()).unwrap();
    assert!(!child.pre_approved());
    assert!(parent.pre_approved());
    assert!(
        child
            .check(&action_bash("echo hi", false))
            .await
            .unwrap_err()
            .is_denied()
    );
}

#[tokio::test]
async fn generation_and_cwd_recheck_invalidates_inflight_approval() {
    let root = TempDirGuard::new("gen-recheck");
    let other = TempDirGuard::new("gen-recheck-other");
    let p = Arc::new(Policy::new(root.path(), Preference::Ask).unwrap());

    // Posture flips to Deny while approval callback is running -> fail-closed
    let p_clone = Arc::clone(&p);
    let cb = RecordingApproval::with_hook(ApprovalDecision::AllowOnce, move || {
        p_clone.set_pref(Preference::Deny);
    });
    p.set_approval_callback(Some(cb));
    let err = p.check(&action_bash("echo hi", false)).await.unwrap_err();
    assert!(err.is_denied());

    // Workflow flips to PlanAnalyze while approval callback is running -> fail-closed
    p.set_pref(Preference::Ask);
    let p_clone2 = Arc::clone(&p);
    let cb2 = RecordingApproval::with_hook(ApprovalDecision::AllowKindForSession, move || {
        p_clone2.set_workflow(Workflow::PlanAnalyze);
    });
    p.set_approval_callback(Some(cb2));
    let err = p.check(&action_bash("echo hi", false)).await.unwrap_err();
    assert!(err.is_denied());
    assert!(!p.always_allowed(Kind::Bash));

    // Reanchor between prepare_path and approve_prepared_path -> fail-closed
    p.set_workflow(Workflow::None);
    p.set_pref(Preference::Deny);
    let target = p.prepare_path(root.path().join("a.txt")).unwrap();
    p.reanchor(other.path()).unwrap();
    let err = p
        .approve_prepared_path(
            &target,
            &action_path(Kind::Write, root.path().join("a.txt")),
        )
        .await
        .unwrap_err();
    assert!(err.is_denied());
}

#[tokio::test]
async fn on_destructive_fires_only_on_allowed_destructive_and_catches_panic() {
    let root = TempDirGuard::new("destructive");
    let p = Policy::new(root.path(), Preference::Yolo).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&count);
    p.set_on_destructive(Some(Arc::new(move |_| {
        c.fetch_add(1, Ordering::SeqCst);
        panic!("simulated checkpoint panic");
    })));

    assert!(Policy::is_destructive(&action_bash("rm -rf x", false)));
    assert!(!Policy::is_destructive(&action_bash("cargo check", true)));
    assert!(Policy::is_destructive(&action_path(Kind::Write, "a")));
    assert!(Policy::is_destructive(&action_path(Kind::Edit, "a")));
    assert!(!Policy::is_destructive(&action_path(Kind::Read, "a")));

    // Destructive allowed -> hook fires, panic caught, check still returns Ok
    p.check(&action_path(Kind::Write, root.path().join("f.txt")))
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);

    // Non-destructive -> hook does NOT fire
    p.check(&action_bash("cargo check", true)).await.unwrap();
    p.check(&action_path(Kind::Read, root.path().join("f.txt")))
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);

    // Denied destructive -> hook does NOT fire
    p.set_pref(Preference::Deny);
    let _ = p.check(&action_bash("rm -rf x", false)).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn reanchor_moves_cwd_and_resolve() {
    let old = TempDirGuard::new("reanchor-old");
    let new_dir = TempDirGuard::new("reanchor-new");
    let p = Policy::new(old.path(), Preference::Deny).unwrap();
    assert_eq!(p.cwd(), old.path());

    p.reanchor(new_dir.path()).unwrap();
    assert_eq!(p.cwd(), new_dir.path());
    assert_eq!(p.resolve("x.txt").unwrap(), new_dir.path().join("x.txt"));
    p.check(&action_path(Kind::Write, new_dir.path().join("x.txt")))
        .await
        .unwrap();

    // Reanchor to non-existent absolute path succeeds (upstream reanchor_test parity)
    p.reanchor("/definitely/absolute/path").unwrap();
}

// ---------------------------------------------------------------------------
// Security: tail validation, unresolved .., symlinks, FIFO, rename-out, TOCTOU
// ---------------------------------------------------------------------------

#[test]
fn unresolved_parent_after_missing_component_is_rejected_with_zero_writes() {
    let root = TempDirGuard::new("unresolved-dotdot");
    let outside = TempDirGuard::new("unresolved-dotdot-out");
    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    let outside_name = outside.path().file_name().unwrap().to_string_lossy();
    let escape = format!("missing/../../{outside_name}/pwn.txt");
    let err = p.prepare_path(&escape).unwrap_err();
    assert!(err.is_denied(), "expected denied, got {err:?}");
    assert!(!root.path().join("missing").exists());
    assert!(!outside.path().join("pwn.txt").exists());
}

#[cfg(unix)]
#[test]
fn unix_allows_backslash_in_normal_filename() {
    let root = TempDirGuard::new("unix-backslash");
    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    let target = p.prepare_path(r"foo\bar.txt").unwrap();
    assert!(target.within_cwd());
    let mut f = target.open_create_new_verified().unwrap();
    f.write_all(b"backslash-ok").unwrap();
    drop(f);

    let target2 = p.prepare_path(r"foo\bar.txt").unwrap();
    let (mut rf, _id) = target2.open_read_verified().unwrap();
    let mut buf = String::new();
    rf.read_to_string(&mut buf).unwrap();
    assert_eq!(buf, "backslash-ok");
}

#[cfg(unix)]
#[test]
fn unix_fifo_is_rejected_immediately_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let root = TempDirGuard::new("unix-fifo");
    let fifo_path = root.path().join("pipe.fifo");
    let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo failed");

    let p = Policy::new(root.path(), Preference::Deny).unwrap();
    let target = p.prepare_path(&fifo_path).unwrap();

    let start = std::time::Instant::now();
    assert!(target.open_read_verified().is_err());
    assert!(target.open_read_or_list_dir_verified().is_err());
    let dummy_id = FileIdentity {
        dev: 0,
        ino: 0,
        size: 0,
        modified: Some(SystemTime::now()),
    };
    assert!(target.open_write_existing_verified(&dummy_id).is_err());
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "FIFO open must reject immediately without hanging"
    );
}

#[cfg(unix)]
#[test]
fn unix_valid_dir_symlink_and_dangling_symlink_and_escape_symlink() {
    use std::os::unix::fs::symlink;

    let root = TempDirGuard::new("unix-symlink");
    let outside = TempDirGuard::new("unix-symlink-out");
    let real_dir = root.path().join("real_dir");
    fs::create_dir_all(&real_dir).unwrap();
    fs::write(real_dir.join("hello.txt"), b"hello").unwrap();
    fs::write(root.path().join("target.txt"), b"root-target").unwrap();

    // Valid in-cwd dir symlink (tests macOS ENOTDIR branch on openat(O_DIRECTORY|O_NOFOLLOW))
    let dir_link = root.path().join("dir_link");
    symlink(&real_dir, &dir_link).unwrap();

    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    let t_file = p.prepare_path(dir_link.join("hello.txt")).unwrap();
    assert!(t_file.within_cwd());
    let (mut f, _) = t_file.open_read_verified().unwrap();
    let mut s = String::new();
    f.read_to_string(&mut s).unwrap();
    assert_eq!(s, "hello");

    // Shallow directory listing via verified dir handle
    let t_dir = p.prepare_path(&dir_link).unwrap();
    assert!(t_dir.within_cwd());
    match t_dir.open_read_or_list_dir_verified().unwrap() {
        VerifiedRead::Dir { entries } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "hello.txt");
            assert!(!entries[0].is_dir);
            assert_eq!(entries[0].size, 5);
        }
        other => panic!("expected Dir, got {other:?}"),
    }

    // Synthetic path `dir_link/../target.txt` resolves consistently to root/target.txt
    let t_parent = p.prepare_path("dir_link/../target.txt").unwrap();
    assert!(t_parent.within_cwd());
    let (mut f2, _) = t_parent.open_read_verified().unwrap();
    let mut s2 = String::new();
    f2.read_to_string(&mut s2).unwrap();
    assert_eq!(s2, "root-target");

    // Dangling symlink MUST be rejected
    let dangling = root.path().join("dangling");
    symlink(outside.path().join("does_not_exist"), &dangling).unwrap();
    assert!(p.prepare_path(&dangling).unwrap_err().is_denied());

    // Symlink pointing outside cwd: deep create denied with zero files/dirs created outside
    let escape = root.path().join("escape");
    symlink(outside.path(), &escape).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let err = rt
        .block_on(p.authorize_path(&action_path(
            Kind::Write,
            escape.join("new_sub/deep/pwn.txt"),
        )))
        .unwrap_err();
    assert!(err.is_denied());
    assert!(!outside.path().join("new_sub").exists());
}

#[cfg(unix)]
#[test]
fn unix_rename_out_prewrite_check_and_post_prepare_swap_blocked() {
    use std::os::unix::fs::symlink;

    let root = TempDirGuard::new("rename-out");
    let outside = TempDirGuard::new("rename-out-dest");
    let sub = root.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    // Prepare target inside `sub`, then rename `sub` outside cwd before writing
    let target = p.prepare_path(sub.join("new.txt")).unwrap();
    assert!(target.within_cwd());
    let moved_sub = outside.path().join("moved_sub");
    fs::rename(&sub, &moved_sub).unwrap();

    let err = target.open_create_new_verified().unwrap_err();
    assert!(err.is_denied(), "rename-out must be rejected: {err:?}");
    assert!(!moved_sub.join("new.txt").exists());

    // Post-prepare replacement with outside symlink intercepted across read/list/create/write
    let sub2 = root.path().join("sub2");
    fs::create_dir_all(&sub2).unwrap();
    let existing = sub2.join("doc.txt");
    fs::write(&existing, b"v1").unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, b"TOPSECRET").unwrap();

    let target_existing = p.prepare_path(&existing).unwrap();
    let (_rf, id_v1) = target_existing.open_read_verified().unwrap();

    // Replace existing file with symlink to outside secret
    fs::remove_file(&existing).unwrap();
    symlink(&secret, &existing).unwrap();

    assert!(target_existing.open_read_verified().is_err());
    assert!(target_existing.open_read_or_list_dir_verified().is_err());
    assert!(
        target_existing
            .open_write_existing_verified(&id_v1)
            .is_err()
    );
    assert_eq!(fs::read(&secret).unwrap(), b"TOPSECRET");
}

#[tokio::test]
async fn edit_two_phase_loop_and_file_replacement_rejection() {
    let root = TempDirGuard::new("edit-2phase");
    let file_path = root.path().join("code.rs");
    fs::write(&file_path, b"fn main() {}\n").unwrap();

    let p = Policy::new(root.path(), Preference::Deny).unwrap();

    // Phase 1: prepare + pre-read
    let target = p.prepare_path(&file_path).unwrap();
    let (mut rf, id1) = target.open_read_verified().unwrap();
    let mut content = String::new();
    rf.read_to_string(&mut content).unwrap();
    drop(rf);
    assert_eq!(content, "fn main() {}\n");

    // Phase 2: approve with diff
    let mut action = action_path(Kind::Edit, &file_path);
    action.display.diff = Some("-fn main() {}\n+fn main() { println!(\"hi\"); }\n".into());
    p.approve_prepared_path(&target, &action).await.unwrap();

    // Happy path: unchanged file passes FileIdentity match
    let mut wf = target.open_write_existing_verified(&id1).unwrap();
    wf.set_len(0).unwrap();
    wf.write_all(b"fn main() { println!(\"hi\"); }\n").unwrap();
    drop(wf);

    // Replacement after pre-read -> identity mismatch rejects overwrite
    let target2 = p.prepare_path(&file_path).unwrap();
    let (_rf2, id2) = target2.open_read_verified().unwrap();
    // Simulate concurrent modification changing size
    fs::write(
        &file_path,
        b"concurrently modified with different length!!!\n",
    )
    .unwrap();
    let err = target2.open_write_existing_verified(&id2).unwrap_err();
    assert!(
        err.is_denied(),
        "identity mismatch must deny write: {err:?}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlinked_cwd_relative_paths_and_parent_escape() {
    use std::os::unix::fs::symlink;

    let phys = TempDirGuard::new("sym-cwd-phys");
    let link_parent = TempDirGuard::new("sym-cwd-link");
    let link = link_parent.path().join("link");
    symlink(phys.path(), &link).unwrap();
    fs::write(phys.path().join("exists.txt"), b"x").unwrap();

    let p = Policy::new(&link, Preference::Ask).unwrap();
    p.check(&action_path(Kind::Write, "notes.md"))
        .await
        .expect("relative write under symlinked cwd allowed");
    p.check(&action_path(Kind::Edit, "exists.txt"))
        .await
        .expect("relative edit under symlinked cwd allowed");

    let err = p
        .check(&action_path(Kind::Write, "../escape.txt"))
        .await
        .unwrap_err();
    assert!(err.is_denied());

    let p_plan = Policy::new(&link, Preference::Ask).unwrap();
    p_plan.set_workflow(Workflow::PlanAnalyze);
    p_plan
        .check(&action_path(Kind::Read, "notes.md"))
        .await
        .expect("plan-analyze relative read under symlinked cwd allowed");
}

#[cfg(unix)]
#[test]
fn directory_replaced_by_outside_symlink_is_blocked_on_list() {
    use std::os::unix::fs::symlink;

    let root = TempDirGuard::new("dir-swap");
    let outside = TempDirGuard::new("dir-swap-out");
    fs::write(outside.path().join("secret.txt"), b"secret").unwrap();

    // Prepare a missing subdirectory path `sub` anchored at `root` (tail = ["sub"]),
    // then implant a symlink `root/sub -> outside` before calling open_read_or_list_dir_verified.
    let p = Policy::new(root.path(), Preference::Deny).unwrap();
    let target = p.prepare_path(root.path().join("sub")).unwrap();
    assert!(target.within_cwd());
    symlink(outside.path(), root.path().join("sub")).unwrap();

    let err = target.open_read_or_list_dir_verified().unwrap_err();
    assert!(
        err.is_denied(),
        "post-prepare symlink replacement for dir list must be denied: {err:?}"
    );

    // Regular file via open_read_or_list_dir_verified returns VerifiedRead::File
    let fpath = root.path().join("plain.txt");
    fs::write(&fpath, b"abc").unwrap();
    let t_file = p.prepare_path(&fpath).unwrap();
    match t_file.open_read_or_list_dir_verified().unwrap() {
        VerifiedRead::File { mut file, identity } => {
            let mut s = String::new();
            file.read_to_string(&mut s).unwrap();
            assert_eq!(s, "abc");
            assert_eq!(identity.size, 3);
        }
        other => panic!("expected File, got {other:?}"),
    }
}

#[tokio::test]
async fn validation_display_utf8_truncation_and_concurrent_policy_updates() {
    let root = TempDirGuard::new("misc-perm");
    let p = Arc::new(Policy::new(root.path(), Preference::Ask).unwrap());
    p.set_approval_callback(Some(RecordingApproval::new(ApprovalDecision::AllowOnce)));

    // Missing display names for memory_remember and skill_install must deny
    assert!(
        p.check(&Action {
            kind: Kind::MemoryRemember,
            path: None,
            command: None,
            read_only: false,
            display: Display::default(),
        })
        .await
        .unwrap_err()
        .is_denied()
    );
    assert!(
        p.check(&Action {
            kind: Kind::SkillInstall,
            path: None,
            command: None,
            read_only: false,
            display: Display::default(),
        })
        .await
        .unwrap_err()
        .is_denied()
    );

    // UTF-8 safe truncation in bash denial message & approval request
    let long_utf8 = "你好世界".repeat(30);
    let act = action_bash(&long_utf8, false);
    let req = act.to_approval_request();
    assert!(req.summary.ends_with('…'));

    // FileIdentity fails closed when modified == None
    let id_none = FileIdentity {
        dev: 1,
        ino: 2,
        size: 3,
        modified: None,
    };
    assert!(!id_none.matches(&id_none));

    // Policy Debug does not panic
    let dbg = format!("{p:?}");
    assert!(dbg.contains("Policy"));

    // Concurrent check + set_pref + set_pre_approved + set_always_allow
    let mut handles = Vec::new();
    for i in 0..32usize {
        let p_c = Arc::clone(&p);
        let root_path = root.path().to_path_buf();
        handles.push(tokio::spawn(async move {
            let _ = p_c.check(&action_bash("echo hi", false)).await;
            let _ = p_c
                .check(&action_path(Kind::Write, root_path.join("w.txt")))
                .await;
            if i % 2 == 0 {
                p_c.set_pref(Preference::Yolo);
                p_c.set_pre_approved(true);
            } else {
                p_c.set_pref(Preference::Ask);
                p_c.set_always_allow(Kind::Edit);
                p_c.set_pre_approved(false);
            }
        }));
    }
    for h in handles {
        h.await.unwrap();
    }
}

#[tokio::test]
async fn approve_prepared_path_uses_prepared_physical_target_and_rejects_reanchor_aba() {
    let cwd1 = TempDirGuard::new("prep-target-cwd1");
    let cwd2 = TempDirGuard::new("prep-target-cwd2");
    let outside = TempDirGuard::new("prep-target-outside");

    let secret = outside.path().join("secret.txt");
    fs::write(&secret, b"top-secret").unwrap();
    let innocent = cwd1.path().join("innocent.txt");
    fs::write(&innocent, b"harmless").unwrap();

    // 1. Mismatched action.path vs PreparedTarget: approval callback, destructive hook,
    //    and auto-deny error MUST all display PreparedTarget::physical(), NOT action.path.
    let cb = RecordingApproval::new(ApprovalDecision::AllowOnce);
    let seen_hook_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let seen_hook_path_c = Arc::clone(&seen_hook_path);

    let p = Policy::new(cwd1.path(), Preference::Ask).unwrap();
    p.set_approval_callback(Some(Arc::clone(&cb) as Arc<dyn ApprovalCallback>));
    p.set_on_destructive(Some(Arc::new(move |act: &Action| {
        *seen_hook_path_c.lock().unwrap() = act.path.clone();
    })));

    let target = p.prepare_path(&secret).unwrap();
    assert!(!target.within_cwd());
    let mismatched_action = action_path(Kind::Write, &innocent);
    p.approve_prepared_path(&target, &mismatched_action)
        .await
        .unwrap();

    let expected_phys = target.physical().to_path_buf();
    let req = cb.last_request().expect("approval callback must be called");
    assert_eq!(
        req.path.as_deref(),
        Some(expected_phys.as_path()),
        "approval callback must receive PreparedTarget::physical(), never caller's mismatched action.path"
    );
    assert!(
        req.summary.contains(&expected_phys.display().to_string())
            && !req.summary.contains("innocent.txt"),
        "approval summary must cite PreparedTarget::physical(), got: {}",
        req.summary
    );
    assert_eq!(
        seen_hook_path.lock().unwrap().as_deref(),
        Some(expected_phys.as_path()),
        "destructive hook must observe PreparedTarget::physical()"
    );

    // Without approval callback, denial message must also cite PreparedTarget::physical().
    let p_deny = Policy::new(cwd1.path(), Preference::Ask).unwrap();
    let target_deny = p_deny.prepare_path(&secret).unwrap();
    let err = p_deny
        .approve_prepared_path(&target_deny, &mismatched_action)
        .await
        .unwrap_err();
    let err_text = err.to_string();
    assert!(
        err_text.contains(&format!("{:?}", target_deny.physical())),
        "denial error must report PreparedTarget::physical(), got: {err_text}"
    );
    assert!(
        !err_text.contains("innocent.txt"),
        "denial error must not display mismatched caller path, got: {err_text}"
    );

    // 2. ABA reanchor (cwd1 -> cwd2 -> cwd1) after prepare_path must fail closed
    //    because cwd_generation is checked under the same read lock as policy snapshot.
    let p_aba = Policy::new(cwd1.path(), Preference::Ask).unwrap();
    let target_in = p_aba.prepare_path(&innocent).unwrap();
    assert!(target_in.within_cwd());
    p_aba.reanchor(cwd2.path()).unwrap();
    p_aba.reanchor(cwd1.path()).unwrap();
    let err_aba = p_aba
        .approve_prepared_path(&target_in, &action_path(Kind::Write, &innocent))
        .await
        .unwrap_err();
    assert!(
        err_aba
            .to_string()
            .contains("working directory changed after prepare_path"),
        "ABA reanchor must fail closed, got: {err_aba}"
    );
}
