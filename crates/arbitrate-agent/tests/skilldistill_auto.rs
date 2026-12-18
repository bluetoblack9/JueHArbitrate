use std::collections::VecDeque;
use std::fs;
use std::future::pending;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use arbitrate_agent::distill::{ChatClient, ChatFuture};
use arbitrate_agent::hooks::{Observer, SessionStartEvent};
use arbitrate_agent::skilldistill::{AutoHook, AutoOptions, Distiller, SessionReader};
use arbitrate_core::paths::project_id;
use arbitrate_core::types::{ChatResponse, Choice, Message, ToolCall};
use arbitrate_deepseek::wire::ChatRequest;
use arbitrate_state::session::{Session, SessionError, SessionInfo, Store, generate_id};
use arbitrate_state::skill::{self, LoadOptions, SkillSet};
use arbitrate_state::skill_distill_state::SkillDistillState;
use arbitrate_state::skillmgr::{DraftSidecar, DraftStore};
use arbitrate_state::skillstats::{
    StatsEntry, StatsWriter, aggregate_calls, aggregate_funnel, idle_skills, read_stats,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

const NOW: i64 = 1_800_000_000;
const TTL: i64 = 14 * 24 * 60 * 60;
const EVIDENCE: &str = "Release the old handler before installing its replacement.";
const DESC: &str = "Repair a stale modal event handler after repeated open and close cycles.";
const ACCEPT: &str = r#"{"decision":"ACCEPT","reason":"independent procedure"}"#;
const REJECT: &str = r#"{"decision":"REJECT"}"#;

fn message(role: &str, content: impl Into<String>) -> Message {
    Message {
        role: role.into(),
        content: content.into(),
        ..Message::default()
    }
}

fn procedural(label: &str) -> Vec<Message> {
    let mut history = vec![message("user", format!("{label}: {EVIDENCE}"))];
    for n in 0..9 {
        let mut step = message("assistant", format!("Verify step {n}."));
        if n < 3 {
            let id = format!("call-{n}");
            step.tool_calls.push(ToolCall {
                id: id.clone(),
                name: "inspect".into(),
                arguments: "{}".into(),
                ..ToolCall::default()
            });
            history.push(step);
            history.push(Message {
                tool_call_id: id,
                ..message("tool", "verified")
            });
        } else {
            history.push(step);
            history.push(message("user", "Continue."));
        }
    }
    history.push(message("assistant", "Done."));
    history
}

fn candidate(name: &str, description: &str, evidence: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "body": "## Steps\nRelease the old handler and verify the replacement.",
        "evidence": [evidence],
    })
}

fn one_candidate() -> String {
    json!([candidate("repair-modal", DESC, EVIDENCE)]).to_string()
}

enum Reply {
    Text(String),
    Error,
    Stall(Arc<Notify>),
}

impl From<&str> for Reply {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}

#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl Script {
    fn queue(&self, replies: impl IntoIterator<Item = Reply>) {
        self.replies.lock().unwrap().extend(replies);
    }

    fn request_bodies(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.messages[1].content.clone())
            .collect()
    }
}

impl ChatClient for Script {
    fn chat<'a>(&'a self, request: &'a ChatRequest) -> ChatFuture<'a> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.clone());
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected model request");
            match reply {
                Reply::Text(text) => Ok(ChatResponse {
                    choices: vec![Choice {
                        message: message("assistant", text),
                        ..Choice::default()
                    }],
                    ..ChatResponse::default()
                }),
                Reply::Error => Err(io::Error::other("model unavailable").into()),
                Reply::Stall(entered) => {
                    entered.notify_one();
                    pending().await
                }
            }
        })
    }
}

struct Fixture {
    root: PathBuf,
    cwd: PathBuf,
    store: Store,
    drafts: Arc<DraftStore>,
    stats: PathBuf,
    clock: Arc<AtomicI64>,
    chat: Arc<Script>,
    skills: Arc<RwLock<Arc<SkillSet>>>,
    enabled: Arc<AtomicBool>,
    warnings: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(generate_id().unwrap());
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let cwd = root.join("project");
        fs::create_dir(&cwd).unwrap();
        let clock = Arc::new(AtomicI64::new(NOW));
        let time = clock.clone();
        let drafts = Arc::new(DraftStore::new(
            root.join("skills"),
            Some(Arc::new(move || time.load(Ordering::SeqCst))),
        ));
        Self {
            store: Store::at(root.join("sessions")).unwrap(),
            stats: root.join("skills/.stats.jsonl"),
            root,
            cwd,
            drafts,
            clock,
            chat: Arc::default(),
            skills: Arc::default(),
            enabled: Arc::new(AtomicBool::new(true)),
            warnings: Arc::default(),
        }
    }

    fn cycle_dir(&self) -> PathBuf {
        self.root.join("cycle")
    }

    fn arm(&self, prev: i64) {
        SkillDistillState {
            last_distill_at: prev,
            sessions_since_distill: 7,
            ..SkillDistillState::default()
        }
        .save(&self.cycle_dir())
        .unwrap();
    }

    fn hook(&self) -> AutoHook {
        self.hook_with(Arc::new(self.store.clone()), &self.cwd, &self.stats)
    }

    fn hook_with(
        &self,
        sessions: Arc<dyn SessionReader>,
        cwd: &std::path::Path,
        stats: &std::path::Path,
    ) -> AutoHook {
        let time = self.clock.clone();
        let enabled = self.enabled.clone();
        AutoHook::new(AutoOptions {
            project_id: project_id(cwd),
            project_dir: self.cycle_dir(),
            distiller: Arc::new(Distiller::new(self.chat.clone())),
            sessions,
            drafts: self.drafts.clone(),
            stats: Some(Arc::new(StatsWriter::new(stats.to_path_buf()))),
            skills: self.skills.clone(),
            memory: None,
            clock: Arc::new(move || time.load(Ordering::SeqCst)),
            enabled: Arc::new(move || enabled.load(Ordering::SeqCst)),
            warnings: self.warnings.clone(),
        })
    }

    fn save_session(&self, cwd: &str, parent: &str, updated: i64, history: Vec<Message>) -> String {
        let mut session =
            Session::new_at("deepseek-flash", cwd, "", false, false, updated).unwrap();
        session.parent_id = parent.into();
        session.messages = history;
        let id = session.id.clone();
        self.store.create_committed_at(session, updated).unwrap();
        id
    }

    fn save(&self, updated: i64, history: Vec<Message>) -> String {
        self.save_session(self.cwd.to_str().unwrap(), "", updated, history)
    }

    fn entries(&self) -> Vec<StatsEntry> {
        let report = read_stats(&self.stats).unwrap();
        assert_eq!(report.corrupt_lines, 0);
        report.entries
    }

    fn draft(&self, name: &str) -> DraftSidecar {
        self.drafts.read_draft(name).unwrap().side.unwrap()
    }

    fn seed_draft(&self, name: &str, description: &str, timestamp: i64) {
        let md =
            format!("---\nname: {name}\ndescription: {description}\n---\nOriginal procedure.\n");
        self.drafts
            .write_draft(
                md.as_bytes(),
                DraftSidecar {
                    schema_version: 1,
                    created_at: timestamp,
                    updated_at: timestamp,
                    status: "weak".into(),
                    recurrence: 1,
                    suggested_scope: "project".into(),
                    sources: vec![],
                    evidence: vec![],
                    filter_trace: vec![],
                    generator: None,
                },
            )
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn start(hook: &AutoHook) {
    start_with_cancel(hook, None).await;
}

async fn start_with_cancel(
    hook: &AutoHook,
    cancel: Option<&arbitrate_tools::cancel::CancelSignal>,
) {
    hook.observe(
        &SessionStartEvent {
            id: "foreground".into(),
            model: "deepseek-flash".into(),
            cwd: PathBuf::new(),
            resumed: false,
        },
        cancel,
    )
    .await;
}

async fn finish(hook: &AutoHook) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while hook.is_running().await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("batch did not finish");
}

async fn batch(hook: &AutoHook) {
    start(hook).await;
    finish(hook).await;
}

fn funnel(rows: &[(&str, &str, u64)]) -> arbitrate_state::skillstats::FunnelAgg {
    let mut counts = arbitrate_state::skillstats::FunnelAgg::new();
    for &(stage, verdict, count) in rows {
        counts
            .entry(stage.into())
            .or_default()
            .insert(verdict.into(), count);
    }
    counts
}

fn install_fixture(f: &Fixture, name: &str, description: &str, body: &str) {
    let md = format!("---\nname: {name}\ndescription: {description}\n---\n{body}\n");
    let installed = skill::parse(md.as_bytes(), "fixture").unwrap();
    let mut set = f.skills.write().unwrap();
    Arc::get_mut(&mut set).unwrap().add(installed);
}

#[path = "skilldistill_auto/deadlines.rs"]
mod deadlines;
#[path = "skilldistill_auto/drafts.rs"]
mod drafts;
#[path = "skilldistill_auto/telemetry.rs"]
mod telemetry;
#[path = "skilldistill_auto/window.rs"]
mod window;

#[path = "skilldistill_auto/cadence.rs"]
mod cadence;
