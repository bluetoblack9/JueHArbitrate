mod memory_support;
mod support;
#[path = "support/tools.rs"]
mod tool_support;

use std::fs;
use std::num::NonZeroUsize;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use arbitrate_agent::distill::{ChatClient, ChatFuture, Distiller};
use arbitrate_agent::hooks::{
    HookError, HookFuture, PrePromptHook, PrePromptIn, PrePromptOut, SessionStartEvent,
};
use arbitrate_agent::memory_hook::{
    MemoryHook, MemoryHookOptions, ObserveOutcome, ObserveResult, auto_distill_enabled_from,
    observe_max_from,
};
use arbitrate_core::types::{ChatResponse, Choice, Message};
use arbitrate_deepseek::{Client, wire::ChatRequest};
use arbitrate_state::memory::{Entry, MAX_M_INDEX_TOKENS, ProjectMemory};
use arbitrate_state::soul::{Soul, estimate_tokens};
use arbitrate_tools::cancel::{CancelSignal, CancelSource, ExecContext};
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::Registry;
use arbitrate_tools::tools::{
    DeepSeekTools, SessionOptions, assemble_session,
    memorytool::{MemoryTools, commit_observation},
};
use memory_support::Fixture;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

const NOW: i64 = 200 * 86_400;
const ACCEPT: &str = r#"{"decision":"ACCEPT"}"#;
const REJECT: &str = r#"{"decision":"REJECT"}"#;

fn options(project: Option<Arc<ProjectMemory>>) -> MemoryHookOptions {
    MemoryHookOptions {
        project,
        clock: Arc::new(|| NOW),
        ..MemoryHookOptions::default()
    }
}

async fn prepare(hook: &MemoryHook, history: &[Message]) -> PrePromptOut {
    hook.on_pre_prompt(
        PrePromptIn {
            user_text: "ask",
            history,
        },
        None,
    )
    .await
    .unwrap()
}

async fn commit_prompt(hook: &MemoryHook, history: &mut Vec<Message>) -> Vec<String> {
    let output = prepare(hook, history).await;
    history.extend(
        output
            .prepend
            .iter()
            .chain([&output.user_text])
            .map(|content| Message {
                role: "user".into(),
                content: content.clone(),
                ..Message::default()
            }),
    );
    if let Some(commit) = output.on_commit {
        commit();
    }
    output.prepend
}

#[tokio::test]
async fn session_start_gc_and_snapshot_are_deterministic() {
    let fixture = Fixture::new();
    let project = Arc::new(fixture.open(5));
    project
        .add(Entry::new("stale", "vanished", "old rationale"), 5)
        .unwrap();
    project
        .add(Entry::new("gamma", "untagged", "hidden rationale"), NOW)
        .unwrap();
    let mut entry = Entry::new("beta", "queued", "hidden rationale");
    entry.tags = vec!["storage".into(), "second-tag".into()];
    entry.auto_sourced = true;
    project.add(entry, NOW).unwrap();
    let mut entry = Entry::new("alpha", "confirmed", "hidden rationale");
    entry.tags.push("architecture".into());
    project.add(entry, NOW).unwrap();
    let path = fixture.paths.soul();
    fs::write(&path, "---\nschema_version: 1\n---\n\n## Stable\n\n- Stable preference\n\n## Pending\n\n- Temporary candidate\n").unwrap();
    let hook = MemoryHook::new(MemoryHookOptions {
        soul: Some(Arc::new(Soul::load(&path).unwrap())),
        ..options(Some(project))
    });
    hook.set_recall_registered(true);
    hook.session_start().await;
    assert!(fixture.open(NOW).get("stale").unwrap().is_stale());
    let mut history = Vec::new();
    let first = commit_prompt(&hook, &mut history).await;
    assert_eq!(
        first,
        [
            "<context source=\"memory.soul\">\n- Stable preference\n</context>",
            concat!(
                "<context source=\"memory.index\">\n",
                "Project memory index — call memory_recall(name) to fetch full content for any entry below.\n\n",
                "### architecture\n- alpha: confirmed\n\n",
                "### storage\n- [auto] beta: queued\n\n",
                "### general\n- gamma: untagged\n</context>"
            ),
        ]
    );
    assert!(commit_prompt(&hook, &mut history).await.is_empty());
    assert!(history.iter().all(|message| message.role == "user"));
    hook.session_end().await;
    hook.session_start().await;
    assert_eq!(commit_prompt(&hook, &mut history).await, first);
    let another = Fixture::new();
    let isolated = MemoryHook::new(options(Some(Arc::new(another.open(NOW)))));
    isolated.session_start().await;
    assert!(commit_prompt(&isolated, &mut Vec::new()).await.is_empty());
}

#[tokio::test]
async fn delta_contains_only_additions_and_keeps_prefix() {
    let fixture = Fixture::new();
    let project = Arc::new(fixture.open(NOW));
    let hook = MemoryHook::new(options(Some(project.clone())));
    hook.session_start().await;
    let mut history = Vec::new();
    assert!(commit_prompt(&hook, &mut history).await.is_empty());
    project
        .add(Entry::new("first", "first to appear", "rationale"), NOW)
        .unwrap();
    assert_eq!(
        commit_prompt(&hook, &mut history).await,
        [
            "<context source=\"memory.delta\">\nNew entries added since session start:\n- first: first to appear\n</context>"
        ]
    );
    hook.session_end().await;
    hook.session_start().await;
    let mut pinned = Entry::new(
        "z-pinned",
        format!("{} mixed words", "树".repeat(3300)),
        "rationale",
    );
    pinned.pinned = true;
    project.add(pinned, NOW).unwrap();
    project
        .add(Entry::new("omitted", "省".repeat(3300), "rationale"), NOW)
        .unwrap();
    project
        .add(
            Entry::new("a-recalled", "used more often", "rationale"),
            NOW,
        )
        .unwrap();
    project.touch_recall("a-recalled", NOW).unwrap();
    // Simulate a later decorator failing before any history can be committed.
    drop(prepare(&hook, &history).await);
    project
        .add(
            Entry::new(
                "before-retry",
                "present on the first valid prompt",
                "rationale",
            ),
            NOW,
        )
        .unwrap();
    let blocks = commit_prompt(&hook, &mut history).await;
    let [index] = blocks.as_slice() else {
        panic!("expected one index block")
    };
    assert!(index.contains("z-pinned"));
    assert!(index.contains("a-recalled"));
    assert!(index.contains("before-retry"));
    assert!(!index.contains("omitted"));
    assert!(!index.contains("memory_recall"));
    let body = index
        .split_once('\n')
        .unwrap()
        .1
        .rsplit_once('\n')
        .unwrap()
        .0;
    assert!(estimate_tokens(body) <= MAX_M_INDEX_TOKENS);
    let prefix = history.clone();
    let mut new = Entry::new("aaa", "new automatically", "rationale");
    new.auto_sourced = true;
    project.add(new, NOW).unwrap();
    project
        .add(Entry::new("zzz", "new manually", "rationale"), NOW)
        .unwrap();
    let delta = [
        "<context source=\"memory.delta\">\nNew entries added since session start:\n- [auto] aaa: new automatically\n- zzz: new manually\n</context>",
    ];
    assert_eq!(commit_prompt(&hook, &mut history).await, delta);
    assert_eq!(commit_prompt(&hook, &mut history).await, delta);
    assert_eq!(&history[..prefix.len()], &prefix);
}

type PendingFilter = (String, oneshot::Sender<&'static str>);

struct ControlledChat(mpsc::UnboundedSender<PendingFilter>);

impl ChatClient for ControlledChat {
    fn chat<'a>(&'a self, request: &'a ChatRequest) -> ChatFuture<'a> {
        Box::pin(async move {
            let (_, candidate) = request.messages[1]
                .content
                .split_once("\nNew candidate:\nname: ")
                .unwrap();
            let (tx, response) = oneshot::channel();
            self.0
                .send((candidate.lines().next().unwrap().into(), tx))
                .unwrap();
            Ok(ChatResponse {
                choices: vec![Choice {
                    message: Message {
                        role: "assistant".into(),
                        content: response.await?.into(),
                        ..Message::default()
                    },
                    ..Choice::default()
                }],
                ..ChatResponse::default()
            })
        })
    }
}

async fn next<T>(rx: &mut mpsc::Receiver<T>) -> T {
    timeout(Duration::from_secs(4), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn filter(
    rx: &mut mpsc::UnboundedReceiver<PendingFilter>,
    name: &str,
) -> oneshot::Sender<&'static str> {
    let (actual, tx) = timeout(Duration::from_secs(4), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(name, actual);
    tx
}

fn controlled_session(
    fixture: &Fixture,
    max: usize,
    capacity: usize,
) -> (
    MemoryHook,
    Registry,
    Arc<ProjectMemory>,
    mpsc::UnboundedReceiver<PendingFilter>,
    mpsc::Receiver<ObserveResult>,
) {
    let project = Arc::new(fixture.open(NOW));
    let (requests, pending) = mpsc::unbounded_channel();
    let (tx, results) = mpsc::channel(capacity);
    let hook = MemoryHook::new(MemoryHookOptions {
        auto_distill: true,
        observe_max: NonZeroUsize::new(max).unwrap(),
        distiller: Some(Arc::new(Distiller::new(Arc::new(ControlledChat(requests))))),
        observe_results: Some(tx),
        ..options(Some(project.clone()))
    });
    let registry = registry(&hook, Some(project.clone()), true);
    (hook, registry, project, pending, results)
}

fn registry(hook: &MemoryHook, project: Option<Arc<ProjectMemory>>, save: bool) -> Registry {
    let mut registry = Registry::new();
    for tool in MemoryTools::new(project, Arc::new(|| NOW), save, hook.enqueue()).into_tools() {
        registry.register(tool).unwrap();
    }
    registry.wire();
    registry
}

fn policy(fixture: &Fixture) -> Arc<Policy> {
    Arc::new(Policy::new(&fixture.cwd, Preference::Ask).unwrap())
}

async fn observe(registry: &Registry, ctx: &ExecContext, name: &str) {
    let args = json!({"name":name,"tagline":"new detail","content":"durable project rationale"});
    let result = timeout(
        Duration::from_secs(4),
        registry.dispatch(ctx, "memory_observe", &args.to_string()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result, "");
}

#[tokio::test]
async fn registry_observe_returns_before_filter_and_enforces_admission() {
    let fixture = Fixture::new();
    let (hook, _, project, mut pending, mut results) = controlled_session(&fixture, 2, 4);
    let mut builtins = tool_support::Fixture::new(&[]);
    builtins.deps.memory.project = Some(project.clone());
    builtins.deps.memory.enqueue = hook.enqueue();
    builtins.deps.deepseek = Some(DeepSeekTools {
        client: Arc::new(Client::new("fixture-key".into()).unwrap()),
        cost: None,
        fim_model: "fixture-model".into(),
        think_settings: Arc::new(Default::default),
    });
    let (_source, cancel) = CancelSource::new();
    let tools = assemble_session(
        builtins.registry,
        builtins.deps,
        SessionOptions::default(),
        None,
        &cancel,
    )
    .await
    .unwrap();
    let registry = tools.registry();
    hook.session_start().await;
    assert!(registry.contains("memory_observe"));
    assert!(registry.is_frozen());
    let ctx = ExecContext::new(policy(&fixture));
    observe(registry, &ctx, "first").await;
    let first = filter(&mut pending, "first").await;
    assert!(project.entries().is_empty());
    tokio::join!(
        observe(registry, &ctx, "first"),
        observe(registry, &ctx, "second")
    );
    let second = filter(&mut pending, "second").await;
    observe(registry, &ctx, "too-many").await;
    first.send(ACCEPT).unwrap();
    let result = next(&mut results).await;
    assert_eq!(result.name, "first");
    assert_eq!(result.outcome, ObserveOutcome::Saved);
    second.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.name, "second");
    hook.session_end().await;
    assert!(pending.try_recv().is_err());
    assert_eq!(project.entries().len(), 2);
    let stats = project.load_observe_stats().unwrap().unwrap();
    assert_eq!((stats.candidates_seen, stats.candidates_saved), (2, 2));
    assert!(tools.shutdown().await.is_empty());
}

#[tokio::test]
async fn observe_preserves_concurrent_confirmation_and_promotes_unconfirmed() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 8, 4);
    hook.session_start().await;
    let ctx = ExecContext::new(policy(&fixture));
    project
        .add(
            Entry::new("confirmed", "manual decision", "manual rationale"),
            NOW,
        )
        .unwrap();
    observe(&registry, &ctx, "confirmed").await;
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Confirmed);
    assert!(pending.try_recv().is_err());

    observe(&registry, &ctx, "race").await;
    let decision = filter(&mut pending, "race").await;
    let separate = ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd)
        .unwrap()
        .unwrap();
    separate
        .add(
            Entry::new(
                "race",
                "concurrent manual decision",
                "confirmed in another handle",
            ),
            NOW,
        )
        .unwrap();
    decision.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Confirmed);
    assert_eq!(
        project.get("race").unwrap().content,
        "confirmed in another handle"
    );

    observe(&registry, &ctx, "promote").await;
    filter(&mut pending, "promote").await.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Saved);
    let entry = project.get("promote").unwrap();
    assert!(entry.auto_sourced);
    assert_eq!(entry.observe_count, 1);
    for _ in 1..arbitrate_state::memory::AUTO_PROMOTE_OBSERVATIONS {
        observe(&registry, &ctx, "promote").await;
        filter(&mut pending, "promote").await.send(ACCEPT).unwrap();
        assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Saved);
    }
    let entry = project.get("promote").unwrap();
    assert!(!entry.auto_sourced);
    assert_eq!(
        entry.observe_count,
        arbitrate_state::memory::AUTO_PROMOTE_OBSERVATIONS
    );
    hook.session_end().await;
}

#[tokio::test]
async fn session_end_flushes_observe_stats_without_transcript_distillation() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 8, 1);
    hook.session_start().await;
    let ctx = ExecContext::new(policy(&fixture));
    observe(&registry, &ctx, "accepted").await;
    filter(&mut pending, "accepted").await.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Saved);
    observe(&registry, &ctx, "rejected").await;
    filter(&mut pending, "rejected").await.send(REJECT).unwrap();
    observe(&registry, &ctx, "malformed").await;
    filter(&mut pending, "malformed")
        .await
        .send("not json")
        .unwrap();
    observe(&registry, &ctx, "late").await;
    let late = filter(&mut pending, "late").await;
    tokio::join!(hook.session_end(), hook.session_end());
    assert!(late.send(ACCEPT).is_err());
    observe(&registry, &ctx, "after-close").await;
    assert!(pending.try_recv().is_err());
    assert!(results.try_recv().is_err());
    let reopened = Arc::new(
        ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd)
            .unwrap()
            .unwrap(),
    );
    let stats = reopened.load_observe_stats().unwrap().unwrap();
    assert_eq!(
        (
            stats.sessions_observed,
            stats.candidates_seen,
            stats.candidates_saved,
            stats.updated_at
        ),
        (1, 4, 1, NOW)
    );
    assert_eq!(reopened.entries().len(), 1);
    let read_only = MemoryHook::new(MemoryHookOptions {
        save: false,
        ..options(Some(reopened))
    });
    read_only.session_start().await;
    let blocks = commit_prompt(&read_only, &mut Vec::new()).await;
    assert!(blocks[0].contains("最近 memory_observe 统计：4 次调用，1 条保存"));
    assert!(blocks[0].ends_with("</context>"));
    read_only.session_end().await;

    hook.session_start().await;
    observe(&registry, &ctx, "again").await;
    filter(&mut pending, "again").await.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Saved);
    hook.session_end().await;
    let stats = project.load_observe_stats().unwrap().unwrap();
    assert_eq!(
        (
            stats.sessions_observed,
            stats.candidates_seen,
            stats.candidates_saved
        ),
        (2, 5, 2)
    );
}

#[tokio::test]
async fn observe_honors_plan_workflow_and_cancellation_after_tool_return() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 6, 4);
    hook.session_start().await;
    let policy = policy(&fixture);
    let (source, signal) = CancelSource::new();
    let ctx = ExecContext::with_cancel(policy.clone(), signal);

    observe(&registry, &ctx, "analysis").await;
    let analyzing = filter(&mut pending, "analysis").await;
    policy.set_workflow(Workflow::PlanAnalyze);
    let (_session_source, session) = CancelSource::new();
    let blocked = commit_observation(
        &project,
        &ctx,
        &session,
        Entry::new("analysis", "decision", "rationale"),
        NOW,
    )
    .unwrap();
    assert_eq!(blocked, arbitrate_state::memory::ObservationWrite::Skipped);
    analyzing.send(ACCEPT).unwrap();
    tokio::task::yield_now().await;
    hook.session_end().await;
    assert!(project.get("analysis").is_none());
    assert!(results.try_recv().is_err());

    hook.session_start().await;
    policy.set_workflow(Workflow::None);
    observe(&registry, &ctx, "canceled").await;
    let canceled = filter(&mut pending, "canceled").await;
    source.cancel();
    let _ = canceled.send(ACCEPT);
    hook.session_end().await;
    assert!(project.entries().is_empty());
    assert!(results.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn observation_filter_times_out_and_releases_the_name() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 3, 1);
    let ctx = ExecContext::new(policy(&fixture));
    hook.session_start().await;
    observe(&registry, &ctx, "slow").await;
    let mut reply = filter(&mut pending, "slow").await;
    tokio::time::advance(Duration::from_secs(9)).await;
    assert!(!reply.is_closed());
    tokio::time::advance(Duration::from_secs(1)).await;
    timeout(Duration::from_secs(1), reply.closed())
        .await
        .unwrap();
    observe(&registry, &ctx, "slow").await;
    let retry = filter(&mut pending, "slow").await;
    hook.session_end().await;
    assert!(retry.send(ACCEPT).is_err());
    assert!(project.entries().is_empty());
    assert!(results.try_recv().is_err());
    let stats = project.load_observe_stats().unwrap().unwrap();
    assert_eq!((stats.candidates_seen, stats.candidates_saved), (2, 0));
}

async fn await_entry(project: &ProjectMemory, name: &str) {
    timeout(Duration::from_secs(4), async {
        while project.get(name).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn observation_notifications_drop_on_full_or_closed_channels() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 3, 1);
    let ctx = ExecContext::new(policy(&fixture));
    hook.session_start().await;
    // Fill the only slot using a known-confirmed entry so both later writes must finish without it.
    project
        .add(Entry::new("confirmed", "existing", "rationale"), NOW)
        .unwrap();
    observe(&registry, &ctx, "confirmed").await;
    timeout(Duration::from_secs(4), async {
        while results.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    observe(&registry, &ctx, "full").await;
    filter(&mut pending, "full").await.send(ACCEPT).unwrap();
    await_entry(&project, "full").await;
    timeout(Duration::from_secs(4), hook.session_end())
        .await
        .unwrap();
    assert_eq!(next(&mut results).await.name, "confirmed");
    assert!(results.try_recv().is_err());
    drop(results);
    hook.session_start().await;
    observe(&registry, &ctx, "closed").await;
    filter(&mut pending, "closed").await.send(ACCEPT).unwrap();
    await_entry(&project, "closed").await;
    timeout(Duration::from_secs(4), hook.session_end())
        .await
        .unwrap();
    let stats = project.load_observe_stats().unwrap().unwrap();
    assert_eq!((stats.candidates_seen, stats.candidates_saved), (3, 2));
}

#[tokio::test]
async fn observe_surfaces_storage_errors_without_counting_a_save() {
    let fixture = Fixture::new();
    let (hook, registry, project, mut pending, mut results) = controlled_session(&fixture, 1, 1);
    let ctx = ExecContext::new(policy(&fixture));
    hook.session_start().await;
    observe(&registry, &ctx, "broken").await;
    let decision = filter(&mut pending, "broken").await;
    fs::create_dir(project.memory_dir().join("memory.jsonl")).unwrap();
    decision.send(ACCEPT).unwrap();
    let result = next(&mut results).await;
    assert_eq!(result.name, "broken");
    assert!(
        matches!(result.outcome, ObserveOutcome::WriteError(error) if error.contains("memory.jsonl"))
    );
    hook.session_end().await;
    let stats = project.load_observe_stats().unwrap().unwrap();
    assert_eq!((stats.candidates_seen, stats.candidates_saved), (1, 0));
}

struct FailFirstDecorator(AtomicBool);

impl PrePromptHook for FailFirstDecorator {
    fn on_pre_prompt<'a>(
        &'a self,
        _: PrePromptIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async move {
            if !self.0.swap(true, Ordering::SeqCst) {
                return Err(std::io::Error::other("fixture decorator failed").into());
            }
            Ok(PrePromptOut {
                prepend: vec!["shell context".into()],
                ..PrePromptOut::default()
            })
        })
    }
}

#[tokio::test]
async fn agent_commits_memory_first_snapshot_only_after_all_decorators_succeed() {
    use arbitrate_agent::{Agent, Event};

    let fixture = Fixture::new();
    let project = Arc::new(fixture.open(NOW));
    project
        .add(Entry::new("initial", "remember me", "rationale"), NOW)
        .unwrap();
    let memory = Arc::new(MemoryHook::new(options(Some(project.clone()))));
    let provider = support::Script::new(vec![support::answer("hello"), support::answer("again")]);
    let mut config = provider.config();
    config.hooks.register_pre_prompt(
        "later",
        Arc::new(FailFirstDecorator(AtomicBool::new(false))),
    );
    memory.register(&mut config.hooks);
    config
        .hooks
        .notify_session_start(&SessionStartEvent::default(), None)
        .await;
    let agent = Agent::new(config, Vec::new());
    let first = support::run(&agent, "fails once").await;
    assert!(first.iter().any(|event| matches!(event, Event::ErrorEvent { err } if err.contains("fixture decorator failed"))));
    assert!(agent.messages().is_empty());
    assert!(provider.requests.lock().unwrap().is_empty());
    project
        .add(
            Entry::new("after-failure", "include in the first index", "rationale"),
            NOW,
        )
        .unwrap();
    support::run(&agent, "retry the prompt").await;
    let history = agent.messages();
    assert!(
        history[0]
            .content
            .starts_with("<context source=\"memory.index\">")
    );
    assert!(history[0].content.contains("after-failure"));
    assert_eq!(history[1].content, "shell context");
    assert!(history[2].content.starts_with("retry the prompt"));
    project
        .add(
            Entry::new("after-success", "include only in delta", "rationale"),
            NOW,
        )
        .unwrap();
    support::run(&agent, "next prompt").await;
    let next = agent.messages();
    assert_eq!(&next[..history.len()], &history);
    assert_eq!(
        next[history.len()].content,
        "<context source=\"memory.delta\">\nNew entries added since session start:\n- after-success: include only in delta\n</context>"
    );
}

#[tokio::test]
async fn read_only_and_bad_stats_preserve_original_bytes() {
    let fixture = Fixture::new();
    let empty = MemoryHook::new(MemoryHookOptions {
        save: false,
        ..options(None)
    });
    empty.session_start().await;
    assert!(commit_prompt(&empty, &mut Vec::new()).await.is_empty());
    empty.session_end().await;
    assert!(!fixture.paths.root().exists());
    assert!(!fixture.cwd.join(".arbitrate").exists());

    let (saved, registry, project, mut pending, mut results) = controlled_session(&fixture, 4, 1);
    project
        .add(
            Entry::new("old-enough", "read despite its age", "rationale"),
            5,
        )
        .unwrap();
    let path = project.memory_dir().join("observe-stats.json");
    let bytes = br#"{"schema_version":9,"updated_at":1}"#;
    fs::write(&path, bytes).unwrap();
    let early_project = Arc::new(
        ProjectMemory::load_read_only(&fixture.paths, &fixture.cwd)
            .unwrap()
            .unwrap(),
    );
    let early_bytes = fs::read(project.memory_dir().join("memory.jsonl")).unwrap();
    let hook = MemoryHook::new(MemoryHookOptions {
        save: false,
        ..options(Some(early_project))
    });
    hook.session_start().await;
    assert!(hook.enqueue().is_none());
    let blocks = commit_prompt(&hook, &mut Vec::new()).await;
    assert!(blocks[0].contains("old-enough"));
    assert!(!blocks[0].contains("memory_observe"));
    hook.session_end().await;
    assert!(hook.take_warnings()[0].contains("unsupported schema version 9"));
    assert_eq!(
        fs::read(project.memory_dir().join("memory.jsonl")).unwrap(),
        early_bytes
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);

    saved.session_start().await;
    observe(&registry, &ExecContext::new(policy(&fixture)), "accepted").await;
    filter(&mut pending, "accepted").await.send(ACCEPT).unwrap();
    assert_eq!(next(&mut results).await.outcome, ObserveOutcome::Saved);
    saved.session_end().await;
    assert!(saved.take_warnings()[0].contains("unsupported schema version 9"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn observe_configuration_requires_dependencies_and_positive_limit() {
    assert!(auto_distill_enabled_from(None));
    for enabled in ["", "  ", "1", "TRUE", " Yes ", "on"] {
        assert!(auto_distill_enabled_from(Some(enabled)));
    }
    for disabled in ["0", "false", "disable"] {
        assert!(!auto_distill_enabled_from(Some(disabled)));
    }
    for fallback in [None, Some("0"), Some("-1"), Some("junk")] {
        assert_eq!(observe_max_from(fallback).get(), 10);
    }
    assert_eq!(observe_max_from(Some("12")).get(), 12);
    let fixture = Fixture::new();
    let project = Arc::new(fixture.open(NOW));
    let disabled = MemoryHook::new(MemoryHookOptions {
        auto_distill: false,
        ..options(Some(project.clone()))
    });
    let absent = MemoryHook::new(options(None));
    assert!(!registry(&disabled, Some(project.clone()), true).contains("memory_observe"));
    assert!(!registry(&absent, None, true).contains("memory_observe"));
    assert!(registry(&disabled, Some(project), false).names().is_empty());
}
