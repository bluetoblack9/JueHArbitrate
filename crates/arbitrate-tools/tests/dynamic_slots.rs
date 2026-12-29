use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use arbitrate_core::paths::Paths;
use arbitrate_deepseek::Client;
use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager, GitOutput, GitRunner};
use arbitrate_state::skill::{SkillSet, parse};
use arbitrate_state::skillstats::{StatsWriter, read_stats};
use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::fsobserve::Store;
use arbitrate_tools::permission::{Policy, Preference};
use arbitrate_tools::registry::Registry;
use arbitrate_tools::tools::skill::{Env, Skill};
use arbitrate_tools::tools::{
    BuiltinDependencies, CheckpointSlot, DeepSeekTools, DynamicSessionSlots, MemoryDependencies,
    SessionOptions, SkillSetSlot, apply_tools_whitelist, assemble_session,
    assemble_session_with_slots, bash, edit::EditFile, plan, propose, skillinstall,
    write::WriteFile,
};
use arbitrate_tools::{askuser, bgjob, lspclient};

struct TempFixture(PathBuf);

impl TempFixture {
    fn new(name: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-dynamic-slots-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct DummySink;
impl propose::Sink for DummySink {
    fn approved(&self, _: &[String], _: bool) {}
    fn adjust_requested(&self, _: &str) {}
    fn cancelled(&self) {}
}

fn full_m2_bash_options(checkpoint: Option<Arc<CheckpointManager>>) -> bash::BashOptions {
    bash::BashOptions {
        path_dirs: Vec::new(),
        env_passthrough: Vec::new(),
        env_overrides: Vec::new(),
        sandbox: None,
        shell: bash::Shell::Native,
        command_guard: None,
        checkpoint,
    }
}

fn full_m2_dependencies(
    cwd: &Path,
    checkpoint: Option<Arc<CheckpointManager>>,
) -> BuiltinDependencies {
    let paths = Paths::from_root(cwd.join("config-dir"));
    BuiltinDependencies {
        worktrees: None,
        ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
        proposal_sink: Arc::new(DummySink),
        proposal: propose::Options::default(),
        plan: Arc::new(plan::Plan::new(None)),
        jobs: Arc::new(bgjob::Manager::new()),
        lsp: Arc::new(lspclient::Manager::new(cwd)),
        bash: full_m2_bash_options(checkpoint),
        skills: Arc::new(SkillSet::new()),
        skill_stats: None,
        skill_install: skillinstall::SkillInstallOptions {
            cwd: cwd.into(),
            user_skills_dir: paths.root().join("skills"),
            tarball_fetcher: None,
            git_fetcher: None,
        },
        memory: MemoryDependencies {
            project: None,
            clock: Arc::new(|| 0),
            enqueue: None,
        },
        deepseek: Some(DeepSeekTools {
            client: Arc::new(Client::new("fixture-key".into()).unwrap()),
            cost: None,
            fim_model: String::new(),
            think_settings: Arc::new(Default::default),
        }),
    }
}

fn make_skill_set(entries: &[(&str, &str)]) -> Arc<SkillSet> {
    let mut set = SkillSet::new();
    for (name, body) in entries {
        let raw = format!("---\nname: {name}\ndescription: desc {name}\n---\n{body}");
        set.add(parse(raw.as_bytes(), &format!("test:{name}")).unwrap());
    }
    Arc::new(set)
}

struct SpyGit(AtomicUsize);
impl GitRunner for SpyGit {
    fn run(&self, cwd: &Path, args: &[&str]) -> std::io::Result<GitOutput> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let stdout = match args {
            ["rev-parse", "--is-inside-work-tree"] => "true\n".into(),
            ["rev-parse", "--show-toplevel"] => format!("{}\n", cwd.display()),
            _ => String::new(),
        };
        Ok(GitOutput {
            status: 0,
            stdout,
            stderr: String::new(),
        })
    }
}

fn make_checkpoint_manager(
    root: &Path,
    cwd: &Path,
    session_id: &str,
    clock_ticks: Arc<AtomicUsize>,
    git: Arc<SpyGit>,
) -> Arc<CheckpointManager> {
    Arc::new(CheckpointManager::new(CheckpointConfig {
        root: root.to_owned(),
        session_id: session_id.into(),
        project_abs: cwd.to_owned(),
        cwd: cwd.to_owned(),
        keep_on_exit: true,
        sink: None,
        git: Some(git),
        clock: Some(Arc::new(move || {
            clock_ticks.fetch_add(1, Ordering::Relaxed) as i64 + 1
        })),
    }))
}

#[tokio::test]
async fn m2_struct_literals_and_legacy_constructors_remain_compatible() {
    let fixture = TempFixture::new("m2-compat");
    let cwd = fixture.path();
    let paths = Paths::from_root(cwd.join("data"));
    let deps = full_m2_dependencies(cwd, None);
    let (_source, cancel) = CancelSource::new();
    let session = assemble_session(
        Registry::new(),
        deps,
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    assert!(session.registry().contains("write"));
    assert!(session.registry().contains("edit"));
    assert!(session.registry().contains("bash"));
    assert!(session.registry().contains("Skill"));

    // Legacy constructors still compile and operate identically.
    let store = Arc::new(Store::new());
    let _write = WriteFile::new(Arc::clone(&store), None);
    let _edit = EditFile::new(store, None);
    let _bash = bash::Bash::new(Arc::new(bgjob::Manager::new()), full_m2_bash_options(None));
    let _skill = Skill::new(make_skill_set(&[("one", "body")]));
    let _writer = plan::artifact::Writer::new(&paths, cwd, "legacy-sid", true, Arc::new(|| 1));
    let mut reg = Registry::new();
    reg.register(Arc::new(Skill::new(make_skill_set(&[("one", "body")]))))
        .unwrap();
    apply_tools_whitelist(&mut reg, "Skill").unwrap();
    let _ = session.shutdown().await;
}

#[tokio::test]
async fn dynamic_skill_slot_reflects_replacements_immediately() {
    let fixture = TempFixture::new("skills");
    let cwd = fixture.path();
    let stats_path = cwd.join("stats.jsonl");

    let slot: SkillSetSlot = Arc::new(RwLock::new(make_skill_set(&[("alpha", "alpha body")])));
    let sid = Arc::new(RwLock::new(String::from("sid-1")));
    let sid_reader = Arc::clone(&sid);
    let dynamic_skill = Skill::with_stats_dynamic(
        Arc::clone(&slot),
        Arc::new(StatsWriter::new(stats_path.clone())),
        Arc::new(move || Env {
            ts: 10,
            session_id: sid_reader.read().unwrap().clone(),
            project_id: "proj".into(),
            model: "model".into(),
            provider: "provider".into(),
        }),
    );

    let mut reg = Registry::new();
    reg.register(Arc::new(dynamic_skill)).unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(cwd, Preference::Deny).unwrap()));

    let out = reg
        .dispatch(&ctx, "Skill", r#"{"name":"alpha"}"#)
        .await
        .unwrap();
    assert!(out.ends_with("alpha body"));
    assert!(
        reg.dispatch(&ctx, "Skill", r#"{"name":"beta"}"#)
            .await
            .is_err()
    );

    // Swap SkillSet in slot: remove alpha, add beta.
    *slot.write().unwrap() = make_skill_set(&[("beta", "beta body")]);
    *sid.write().unwrap() = "sid-2".into();

    let out = reg
        .dispatch(&ctx, "Skill", r#"{"name":"beta"}"#)
        .await
        .unwrap();
    assert!(out.ends_with("beta body"));
    let err = reg
        .dispatch(&ctx, "Skill", r#"{"name":"alpha"}"#)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Available: beta"), "{err}");

    let entries = read_stats(&stats_path).unwrap().entries;
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].skill, "alpha");
    assert_eq!(entries[0].session_id, "sid-1");
    assert_eq!(entries[1].skill, "beta");
    assert_eq!(entries[1].session_id, "sid-2");

    // Also verify Skill::new_dynamic and assemble_session_with_slots wiring.
    let mut deps = full_m2_dependencies(cwd, None);
    deps.skills = make_skill_set(&[("stale", "stale body")]);
    let (_source, cancel) = CancelSource::new();
    let session = assemble_session_with_slots(
        Registry::new(),
        deps,
        DynamicSessionSlots {
            checkpoint: None,
            skills: Some(Arc::clone(&slot)),
            ..Default::default()
        },
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    assert!(
        session
            .registry()
            .dispatch(&ctx, "Skill", r#"{"name":"beta"}"#)
            .await
            .unwrap()
            .ends_with("beta body")
    );
    assert!(
        session
            .registry()
            .dispatch(&ctx, "Skill", r#"{"name":"stale"}"#)
            .await
            .is_err()
    );
    *slot.write().unwrap() = make_skill_set(&[("gamma", "gamma body")]);
    assert!(
        session
            .registry()
            .dispatch(&ctx, "Skill", r#"{"name":"gamma"}"#)
            .await
            .unwrap()
            .ends_with("gamma body")
    );
    let _ = session.shutdown().await;
}

#[test]
fn plan_artifact_writer_with_session_id_source_updates_frontmatter() {
    let fixture = TempFixture::new("plan-writer");
    let cwd = fixture.path();
    let paths = Paths::from_root(cwd.join("data"));
    let active_sid = Arc::new(RwLock::new(String::from("20261217-000001-sessionA")));
    let sid_reader = Arc::clone(&active_sid);
    let writer = plan::artifact::Writer::with_session_id_source(
        &paths,
        cwd,
        Arc::new(move || sid_reader.read().unwrap().clone()),
        true,
        Arc::new(|| 12345),
    );

    let first_path = writer
        .write("First dynamic plan", &["Step 1".into()], "Initial", None)
        .unwrap()
        .unwrap();
    let first_content = fs::read_to_string(&first_path).unwrap();
    assert!(
        first_content.contains("session_id: \"20261217-000001-sessionA\""),
        "{first_content}"
    );

    *active_sid.write().unwrap() = String::from("20261217-000002-sessionB");
    let second_path = writer
        .write("Second dynamic plan", &["Step 2".into()], "Switched", None)
        .unwrap()
        .unwrap();
    let second_content = fs::read_to_string(&second_path).unwrap();
    assert!(
        second_content.contains("session_id: \"20261217-000002-sessionB\""),
        "{second_content}"
    );
}

#[tokio::test]
async fn dynamic_checkpoint_slot_switches_managers_and_never_falls_back_on_none() {
    let fixture = TempFixture::new("checkpoint-slot");
    let cwd = fixture.path();

    let ticks1 = Arc::new(AtomicUsize::new(0));
    let ticks2 = Arc::new(AtomicUsize::new(0));
    let git1 = Arc::new(SpyGit(AtomicUsize::new(0)));
    let git2 = Arc::new(SpyGit(AtomicUsize::new(0)));
    let mgr1 = make_checkpoint_manager(
        &cwd.join("state1"),
        cwd,
        "20261217-000001-aaaaaaaaaaaaaaaa",
        Arc::clone(&ticks1),
        Arc::clone(&git1),
    );
    let mgr2 = make_checkpoint_manager(
        &cwd.join("state2"),
        cwd,
        "20261217-000002-bbbbbbbbbbbbbbbb",
        Arc::clone(&ticks2),
        Arc::clone(&git2),
    );

    // Seed old manager in deps.bash.checkpoint as well to ensure None does NOT fall back to it.
    let deps = full_m2_dependencies(cwd, Some(Arc::clone(&mgr1)));
    let slot: CheckpointSlot = Arc::new(RwLock::new(Some(Arc::clone(&mgr1))));
    let (_source, cancel) = CancelSource::new();
    let session = assemble_session_with_slots(
        Registry::new(),
        deps,
        DynamicSessionSlots {
            checkpoint: Some(Arc::clone(&slot)),
            skills: None,
            ..Default::default()
        },
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();

    let ctx = ExecContext::new(Arc::new(Policy::new(cwd, Preference::Yolo).unwrap()));

    // Phase 1: mgr1 active
    session
        .registry()
        .dispatch(&ctx, "write", r#"{"path":"a.txt","content":"v1"}"#)
        .await
        .unwrap();
    session
        .registry()
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"a.txt","old_string":"v1","new_string":"v2"}"#,
        )
        .await
        .unwrap();
    let git1_before_bash = git1.0.load(Ordering::Relaxed);
    session
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo one > b.txt"}"#)
        .await
        .unwrap();
    assert_eq!(mgr1.file_events().unwrap().len(), 2);
    assert_eq!(mgr2.file_events().unwrap().len(), 0);
    let git1_after_p1 = git1.0.load(Ordering::Relaxed);
    assert!(
        git1_after_p1 > git1_before_bash,
        "expected bash git checkpoint on mgr1"
    );
    let mgr1_ticks_after_p1 = ticks1.load(Ordering::Relaxed);
    assert!(mgr1_ticks_after_p1 >= 2);
    assert_eq!(ticks2.load(Ordering::Relaxed), 0);
    assert_eq!(git2.0.load(Ordering::Relaxed), 0);

    // Phase 2: swap slot to mgr2
    *slot.write().unwrap() = Some(Arc::clone(&mgr2));
    session
        .registry()
        .dispatch(&ctx, "write", r#"{"path":"c.txt","content":"u1"}"#)
        .await
        .unwrap();
    session
        .registry()
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"c.txt","old_string":"u1","new_string":"u2"}"#,
        )
        .await
        .unwrap();
    let git2_before_bash = git2.0.load(Ordering::Relaxed);
    session
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo two > d.txt"}"#)
        .await
        .unwrap();
    assert_eq!(mgr1.file_events().unwrap().len(), 2);
    assert_eq!(mgr2.file_events().unwrap().len(), 2);
    assert_eq!(ticks1.load(Ordering::Relaxed), mgr1_ticks_after_p1);
    assert_eq!(git1.0.load(Ordering::Relaxed), git1_after_p1);
    let git2_after_p2 = git2.0.load(Ordering::Relaxed);
    assert!(
        git2_after_p2 > git2_before_bash,
        "expected bash git checkpoint on mgr2"
    );
    let mgr2_ticks_after_p2 = ticks2.load(Ordering::Relaxed);
    assert!(mgr2_ticks_after_p2 >= 2);

    // Phase 3: clear slot to None -> must NOT fall back to mgr1 or mgr2
    *slot.write().unwrap() = None;
    session
        .registry()
        .dispatch(&ctx, "write", r#"{"path":"e.txt","content":"w1"}"#)
        .await
        .unwrap();
    session
        .registry()
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"e.txt","old_string":"w1","new_string":"w2"}"#,
        )
        .await
        .unwrap();
    session
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo three > f.txt"}"#)
        .await
        .unwrap();
    assert_eq!(mgr1.file_events().unwrap().len(), 2);
    assert_eq!(mgr2.file_events().unwrap().len(), 2);
    assert_eq!(ticks1.load(Ordering::Relaxed), mgr1_ticks_after_p1);
    assert_eq!(ticks2.load(Ordering::Relaxed), mgr2_ticks_after_p2);
    assert_eq!(git1.0.load(Ordering::Relaxed), git1_after_p1);
    assert_eq!(git2.0.load(Ordering::Relaxed), git2_after_p2);

    let _ = session.shutdown().await;
}

#[tokio::test]
async fn no_save_ignores_dynamic_checkpoint_slot() {
    let fixture = TempFixture::new("no-save-slot");
    let cwd = fixture.path();
    let ticks = Arc::new(AtomicUsize::new(0));
    let git = Arc::new(SpyGit(AtomicUsize::new(0)));
    let state_dir = cwd.join("state");
    let mgr = make_checkpoint_manager(
        &state_dir,
        cwd,
        "20261217-000003-cccccccccccccccc",
        Arc::clone(&ticks),
        Arc::clone(&git),
    );
    let slot: CheckpointSlot = Arc::new(RwLock::new(Some(Arc::clone(&mgr))));
    let deps = full_m2_dependencies(cwd, Some(Arc::clone(&mgr)));
    let (_source, cancel) = CancelSource::new();
    let session = assemble_session_with_slots(
        Registry::new(),
        deps,
        DynamicSessionSlots {
            checkpoint: Some(slot),
            skills: None,
            ..Default::default()
        },
        SessionOptions {
            save: false,
            ..SessionOptions::default()
        },
        None,
        &cancel,
    )
    .await
    .unwrap();

    let ctx = ExecContext::new(Arc::new(Policy::new(cwd, Preference::Yolo).unwrap()));
    session
        .registry()
        .dispatch(&ctx, "write", r#"{"path":"x.txt","content":"v1"}"#)
        .await
        .unwrap();
    session
        .registry()
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"x.txt","old_string":"v1","new_string":"v2"}"#,
        )
        .await
        .unwrap();
    session
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo ok > y.txt"}"#)
        .await
        .unwrap();

    assert_eq!(ticks.load(Ordering::Relaxed), 0);
    assert!(!state_dir.exists());
    let _ = session.shutdown().await;
}

#[tokio::test]
async fn child_wakeup_requires_an_authorized_parent_and_template_intersection() {
    use arbitrate_tools::routines::store::Store as RoutineStore;
    use arbitrate_tools::tools::assemble_child;

    let fixture = TempFixture::new("child-wakeup");
    let cwd = fixture.path();
    let jobs = Arc::new(RoutineStore::new(cwd.join("cron/jobs.jsonl")));
    let (_source, cancel) = CancelSource::new();
    for (parent_whitelist, template, child_save, included) in [
        ("schedule_wakeup", vec!["schedule_wakeup"], true, true),
        ("schedule_wakeup", vec!["read"], true, false),
        ("read", vec!["schedule_wakeup"], true, false),
        ("schedule_wakeup", vec!["schedule_wakeup"], false, false),
    ] {
        let parent = assemble_session_with_slots(
            Registry::new(),
            full_m2_dependencies(cwd, None),
            DynamicSessionSlots {
                wakeup: Some(jobs.clone()),
                ..Default::default()
            },
            SessionOptions {
                whitelist: parent_whitelist,
                ..Default::default()
            },
            None,
            &cancel,
        )
        .await
        .unwrap();
        let allowed = template.into_iter().map(str::to_owned).collect::<Vec<_>>();
        let child = assemble_child(
            &parent,
            &allowed,
            full_m2_dependencies(cwd, None),
            SessionOptions {
                save: child_save,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(child.registry().contains("schedule_wakeup"), included);
        if included {
            let policy = Arc::new(Policy::new(cwd, Preference::Yolo).unwrap());
            policy.set_workflow(arbitrate_tools::permission::Workflow::PlanAnalyze);
            let result = child
                .registry()
                .dispatch(
                    &ExecContext::with_cancel(policy, cancel.clone()),
                    "schedule_wakeup",
                    r#"{"delay_seconds":60,"prompt":"fixture"}"#,
                )
                .await;
            assert!(
                matches!(
                    result,
                    Err(arbitrate_tools::registry::ToolError::PermissionDenied(_))
                ),
                "{result:?}"
            );
        }
        child.shutdown().await;
        parent.shutdown().await;
    }
    assert!(!jobs.path().exists());
}
