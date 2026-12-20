#[path = "support/host.rs"]
mod host;
mod support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use arbitrate_core::paths::{Paths, project_id};
use arbitrate_core::types::{Message, ToolCall};
use arbitrate_state::atomic::unix_now_secs;
use arbitrate_state::session::{Session, Store};
use arbitrate_state::skillmgr::{DraftSidecar, DraftStore};
use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Recorded, Reply},
    snapshot_tree,
};

const MAIN_MODEL: &str = "deepseek-flash";
const DISTILL_MODEL: &str = "deepseek-v4-pro";
const SKILL: &str = "audit-widget-inventory";
const EVIDENCE: &str = "Confirm the widget inventory count matches the shipping manifest.";
const ANSWER: &str = "foreground answer";
const TIMEOUT: Duration = Duration::from_secs(15);

struct Fixture {
    root: TempRoot,
    project: PathBuf,
    paths: Paths,
    sessions: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("skilldistill");
        Self {
            project: root.project_canonical("cwd"),
            paths: Paths::from_root(root.path.join("home")),
            sessions: root.path.join("sessions"),
            root,
        }
    }

    fn command(&self, mock: &MockHttp, flags: &[&str]) -> Command {
        let mut args = vec!["-no-suggest"];
        args.extend_from_slice(flags);
        let mut cmd = host::command(&self.root, mock, &args);
        cmd.env("SEEK_SESSIONS_DIR", &self.sessions)
            .env("DEEPSEEK_API_KEY", "fixture-only-key")
            .env("SEEK_AUTO_DISTILL", "0")
            .env("SEEK_SKILL_DISTILL_MODEL", DISTILL_MODEL);
        cmd
    }

    fn cycle_path(&self) -> PathBuf {
        self.paths
            .project_dir(&self.project)
            .join("skill-distill-state.json")
    }

    fn seed_cycle(&self, previous: i64, count: u32) {
        let path = self.cycle_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            json!({
                "schema_version": 1,
                "last_distill_at": previous,
                "sessions_since_distill": count
            })
            .to_string(),
        )
        .unwrap();
    }

    fn cycle(&self) -> Value {
        serde_json::from_slice(&fs::read(self.cycle_path()).unwrap()).unwrap()
    }

    fn cli_skill(&self, args: &[&str]) -> String {
        let out = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(&self.project)
            .env("SEEK_HOME", self.paths.root())
            .arg("skill")
            .args(args)
            .output()
            .unwrap();
        assert!(out.stderr.is_empty(), "{out:?}");
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn drafts(&self) -> DraftStore {
        DraftStore::new(self.paths.user_skills(), None)
    }
}

struct HostChild(Option<Child>);

impl HostChild {
    fn spawn(mut command: Command, input: Option<&str>) -> Self {
        let mut child = command
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        Self(Some(child))
    }

    fn finished(&mut self) -> bool {
        self.0.as_mut().unwrap().try_wait().unwrap().is_some()
    }

    fn finish(mut self) -> Output {
        wait_until(|| self.finished(), "headless host exit");
        let out = self.0.take().unwrap().wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
        out
    }
}

impl Drop for HostChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wait_until(mut condition: impl FnMut() -> bool, description: &str) {
    let start = Instant::now();
    while !condition() {
        assert!(
            start.elapsed() < TIMEOUT,
            "timed out waiting for {description}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn answer_sse() -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "id": "fixture",
            "model": MAIN_MODEL,
            "choices": [{"index": 0, "delta": {"content": ANSWER}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
        })
    )
}

fn answer() -> Reply {
    Reply::Sse {
        chunks: vec![answer_sse()],
        delay_ms: 0,
    }
}

fn host_stdout(out: &Output) -> &str {
    let stdout = std::str::from_utf8(&out.stdout).unwrap();
    stdout
        .strip_prefix("\nrunning 1 test\n")
        .unwrap_or_else(|| panic!("unexpected host test prefix: {stdout:?}"))
}

fn requests(mock: &MockHttp) -> Vec<Value> {
    mock.requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect()
}

fn assert_foreground_only(mock: &MockHttp, prompt: &str) {
    let requests = requests(mock);
    assert_eq!(requests.len(), 1, "{requests:?}");
    let request = &requests[0];
    assert_eq!(request["stream"], true);
    assert!(
        request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| {
                message["role"] == "user"
                    && message["content"].as_str().is_some_and(|content| {
                        content == prompt
                            || content
                                .strip_prefix(prompt)
                                .is_some_and(|tail| tail.starts_with("\n\n[Workflow:"))
                    })
            }),
        "foreground request did not carry {prompt:?}"
    );
}

#[test]
fn deepseek_routes_count_once_only_when_skill_distillation_is_enabled() {
    for (flags, input, prompt, ndjson) in [
        (&["-p", "literal prompt"][..], None, "literal prompt", false),
        (
            &["-json", "-p", "json prompt"][..],
            None,
            "json prompt",
            true,
        ),
        (&[][..], Some("piped prompt"), "piped prompt", false),
    ] {
        for enabled in [false, true] {
            let fixture = Fixture::new();
            fixture.seed_cycle(0, 1);
            let mock = MockHttp::start(vec![answer()]);
            let mut command = fixture.command(&mock, flags);
            if enabled {
                command.env("SEEK_AUTO_SKILL_DISTILL", "true");
            }
            let output = HostChild::spawn(command, input).finish();
            let stdout = host_stdout(&output);
            if ndjson {
                let rows: Vec<Value> = stdout
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                let types: Vec<_> = rows
                    .iter()
                    .map(|row| row["type"].as_str().unwrap())
                    .collect();
                assert_eq!(
                    types,
                    [
                        "agent_start",
                        "turn_start",
                        "text_delta",
                        "turn_end",
                        "agent_end"
                    ]
                );
                assert_eq!(rows[2]["delta"], ANSWER);
            } else {
                assert_eq!(stdout, format!("{ANSWER}\n"));
            }
            assert_foreground_only(&mock, prompt);
            assert_eq!(
                fixture.cycle()["sessions_since_distill"],
                if enabled { 2 } else { 1 }
            );
            assert_eq!(fixture.cycle()["last_distill_at"], 0);
            assert!(!fixture.paths.user_skill_stats().exists());
            assert!(
                Store::at(&fixture.sessions)
                    .unwrap()
                    .latest_id()
                    .unwrap()
                    .is_some()
            );
        }
    }
}

#[test]
fn resumed_deepseek_counts_once_and_compatible_provider_does_not_count() {
    let fixture = Fixture::new();
    let id = seed_history(
        &fixture.sessions,
        &fixture.project,
        unix_now_secs() - 2,
        "resume history",
        "",
    );
    fixture.seed_cycle(0, 1);
    let mock = MockHttp::start(vec![answer()]);
    let mut command = fixture.command(&mock, &["-resume", &id, "-p", "resume prompt"]);
    command.env("SEEK_AUTO_SKILL_DISTILL", "true");
    let output = HostChild::spawn(command, None).finish();
    assert_eq!(host_stdout(&output), format!("{ANSWER}\n"));
    assert_foreground_only(&mock, "resume prompt");
    assert_eq!(fixture.cycle()["sessions_since_distill"], 2);
    fixture.seed_cycle(0, 7);

    let mock = MockHttp::start(vec![answer()]);
    let url = format!("http://{}/chat", mock.addr);
    let mut command = fixture.command(
        &mock,
        &[
            "-provider",
            "compatible",
            "-base-url",
            &url,
            "-model",
            "local",
            "-p",
            "compatible prompt",
        ],
    );
    command.env("SEEK_AUTO_SKILL_DISTILL", "true");
    let output = HostChild::spawn(command, None).finish();
    assert_eq!(host_stdout(&output), format!("{ANSWER}\n"));
    assert_foreground_only(&mock, "compatible prompt");
    assert_eq!(fixture.cycle()["sessions_since_distill"], 7);
}

fn seed_history(sessions: &Path, project: &Path, at: i64, evidence: &str, parent: &str) -> String {
    let mut session = Session::new_at(
        MAIN_MODEL,
        project.to_str().unwrap(),
        "fixture",
        false,
        false,
        at,
    )
    .unwrap();
    session.parent_id = parent.to_owned();
    for turn in 0..10 {
        session.messages.push(Message {
            role: "user".into(),
            content: format!("{evidence} Checklist step {turn}."),
            ..Default::default()
        });
        if turn < 3 {
            let id = format!("read-{turn}");
            session.messages.push(Message {
                role: "assistant".into(),
                tool_calls: vec![ToolCall {
                    index: None,
                    id: id.clone(),
                    kind: "function".into(),
                    name: "read".into(),
                    arguments: "{}".into(),
                }],
                ..Default::default()
            });
            session.messages.push(Message {
                role: "tool".into(),
                tool_call_id: id,
                content: "inventory report".into(),
                ..Default::default()
            });
        }
        session.messages.push(Message {
            role: "assistant".into(),
            content: format!("Checklist step {turn} verified."),
            ..Default::default()
        });
    }
    let id = session.id.clone();
    Store::at(sessions)
        .unwrap()
        .create_committed_at(session, at)
        .unwrap();
    id
}

#[derive(Clone, Default)]
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn release(&self) {
        let (ready, signal) = &*self.0;
        *ready.lock().unwrap() = true;
        signal.notify_all();
    }

    fn wait(&self) {
        let (ready, signal) = &*self.0;
        // The test driver owns the timeout and releases the gate on unwind.
        let _ready = signal
            .wait_while(ready.lock().unwrap(), |ready| !*ready)
            .unwrap();
    }
}

struct ReleaseOnDrop(Gate);

impl Drop for ReleaseOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

fn reply_json(content: Value) -> Reply {
    Reply::Json {
        status: 200,
        body: json!({
            "id": "fixture",
            "model": DISTILL_MODEL,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": content.to_string()}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 3, "total_tokens": 13}
        })
        .to_string(),
    }
}

fn extraction_reply() -> Reply {
    reply_json(json!([{
        "name": SKILL,
        "description": "Reconcile serialized widget counts against the shipping manifest after a pallet discrepancy.",
        "body": "## Steps\n\n1. Count the serialized widgets.\n2. Compare the count against the shipping manifest.\n\n## Verification\n\nThe totals agree.",
        "evidence": [EVIDENCE]
    }]))
}

fn request_kind(request: &Value) -> &str {
    if request["stream"] == true {
        return "foreground";
    }
    let system = request["messages"][0]["content"].as_str().unwrap();
    let user = request["messages"][1]["content"].as_str().unwrap();
    if user.contains("=== conversation ===\n") {
        "extract"
    } else if system.contains("skill-draft quality filter") {
        "filter"
    } else {
        "unexpected"
    }
}

fn routed_reply(request: &Recorded, main: &Gate, extract: Option<&Gate>) -> Reply {
    let request = serde_json::from_str::<Value>(&request.body).unwrap();
    match request_kind(&request) {
        "foreground" => {
            main.wait();
            answer()
        }
        "extract" => {
            if let Some(gate) = extract {
                gate.wait();
            }
            extraction_reply()
        }
        "filter" => {
            reply_json(json!({"decision": "ACCEPT", "reason": "repeatable inventory audit"}))
        }
        _ => Reply::Json {
            status: 400,
            body: "{}".into(),
        },
    }
}

fn stats(paths: &Paths) -> Vec<Value> {
    match fs::read_to_string(paths.user_skill_stats()) {
        Ok(raw) => raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("could not read telemetry: {error}"),
    }
}

fn seed_legacy(fixture: &Fixture, at: i64) -> [PathBuf; 2] {
    let legacy = [
        fixture.root.path.join("personal/.seek"),
        fixture.project.join(".seek"),
    ];
    for dir in &legacy {
        seed_history(
            &dir.join("sessions"),
            &fixture.project,
            at,
            "legacy only history",
            "",
        );
        let skill = dir.join("skills/legacy-widget-skill/SKILL.md");
        fs::create_dir_all(skill.parent().unwrap()).unwrap();
        fs::write(skill, "---\nname: legacy-widget-skill\ndescription: Legacy only skill\n---\nCheck a legacy widget.\n").unwrap();
    }
    legacy
}

#[test]
fn due_batch_makes_a_hidden_draft_then_strengthens_it_on_independent_recurrence() {
    let mut fixture = Fixture::new();
    let at = unix_now_secs() - 3;
    let legacy = seed_legacy(&fixture, at);
    let legacy_before = legacy.each_ref().map(|root| snapshot_tree(root));
    let mut source_ids = Vec::new();
    let mut markdown = None;
    for (index, verdict) in ["DRAFT", "STRENGTHEN"].into_iter().enumerate() {
        fixture.sessions = fixture.root.path.join(format!("sessions-{index}"));
        let source = seed_history(&fixture.sessions, &fixture.project, at, EVIDENCE, "");
        seed_history(
            &fixture.sessions,
            &fixture.project,
            at + 1,
            "derived only history",
            &source,
        );
        // A new root can enter the batch if the clock ticks between session
        // creation and the start hook. A resumed child is always out of scope.
        let foreground = seed_history(
            &fixture.sessions,
            &fixture.project,
            at + 1,
            "foreground only history",
            &source,
        );
        source_ids.push(source);
        fixture.seed_cycle(if index == 0 { 0 } else { at - 1 }, 7);
        let main = Gate::default();
        let mock = MockHttp::start_with({
            let main = main.clone();
            move |request| routed_reply(request, &main, None)
        });
        let mut command =
            fixture.command(&mock, &["-resume", &foreground, "-p", "inventory prompt"]);
        command
            .env("SEEK_AUTO_SKILL_DISTILL", "1")
            .env("HOME", fixture.root.path.join("personal"))
            .env("USERPROFILE", fixture.root.path.join("personal"));
        let release = ReleaseOnDrop(main.clone());
        let mut child = HostChild::spawn(command, None);
        wait_until(
            || {
                assert!(!child.finished(), "foreground host exited before L4");
                let l4_written =
                    fs::read_to_string(fixture.paths.user_skill_stats()).is_ok_and(|raw| {
                        raw.lines().any(|line| {
                            serde_json::from_str::<Value>(line)
                                .is_ok_and(|row| row["verdict"] == verdict)
                        })
                    });
                l4_written
                    && requests(&mock)
                        .iter()
                        .any(|request| request_kind(request) == "foreground")
            },
            verdict,
        );
        drop(release);
        let output = child.finish();
        assert_eq!(host_stdout(&output), format!("{ANSWER}\n"));
        let batch_requests = requests(&mock);
        assert_eq!(batch_requests.len(), 3, "{batch_requests:?}");
        for kind in ["foreground", "extract", "filter"] {
            let matches: Vec<_> = batch_requests
                .iter()
                .filter(|request| request_kind(request) == kind)
                .collect();
            assert_eq!(matches.len(), 1, "{batch_requests:?}");
            assert_eq!(
                matches[0]["model"],
                if kind == "foreground" {
                    MAIN_MODEL
                } else {
                    DISTILL_MODEL
                }
            );
            let messages = matches[0]["messages"].to_string();
            assert_eq!(
                messages.contains("foreground only history"),
                kind == "foreground"
            );
            for excluded in [
                "legacy-widget-skill",
                "legacy only history",
                "derived only history",
            ] {
                assert!(!messages.contains(excluded), "{messages}");
            }
            assert_eq!(messages.contains(EVIDENCE), kind == "extract");
        }
        let draft = fixture.drafts().read_draft(SKILL).unwrap();
        let side = draft.side.unwrap();
        assert_eq!(side.status, if index == 0 { "weak" } else { "reviewable" });
        assert_eq!(side.recurrence, index as u64 + 1);
        assert_eq!(side.suggested_scope, "project");
        assert_eq!(side.evidence, vec![EVIDENCE; index + 1]);
        assert_eq!(side.filter_trace.len(), index + 1);
        assert!(
            side.filter_trace
                .iter()
                .all(|entry| entry.stage == "L3" && entry.verdict == "ACCEPT")
        );
        let generator = side.generator.unwrap();
        assert_eq!(generator.model, DISTILL_MODEL);
        assert_eq!(generator.prompt_rev, "skill-distill-v1");
        assert_eq!(
            side.sources
                .iter()
                .map(|entry| &entry.session_id)
                .collect::<Vec<_>>(),
            source_ids.iter().collect::<Vec<_>>()
        );
        assert!(
            side.sources
                .iter()
                .all(|entry| entry.project_id == project_id(&fixture.project))
        );
        assert_eq!(fixture.cycle()["sessions_since_distill"], 0);
        assert!(fixture.cycle()["last_distill_at"].as_i64().unwrap() >= at + 1);
        if let Some(first) = markdown.as_ref() {
            assert_eq!(&draft.md, first);
        } else {
            markdown = Some(draft.md);
        }
        let listed: Value =
            serde_json::from_str(&fixture.cli_skill(&["drafts", "--json"])).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), index);
        assert!(
            fixture
                .cli_skill(&["drafts", "show", SKILL])
                .contains("The totals agree.")
        );
        assert!(!fixture.cli_skill(&["list", "--json"]).contains(SKILL));
    }
    let rows = stats(&fixture.paths);
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| row["model"] == DISTILL_MODEL && row["provider"] == "distill-auto")
    );
    let aggregate: Value =
        serde_json::from_str(&fixture.cli_skill(&["stats", "--distill", "--json"])).unwrap();
    assert_eq!(
        aggregate,
        json!({"L0":{"PASS":2},"L3":{"ACCEPT":2},"L4":{"DRAFT":1,"STRENGTHEN":1}})
    );
    let text = fixture.cli_skill(&["stats", "--distill"]);
    for part in ["L0", "PASS", "L3", "ACCEPT", "L4", "DRAFT", "STRENGTHEN"] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(
        legacy.each_ref().map(|root| snapshot_tree(root)),
        legacy_before
    );
}

#[test]
fn foreground_completion_cancels_inflight_extraction() {
    let fixture = Fixture::new();
    seed_history(
        &fixture.sessions,
        &fixture.project,
        unix_now_secs() - 2,
        EVIDENCE,
        "",
    );
    fixture.seed_cycle(0, 7);
    let main = Gate::default();
    let extract = Gate::default();
    let mock = MockHttp::start_with({
        let main = main.clone();
        let extract = extract.clone();
        move |request| routed_reply(request, &main, Some(&extract))
    });
    let mut command = fixture.command(&mock, &["-p", "close first"]);
    command.env("SEEK_AUTO_SKILL_DISTILL", "yes");
    let _main = ReleaseOnDrop(main.clone());
    let _extract = ReleaseOnDrop(extract);
    let child = HostChild::spawn(command, None);
    wait_until(
        || {
            requests(&mock)
                .iter()
                .any(|request| request_kind(request) == "extract")
        },
        "pending extraction",
    );
    main.release();
    let output = child.finish();
    assert_eq!(host_stdout(&output), format!("{ANSWER}\n"));
    let recorded = requests(&mock);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert!(fixture.drafts().list_all_drafts().unwrap().is_empty());
    assert_eq!(fixture.cycle()["sessions_since_distill"], 0);
    assert!(
        stats(&fixture.paths)
            .iter()
            .any(|row| row["stage"] == "L1" && row["verdict"] == "ERROR")
    );
}

#[test]
fn no_save_leaves_missing_and_populated_trees_unchanged_with_skill_distillation_enabled() {
    for populated in [false, true] {
        let fixture = Fixture::new();
        let project_state = fixture.project.join(".arbitrate");
        if populated {
            let at = unix_now_secs() - 5;
            seed_history(&fixture.sessions, &fixture.project, at, EVIDENCE, "");
            fixture.seed_cycle(at - 1, 7);
            fs::create_dir_all(&project_state).unwrap();
            fs::write(project_state.join("probe"), "project fixture").unwrap();
            let store = DraftStore::new(
                fixture.paths.user_skills(),
                Some(Arc::new(|| 1_700_000_000)),
            );
            store.write_draft(
                b"---\nname: expired-skill\ndescription: Old draft to detect unexpected GC\n---\nCheck expiry.\n",
                DraftSidecar {
                    schema_version: 1,
                    created_at: 0,
                    updated_at: 0,
                    status: "weak".into(),
                    recurrence: 1,
                    suggested_scope: "project".into(),
                    sources: vec![],
                    evidence: vec![],
                    filter_trace: vec![],
                    generator: None,
                },
            ).unwrap();
            fs::write(
                fixture.paths.user_skill_stats(),
                format!("{}\n", json!({"schema_version": 1, "skill": "(session)", "ts": at, "stage": "L0", "verdict": "PASS"})),
            ).unwrap();
        }
        let roots = [fixture.paths.root(), &fixture.sessions, &project_state];
        let before = roots.map(snapshot_tree);
        if !populated {
            assert!(before.iter().all(Option::is_none));
        }
        let mock = MockHttp::start(vec![answer()]);
        let mut command = fixture.command(&mock, &["--no-save", "-p", "inspect only"]);
        command.env("SEEK_AUTO_SKILL_DISTILL", "on");
        let out = HostChild::spawn(command, None).finish();
        assert_eq!(host_stdout(&out), format!("{ANSWER}\n"));
        assert_foreground_only(&mock, "inspect only");
        assert_eq!(roots.map(snapshot_tree), before);
    }
}
