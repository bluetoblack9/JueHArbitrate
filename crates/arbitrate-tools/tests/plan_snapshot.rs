use std::fs;
use std::sync::Arc;

use arbitrate_core::{
    paths::Paths,
    types::{Message, ToolCall},
};
use arbitrate_tools::{
    askuser::{AskAnswer, AskQuestion, AskUserCallback, Mode, Policy as AskPolicy},
    callbacks::AskUserFuture,
    cancel::ExecContext,
    permission::{Policy, Preference, Workflow},
    registry::Registry,
    tools::{
        plan::{
            Plan, RecoveryDecision, Status, artifact::Writer, reconstruct_workflow,
            repair_final_plan_batch,
        },
        propose::{Options, Propose, Sink},
    },
};

struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-plan-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn batch(calls: &[(&str, &str, &str)]) -> Message {
    Message {
        role: "assistant".into(),
        tool_calls: calls
            .iter()
            .map(|(id, name, args)| ToolCall {
                id: (*id).into(),
                name: (*name).into(),
                arguments: (*args).into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn result(id: &str, name: &str, content: &str) -> Message {
    Message {
        role: "tool".into(),
        tool_call_id: id.into(),
        name: name.into(),
        content: content.into(),
        ..Default::default()
    }
}

const ORIGINAL: &str = r#"{"problem":"Prepare","steps":["original"]}"#;

#[test]
fn pairs_results_only_within_their_assistant_batch() {
    let messages = [
        batch(&[("x", "propose", ORIGINAL)]),
        result("x", "propose", "[plan: approved]"),
        batch(&[("x", "plan", r#"{"action":"start","index":1}"#)]),
        result("x", "propose", "[plan: cancelled]"),
        result("x", "plan", "[plan: step 1 started] original"),
        result("x", "plan", "[plan: step 1 skipped]"),
        batch(&[("y", "propose", ORIGINAL), ("y", "propose", ORIGINAL)]),
        result("y", "propose", "[plan: cancelled]"),
        batch(&[("z", "plan", r#"{"action":"skip","index":1}"#)]),
        result("z", "plan", "[plan: step 1 started]"),
    ];
    let resumed = reconstruct_workflow(&messages);
    assert_eq!(resumed.decision, RecoveryDecision::Execute);
    assert_eq!(resumed.active, Some(0));
    assert_eq!(resumed.steps[0].status, Status::InProgress);
}

#[test]
fn keeps_paired_decisions_in_a_partial_batch() {
    for (decision, expected, len) in [
        ("[plan: cancelled]", RecoveryDecision::Exit, 0),
        ("[plan: adjust requested]", RecoveryDecision::Analyze, 1),
        (
            "[plan: approved]\n[plan: replay v2] {}",
            RecoveryDecision::Analyze,
            0,
        ),
        ("[plan: approved]", RecoveryDecision::Execute, 1),
    ] {
        let messages = [
            batch(&[("initial", "propose", ORIGINAL)]),
            result("initial", "propose", "[plan: approved]"),
            batch(&[
                ("proposal", "propose", ORIGINAL),
                ("incomplete", "read", "{}"),
            ]),
            result("proposal", "propose", decision),
        ];
        let resumed = reconstruct_workflow(&messages);
        assert_eq!(resumed.decision, expected);
        assert_eq!(resumed.steps.len(), len);
        assert_eq!(resumed.active, None);
    }
}

#[test]
fn honors_later_cancel_or_adjust() {
    for (marker, decision) in [
        ("[plan: cancelled]", RecoveryDecision::Exit),
        ("[plan: adjust requested]", RecoveryDecision::Analyze),
    ] {
        let mut messages = vec![
            batch(&[("proposal", "propose", ORIGINAL)]),
            result("proposal", "propose", marker),
        ];
        assert_eq!(reconstruct_workflow(&messages).decision, decision);
        messages.extend([
            batch(&[("proposal", "propose", ORIGINAL)]),
            result("proposal", "propose", "[plan: approved]"),
        ]);
        assert_eq!(
            reconstruct_workflow(&messages).decision,
            RecoveryDecision::Execute
        );
    }
    assert_eq!(
        reconstruct_workflow(&[]).decision,
        RecoveryDecision::Unrecorded
    );
}

struct Approve;
impl AskUserCallback for Approve {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async {
            Ok(vec![AskAnswer {
                chosen_ids: vec!["approve".into()],
                free_text: String::new(),
                cancelled: false,
            }])
        })
    }
}

struct Apply(Arc<Plan>, Arc<Policy>);
impl Sink for Apply {
    fn approved(&self, steps: &[String], _: bool) {
        self.0.seed(steps);
        self.1.set_workflow(Workflow::PlanExecute);
    }
    fn adjust_requested(&self, _: &str) {
        panic!("expected an approval");
    }
    fn cancelled(&self) {
        panic!("expected an approval");
    }
}

#[tokio::test]
async fn reconstruction_ignores_markdown_changes() {
    let temp = TempDir::new();
    let cwd = temp.path().to_path_buf();
    let paths = Paths::from_root(cwd.join("data"));
    let plan = Arc::new(Plan::new(None));
    let policy = Arc::new(Policy::new(&cwd, Preference::Yolo).unwrap());
    policy.set_workflow(Workflow::PlanAnalyze);
    let picker = Arc::new(AskPolicy::new(Mode::Ask));
    picker.set_batch_callback(Some(Arc::new(Approve)));
    let mut registry = Registry::new();
    let options = Options {
        artifact_writer: Some(Writer::new(&paths, &cwd, "session", true, Arc::new(|| 42))),
        ..Options::default()
    };
    registry
        .register(Arc::new(Propose::new(
            picker,
            Arc::new(Apply(plan.clone(), policy.clone())),
            options,
        )))
        .unwrap();
    registry.register(plan.clone()).unwrap();
    let ctx = ExecContext::new(policy);
    let approved = registry
        .dispatch(
            &ctx,
            "propose",
            r#"{"problem":"Actual proposal","steps":["update","test"]}"#,
        )
        .await
        .unwrap();
    let step = registry
        .dispatch(&ctx, "plan", r#"{"action":"start","index":2}"#)
        .await
        .unwrap();
    let messages = [
        batch(&[("proposal", "propose", ORIGINAL)]),
        result("proposal", "propose", &approved),
        batch(&[("step", "plan", r#"{"action":"skip","index":1}"#)]),
        result("step", "plan", &step),
    ];
    let artifact = paths.project_plans(&cwd).join("actual-proposal.md");
    assert!(artifact.is_file());
    fs::write(&artifact, "unrelated").unwrap();
    let recovered = reconstruct_workflow(&messages);
    fs::remove_file(&artifact).unwrap();
    assert_eq!(recovered, reconstruct_workflow(&messages));
    assert_eq!((recovered.steps, recovered.active), plan.snapshot());
    assert_eq!(plan.snapshot().1, Some(1));
}

#[test]
fn writes_frontmatter_and_reserves_unique_slug() {
    let temp = TempDir::new();
    let paths = Paths::from_root(temp.path().join("data"));
    let writer = Arc::new(Writer::new(
        &paths,
        temp.path(),
        "one\"\ntwo",
        true,
        Arc::new(|| 42),
    ));
    let jobs = (0..4)
        .map(|_| {
            let writer = writer.clone();
            std::thread::spawn(move || {
                writer
                    .write(
                        "Refactor the Auth Middleware",
                        &["Replace it".into()],
                        "Reduce duplication",
                        None,
                    )
                    .unwrap()
                    .unwrap()
            })
        })
        .collect::<Vec<_>>();
    let mut files = jobs
        .into_iter()
        .map(|job| job.join().unwrap())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(
        files
            .iter()
            .map(|path| path.file_name().unwrap().to_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "refactor-auth-middleware-2.md",
            "refactor-auth-middleware-3.md",
            "refactor-auth-middleware-4.md",
            "refactor-auth-middleware.md"
        ]
    );
    for path in files {
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("---\nschema_version: 1\nsession_id: \"one\\\"\\ntwo\"\ncreated_at: 42\nsource: \"propose\"\n---\n"), "{text}");
        assert!(text.contains("1. Replace it\n"));
        assert!(text.contains("## Why now\n\nReduce duplication"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
    assert_eq!(
        fs::read_dir(paths.project_plans(temp.path()))
            .unwrap()
            .count(),
        4
    );
}

#[test]
fn publish_failure_preserves_existing_plan() {
    let temp = TempDir::new();
    let paths = Paths::from_root(temp.path().join("data"));
    let directory = paths.project_plans(temp.path());
    fs::create_dir_all(&directory).unwrap();
    for n in 1..100 {
        let name = if n == 1 {
            "plan.md".into()
        } else {
            format!("plan-{n}.md")
        };
        fs::write(directory.join(name), "existing").unwrap();
    }
    let writer = Writer::new(&paths, temp.path(), "session", true, Arc::new(|| 42));
    assert!(writer.write("是", &["Step".into()], "", None).is_err());
    assert_eq!(
        fs::read_to_string(directory.join("plan.md")).unwrap(),
        "existing"
    );
    assert_eq!(fs::read_dir(directory).unwrap().count(), 99);
}

#[test]
fn no_save_leaves_plans_directory_absent() {
    let temp = TempDir::new();
    let paths = Paths::from_root(temp.path().join("data"));
    let writer = Writer::new(
        &paths,
        temp.path(),
        "session",
        false,
        Arc::new(|| panic!("called clock")),
    );
    assert_eq!(
        writer.write("Example", &["Step".into()], "", None).unwrap(),
        None
    );
    assert!(!paths.root().exists());
}

#[test]
fn repair_final_plan_batch_preserves_valid_pairs_and_keeps_ambiguous_ids_unresolved() {
    // Non-plan trailing batch returns false without mutating.
    let mut non_plan = vec![batch(&[("c1", "read", "{}")])];
    assert!(!repair_final_plan_batch(&mut non_plan));
    assert_eq!(non_plan.len(), 1);

    // Malformed approval (corrupt propose arguments) paired with valid ID is retained, orphan dropped.
    let mut malformed = vec![
        batch(&[("p1", "propose", "{not-json"), ("orphan", "read", "{}")]),
        result("p1", "propose", "[plan: approved]"),
    ];
    assert!(repair_final_plan_batch(&mut malformed));
    assert_eq!(malformed.len(), 2);
    assert_eq!(malformed[0].tool_calls.len(), 1);
    assert_eq!(malformed[0].tool_calls[0].id, "p1");
    assert_eq!(
        reconstruct_workflow(&malformed).decision,
        RecoveryDecision::Analyze
    );

    // Ambiguous duplicate IDs alone return false and must NOT become a valid approval.
    let mut ambiguous = vec![
        batch(&[
            ("dup", "propose", ORIGINAL),
            ("dup", "propose", ORIGINAL),
            ("orphan", "read", "{}"),
        ]),
        result("dup", "propose", "[plan: approved]\n1. one"),
    ];
    assert!(!repair_final_plan_batch(&mut ambiguous));
    assert_eq!(
        reconstruct_workflow(&ambiguous).decision,
        RecoveryDecision::Unrecorded,
        "duplicate IDs must not become a valid approval after repair"
    );

    // When a valid plan pair coexists with duplicate IDs, only the unique valid pair survives.
    let mut mixed = vec![
        batch(&[
            ("ok", "propose", ORIGINAL),
            ("dup", "propose", ORIGINAL),
            ("dup", "propose", ORIGINAL),
        ]),
        result("ok", "propose", "[plan: approved]"),
        result("dup", "propose", "[plan: cancelled]"),
    ];
    assert!(repair_final_plan_batch(&mut mixed));
    assert_eq!(mixed.len(), 2);
    assert_eq!(mixed[0].tool_calls.len(), 1);
    assert_eq!(mixed[0].tool_calls[0].id, "ok");
    assert_eq!(
        reconstruct_workflow(&mixed).decision,
        RecoveryDecision::Execute
    );
}
