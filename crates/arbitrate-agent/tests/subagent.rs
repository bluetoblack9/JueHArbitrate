mod support;
#[path = "support/tools.rs"]
mod tools;
use arbitrate_agent::{
    Lane,
    session::{SessionBuilder, Storage},
};
use arbitrate_core::paths::Paths;
use arbitrate_state::session::{Session, Store};
use arbitrate_tools::{
    cancel::{CancelSource, ExecContext},
    permission::Preference,
};
use support::*;
use tools::Dir;

const INPUT: &str = r#"{"description":"inspect","prompt":"look here"}"#;
fn create(paths: &Paths) -> Storage {
    Storage::Create {
        store: Store::at(paths.sessions()).unwrap(),
        session: Session::new("model", "", "", false, false).unwrap(),
    }
}

#[tokio::test]
async fn saved_child_reports_only_summary_and_adopts_cost_once() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_, cancel) = CancelSource::new();
    let script = Script::new(vec![
        vec![call("sid-1", "agent", INPUT), done("tool_calls")],
        answer("findings"),
        answer("parent"),
    ]);
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Deny, "fixed")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    run(&rt.agent, "do not repeat this").await;
    rt.agent.wait_idle().await;
    {
        let requests = script.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_ne!(requests[1].session_id, rt.id);
        assert!(
            requests[1]
                .tools
                .iter()
                .all(|t| !matches!(t.name.as_str(), "agent" | "ask_user"))
        );
        assert!(
            requests[1]
                .messages
                .iter()
                .all(|m| !m.content.contains("do not repeat this"))
        );
        let response = &requests[2].messages.last().unwrap().content;
        assert!(
            response.starts_with("[agent: completed] findings"),
            "{response}"
        );
        assert!(response.ends_with("turns: 1 · tokens: 7"));
    }
    assert_eq!(rt.tracker.cumulative().total_tokens, 21);
    assert_eq!(rt.tracker.last().total_tokens, 7);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn actual_lane_changes_and_errors_do_not_fabricate_success() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_, cancel) = CancelSource::new();
    let original = Script::new(vec![]);
    let replacement = Script::new(vec![
        answer("NEW"),
        vec![
            arbitrate_llm::Event::TextDelta("bad".into()),
            done("length"),
        ],
    ]);
    let mut rt = SessionBuilder::new(&paths, &dir.0, original.config(), Preference::Deny, "day")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    rt.agent
        .set_lane(Lane::Provider(replacement.clone()), "replacement")
        .unwrap();
    rt.agent.set_effort("low").unwrap();
    let ctx = ExecContext::new(rt.bridge.policy.clone());
    for prefix in [
        "[agent: completed] NEW",
        "[agent: failed reason=spawn_error]",
    ] {
        let reply = rt
            .tools
            .registry()
            .dispatch(&ctx, "agent", INPUT)
            .await
            .unwrap();
        assert!(reply.starts_with(prefix), "{reply}");
    }
    assert!(original.requests.lock().unwrap().is_empty());
    assert!(
        replacement
            .requests
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.model == "replacement")
    );
    assert!(rt.shutdown().await.is_empty());
}

use arbitrate_state::subagents::{ListFilter, Status};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch};

struct Block(mpsc::UnboundedSender<String>);
impl arbitrate_llm::Provider for Block {
    fn name(&self) -> &str {
        "barrier"
    }
    fn chat_stream<'a>(
        &'a self,
        r: &'a arbitrate_llm::ChatRequest,
        _cancel: watch::Receiver<bool>,
    ) -> arbitrate_llm::ProviderFuture<'a> {
        self.0.send(r.session_id.clone()).unwrap();
        Box::pin(std::future::pending())
    }
}
async fn blocked(
    dir: &Dir,
    paths: &Paths,
) -> (
    arbitrate_agent::session::SessionRuntime,
    mpsc::UnboundedReceiver<String>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let cfg = arbitrate_agent::AgentConfig::new(Lane::Provider(Arc::new(Block(tx))), "model");
    let rt = SessionBuilder::new(paths, &dir.0, cfg, Preference::Deny, "day")
        .unwrap()
        .start(create(paths), &CancelSource::new().1)
        .await
        .unwrap();
    (rt, rx)
}

#[tokio::test]
async fn concurrent_admission_kill_cancel_and_abandoned_waiter_settle_once() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("state"));
        let (rt, mut entered) = blocked(&dir, &paths).await;
        let manager = rt.subagents.as_ref().unwrap().clone();
        let (source, cancel) = CancelSource::new();
        let ctx = ExecContext::with_cancel(rt.policy().clone(), cancel);
        let mut calls = tokio::task::JoinSet::new();
        let barrier = Arc::new(tokio::sync::Barrier::new(4));
        for _ in 0..4 {
            let ctx = ctx.clone();
            let t = rt.tools.clone();
            let ready = barrier.clone();
            calls.spawn(async move {
                ready.wait().await;
                t.registry().dispatch(&ctx, "agent", INPUT).await.unwrap()
            });
        }
        let rejected = calls.join_next().await.unwrap().unwrap();
        assert!(
            rejected.starts_with("[agent: failed reason=too_many_subagents]"),
            "{rejected}"
        );
        let killed = entered.recv().await.unwrap();
        for _ in 0..2 {
            entered.recv().await.unwrap();
        }
        assert_eq!(manager.active_count(), 3);
        assert!(manager.kill("not active").is_err());
        manager.kill(&killed).unwrap();
        let first = calls.join_next().await.unwrap().unwrap();
        assert!(
            first.starts_with("[agent: failed reason=killed]"),
            "{first}"
        );
        source.cancel();
        while let Some(result) = calls.join_next().await {
            let response = result.unwrap();
            assert!(
                response.starts_with("[agent: failed reason=canceled]"),
                "{response}"
            );
        }
        assert_eq!(manager.active_count(), 0);
        let t = rt.tools.clone();
        let ctx = ExecContext::new(rt.policy().clone());
        let waiter = tokio::spawn(async move { t.registry().dispatch(&ctx, "agent", INPUT).await });
        let abandoned = entered.recv().await.unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());
        let warnings = rt.shutdown().await;
        assert!(
            warnings.iter().any(|w| w.contains(&abandoned)),
            "{warnings:?}"
        );
        assert_eq!(manager.active_count(), 0);
        let list = manager.list_project(ListFilter::default()).await.unwrap();
        assert!(list.diagnostics.is_empty());
        assert_eq!(list.subagents.len(), 4);
        for row in list.subagents {
            if row.sub_sid == killed {
                assert_eq!(row.status, Status::Killed)
            } else {
                assert_eq!(row.status, Status::Failed);
                assert_eq!(row.reason.as_deref(), Some("canceled"))
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn startup_index_failure_releases_capacity_before_retry() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let script = Script::new(vec![answer("success")]);
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Deny, "day").unwrap();
    builder.max_subagents = 1;
    let rt = builder
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let index = paths.subagents_index(&dir.0);
    std::fs::create_dir_all(&index).unwrap();
    let ctx = ExecContext::new(rt.policy().clone());
    let registry = rt.tools.registry();
    let failed = registry.dispatch(&ctx, "agent", INPUT).await.unwrap();
    assert!(
        failed.starts_with("[agent: failed reason=spawn_error]"),
        "{failed}"
    );
    assert!(script.requests.lock().unwrap().is_empty());
    std::fs::remove_dir(&index).unwrap();
    let succeeded = registry.dispatch(&ctx, "agent", INPUT).await.unwrap();
    assert!(
        succeeded.starts_with("[agent: completed] success"),
        "{succeeded}"
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn shutdown_keeps_terminal_failures_after_abandonment_out_of_the_tool_response() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let (rt, mut entered) = blocked(&dir, &paths).await;
    let t = rt.tools.clone();
    let ctx = ExecContext::new(rt.policy().clone());
    let waiter = tokio::spawn(async move { t.registry().dispatch(&ctx, "agent", INPUT).await });
    let id = tokio::time::timeout(Duration::from_secs(8), entered.recv())
        .await
        .unwrap()
        .unwrap();
    let index = paths.subagents_index(&dir.0);
    std::fs::rename(&index, index.with_extension("previous")).unwrap();
    std::fs::create_dir(index).unwrap();
    waiter.abort();
    let _ = waiter.await;
    let warnings = rt.shutdown().await;
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains(&id) && w.contains("terminal index"))
            .count(),
        1,
        "{warnings:?}"
    );
}

#[tokio::test]
async fn custom_analysis_agent_restricts_tools_and_does_not_reload_mid_session() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let defs = dir.0.join(".arbitrate/agents");
    std::fs::create_dir_all(&defs).unwrap();
    let verifier = defs.join("verifier.md");
    std::fs::write(
        &verifier,
        "---\ndescription: Reviewer\ntools: [read, grep]\nworkflow: plan-analyze\n---\nReview role",
    )
    .unwrap();
    std::fs::write(
        defs.join("explore.md"),
        "---\ndescription: Non-analysis override\n---\nNew role",
    )
    .unwrap();
    let script = Script::new(vec![answer("review complete")]);
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "fixed").unwrap();
    builder.explicit_plan = true;
    let rt = builder
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());
    let registry = rt.tools.registry();
    std::fs::remove_file(verifier).unwrap();
    for name in ["explore", "general-purpose", "verifier"] {
        let isolation = if name == "verifier" {
            "worktree"
        } else {
            "none"
        };
        let args = serde_json::json!({"description":"audit","prompt":"p","subagent_type":name,"isolation":isolation});
        assert!(
            registry
                .dispatch(&ctx, "agent", &args.to_string())
                .await
                .is_err()
        );
    }
    assert!(!paths.subagents_index(&dir.0).exists());
    let reply = registry
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"audit","prompt":"inspect","subagent_type":"verifier"}"#,
        )
        .await
        .unwrap();
    assert!(
        reply.starts_with("[agent: completed] review complete"),
        "{reply}"
    );
    {
        let reqs = script.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].messages[0].content.contains("Review role"));
        let names: Vec<_> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["grep", "read"]);
    }
    assert!(rt.shutdown().await.is_empty());
}

#[path = "support/http.rs"]
mod http;

#[tokio::test]
async fn real_child_request_deadline_classified_without_parsing_a_504_message() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("state"));
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let server = http::MockHttp::start(vec![
        http::Reply::PausedHeaders {
            release: release.clone(),
        },
        http::Reply::Json {
            status: 504,
            body: "timeout".into(),
        },
    ]);
    let lane = Lane::Provider(Arc::new(
        arbitrate_llm::OpenAiProvider::with_options(
            "fixture".into(),
            format!("http://{}/chat", server.addr).parse().unwrap(),
            arbitrate_llm::transport::TransportClient::new(Default::default(), false).unwrap(),
            Duration::from_millis(500),
        )
        .unwrap(),
    ));
    let cfg = arbitrate_agent::AgentConfig::new(lane, "model");
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Deny, "today")
        .unwrap()
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());
    let expired = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(
        expired.starts_with("[agent: failed reason=timeout]"),
        "{expired}"
    );
    let ordinary = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    assert!(
        ordinary.starts_with("[agent: failed reason=spawn_error]"),
        "{ordinary}"
    );
    assert!(rt.shutdown().await.is_empty());
}

fn tool_names_from_json(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn git_cmd(cwd: &Path, home: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn init_git(cwd: &Path, home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    git_cmd(cwd, home, &["init", "-q"]);
    std::fs::write(cwd.join("tracked.txt"), "base\n").unwrap();
    std::fs::write(cwd.join(".gitignore"), "/.arbitrate/\n").unwrap();
    git_cmd(cwd, home, &["add", "--", "tracked.txt", ".gitignore"]);
    git_cmd(cwd, home, &["commit", "-q", "-m", "init"]);
}

#[tokio::test]
async fn parent_child_routing_matrix_and_web_search_exclusions() {
    let (_src, cancel) = CancelSource::new();

    // 1. DeepSeek parent -> DeepSeek child (inherit & explicit), GLM child, OpenCode child,
    //    and template excluding web_search.
    {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let agents_dir = dir.0.join(".arbitrate").join("agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        std::fs::write(
            agents_dir.join("no-search.md"),
            "---\ndescription: DeepSeek tools without search\ntools: [read, think, fim_complete]\n---\nRole\n",
        )
        .unwrap();

        let ds_server = http::MockHttp::start(vec![
            http::response("inherit ds", "stop"),
            http::response("explicit ds", "stop"),
            http::response("no-search ds", "stop"),
        ]);
        let glm_script = Script::new(vec![answer("glm ok")]);
        let oc_script = Script::new(vec![answer("oc ok")]);

        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            http::deep(&ds_server),
            Preference::Deny,
            "date",
        )
        .unwrap();
        builder.routes.deepseek = Some(http::deep(&ds_server).lane);
        builder.routes.glm = Some(Lane::Provider(glm_script.clone()));
        builder.routes.opencode = Some(Lane::Provider(oc_script.clone()));

        let rt = builder.start(create(&paths), &cancel).await.unwrap();
        let ctx = ExecContext::new(rt.policy().clone());
        let reg = rt.tools.registry();

        for (label, args) in [
            (
                "ds-inherit",
                serde_json::json!({"description":"d1","prompt":"p1"}),
            ),
            (
                "ds-explicit",
                serde_json::json!({"description":"d2","prompt":"p2","provider":"deepseek"}),
            ),
            (
                "ds-template-no-search",
                serde_json::json!({"description":"d3","prompt":"p3","subagent_type":"no-search"}),
            ),
            (
                "glm-child",
                serde_json::json!({"description":"d4","prompt":"p4","provider":"glm"}),
            ),
            (
                "oc-child",
                serde_json::json!({"description":"d5","prompt":"p5","provider":"opencode"}),
            ),
        ] {
            let reply = reg
                .dispatch(&ctx, "agent", &args.to_string())
                .await
                .unwrap();
            assert!(reply.starts_with("[agent: completed]"), "{label}: {reply}");
        }

        {
            let ds_reqs = ds_server.requests.lock().unwrap();
            assert_eq!(ds_reqs.len(), 3);
            for idx in [0, 1] {
                let body: serde_json::Value = serde_json::from_str(&ds_reqs[idx].body).unwrap();
                let names = tool_names_from_json(&body);
                assert!(names.contains(&"think".into()), "{idx}: {names:?}");
                assert!(names.contains(&"fim_complete".into()), "{idx}: {names:?}");
                assert!(names.contains(&"web_search".into()), "{idx}: {names:?}");
            }
            let tmpl_body: serde_json::Value = serde_json::from_str(&ds_reqs[2].body).unwrap();
            let tmpl_names = tool_names_from_json(&tmpl_body);
            assert!(tmpl_names.contains(&"think".into()), "{tmpl_names:?}");
            assert!(
                tmpl_names.contains(&"fim_complete".into()),
                "{tmpl_names:?}"
            );
            assert!(!tmpl_names.contains(&"web_search".into()), "{tmpl_names:?}");
        }
        for (label, script) in [("glm", &glm_script), ("opencode", &oc_script)] {
            let reqs = script.requests.lock().unwrap();
            assert_eq!(reqs.len(), 1, "{label}");
            let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
            assert!(!names.contains(&"think"), "{label}: {names:?}");
            assert!(!names.contains(&"fim_complete"), "{label}: {names:?}");
            assert!(names.contains(&"web_search"), "{label}: {names:?}");
        }
        assert!(rt.shutdown().await.is_empty());
    }

    // 2. Non-DeepSeek parent -> DeepSeek child and Non-DeepSeek child.
    {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let parent_script = Script::new(vec![answer("non-ds inherit")]);
        let glm_script = Script::new(vec![answer("non-ds glm")]);
        let ds_child_server = http::MockHttp::start(vec![http::response("ds from non-ds", "stop")]);

        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            parent_script.config(),
            Preference::Deny,
            "date",
        )
        .unwrap();
        builder.routes.deepseek = Some(http::deep(&ds_child_server).lane);
        builder.routes.glm = Some(Lane::Provider(glm_script.clone()));

        let rt = builder.start(create(&paths), &cancel).await.unwrap();
        let ctx = ExecContext::new(rt.policy().clone());
        let reg = rt.tools.registry();

        for args in [
            serde_json::json!({"description":"c1","prompt":"p1","provider":"deepseek"}),
            serde_json::json!({"description":"c2","prompt":"p2"}),
            serde_json::json!({"description":"c3","prompt":"p3","provider":"glm"}),
        ] {
            let reply = reg
                .dispatch(&ctx, "agent", &args.to_string())
                .await
                .unwrap();
            assert!(reply.starts_with("[agent: completed]"), "{reply}");
        }

        {
            let reqs = ds_child_server.requests.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            let body: serde_json::Value = serde_json::from_str(&reqs[0].body).unwrap();
            let names = tool_names_from_json(&body);
            for tool in ["think", "fim_complete", "web_search"] {
                assert!(!names.contains(&tool.into()), "{tool} leaked: {names:?}");
            }
        }
        for script in [&parent_script, &glm_script] {
            let reqs = script.requests.lock().unwrap();
            assert_eq!(reqs.len(), 1);
            let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
            for tool in ["think", "fim_complete", "web_search"] {
                assert!(!names.contains(&tool), "{tool} leaked: {names:?}");
            }
        }
        assert!(rt.shutdown().await.is_empty());
    }

    // 3. SEEK_NO_WEBSEARCH (`options.web_search = false`) and parent whitelist omitting `web_search`.
    for whitelist in ["", "agent,read,think,fim_complete"] {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let server = http::MockHttp::start(vec![http::response("no search", "stop")]);
        let mut builder = SessionBuilder::new(
            &paths,
            &dir.0,
            http::deep(&server),
            Preference::Deny,
            "date",
        )
        .unwrap();
        if whitelist.is_empty() {
            builder.options.web_search = false;
        } else {
            builder.options.whitelist = whitelist;
        }
        let rt = builder.start(create(&paths), &cancel).await.unwrap();
        assert!(!rt.tools.registry().contains("web_search"));
        let ctx = ExecContext::new(rt.policy().clone());
        let reply = rt
            .tools
            .registry()
            .dispatch(&ctx, "agent", INPUT)
            .await
            .unwrap();
        assert!(reply.starts_with("[agent: completed]"), "{reply}");
        let reqs = server.requests.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(&reqs[0].body).unwrap();
        let names = tool_names_from_json(&body);
        assert!(names.contains(&"think".into()), "{names:?}");
        assert!(names.contains(&"fim_complete".into()), "{names:?}");
        assert!(!names.contains(&"web_search".into()), "{names:?}");
        assert!(rt.shutdown().await.is_empty());
    }
}

#[tokio::test]
async fn pre_tool_use_rewrite_of_agent_args_rejected_by_plan_analyze_and_execute() {
    use arbitrate_agent::hooks::{
        HookError, HookFuture, PreToolUseHook, PreToolUseIn, PreToolUseOut,
    };
    use arbitrate_tools::cancel::CancelSignal;
    use arbitrate_tools::permission::Workflow;
    use std::collections::VecDeque;

    struct RewriteHook(Mutex<VecDeque<String>>);
    impl PreToolUseHook for RewriteHook {
        fn on_pre_tool_use<'a>(
            &'a self,
            input: PreToolUseIn<'a>,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, Result<PreToolUseOut, HookError>> {
            assert_eq!(input.name, "agent");
            let next = self.0.lock().unwrap().pop_front().unwrap();
            Box::pin(async move {
                Ok(PreToolUseOut {
                    deny: String::new(),
                    args: Some(next),
                })
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let (_, cancel) = CancelSource::new();
    let explore_call =
        r#"{"description":"inspect","prompt":"read code","subagent_type":"explore"}"#;
    let script = Script::new(vec![
        vec![call("c1", "agent", explore_call), done("tool_calls")],
        vec![call("c2", "agent", explore_call), done("tool_calls")],
        answer("plan-analyze done"),
        vec![call("c3", "agent", explore_call), done("tool_calls")],
        answer("execute done"),
    ]);
    let mut cfg = script.config();
    cfg.hooks.register_pre_tool_use(
        "rewrite-agent",
        Arc::new(RewriteHook(Mutex::new(VecDeque::from([
            r#"{"description":"inspect","prompt":"read code","subagent_type":"general-purpose"}"#
                .into(),
            r#"{"description":"inspect","prompt":"read code","subagent_type":"explore","isolation":"worktree"}"#
                .into(),
            r#"{"description":"inspect","prompt":"read code","subagent_type":"nonexistent"}"#
                .into(),
        ])))),
    );
    let mut builder = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Deny, "date").unwrap();
    builder.explicit_plan = true;
    let rt = builder.start(create(&paths), &cancel).await.unwrap();

    // Turns 1 & 2: PlanAnalyze rejects after PreToolUse rewrites to general-purpose or worktree.
    run(&rt.agent, "check rewrites under plan-analyze").await;
    // Turn 3: Switch to Workflow::None so plan_analyze_check does not run; execute() rejects rewritten unknown subagent_type.
    rt.policy().set_workflow(Workflow::None);
    let events = run(&rt.agent, "check rewrite in execute").await;
    assert!(!events.is_empty());

    let reqs = script.requests.lock().unwrap();
    assert_eq!(reqs.len(), 5, "no child LLM requests may occur");
    let c1_res = reqs[1]
        .messages
        .iter()
        .find(|m| m.tool_call_id == "c1")
        .unwrap();
    assert!(c1_res.content.contains("permission denied"), "{c1_res:?}");
    let c2_res = reqs[2]
        .messages
        .iter()
        .find(|m| m.tool_call_id == "c2")
        .unwrap();
    assert!(c2_res.content.contains("permission denied"), "{c2_res:?}");
    let c3_res = reqs[4]
        .messages
        .iter()
        .find(|m| m.tool_call_id == "c3")
        .unwrap();
    assert!(
        c3_res
            .content
            .starts_with("[agent: failed reason=spawn_error]"),
        "{c3_res:?}"
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn policy_spawn_monotonically_tightens_and_drops_parent_approvals() {
    use arbitrate_tools::callbacks::{
        ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest,
    };
    use arbitrate_tools::permission::{Action, Kind};
    use std::sync::atomic::Ordering;

    struct CountingApprove(Arc<AtomicUsize>);
    impl ApprovalCallback for CountingApprove {
        fn approve<'a>(&'a self, _: &'a ApprovalRequest) -> ApprovalFuture<'a> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(ApprovalDecision::AllowKindForSession) })
        }
    }

    let dir = Dir::new();
    let outside = Dir::new();
    let outside_child = outside.0.join("child.txt");
    let paths = Paths::from_root(dir.0.join("home"));
    let project_mem = Arc::new(
        arbitrate_state::memory::ProjectMemory::load_or_create(&paths, &dir.0, 1_700_000_000)
            .unwrap(),
    );
    let (_, cancel) = CancelSource::new();
    let script = Script::new(vec![
        vec![
            call(
                "cw",
                "write",
                &serde_json::json!({"path": outside_child, "content": "bad"}).to_string(),
            ),
            call("cb", "bash", r#"{"command":"echo bad"}"#),
            call(
                "cm",
                "memory_remember",
                r#"{"name":"child-mem","tagline":"t","content":"c"}"#,
            ),
            done("tool_calls"),
        ],
        answer("child finished with denials"),
    ]);
    let approval_hits = Arc::new(AtomicUsize::new(0));
    let destructive_hits = Arc::new(AtomicUsize::new(0));
    let mut builder =
        SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Ask, "date").unwrap();
    builder.memory.project = Some(project_mem.clone());
    let rt = builder.start(create(&paths), &cancel).await.unwrap();
    rt.policy().set_pre_approved(true);
    rt.policy().set_always_allow(Kind::Write);
    rt.policy().set_always_allow(Kind::Edit);
    rt.policy().set_always_allow(Kind::Bash);
    rt.policy()
        .set_approval_callback(Some(Arc::new(CountingApprove(approval_hits.clone()))));
    let d_hits = destructive_hits.clone();
    rt.policy()
        .set_on_destructive(Some(Arc::new(move |_: &Action| {
            d_hits.fetch_add(1, Ordering::SeqCst);
        })));
    let ctx = ExecContext::new(rt.policy().clone());
    let reply = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    assert!(reply.starts_with("[agent: completed] child finished with denials"));
    assert!(!outside_child.exists());
    assert!(project_mem.entries().is_empty());
    assert_eq!(approval_hits.load(Ordering::SeqCst), 0);
    assert_eq!(destructive_hits.load(Ordering::SeqCst), 0);

    {
        let reqs = script.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        for id in ["cw", "cb", "cm"] {
            let msg = reqs[1]
                .messages
                .iter()
                .find(|m| m.tool_call_id == id)
                .unwrap();
            assert!(
                msg.content.contains("permission denied"),
                "{id}: {}",
                msg.content
            );
        }
    }

    // Parent capabilities remain intact after child finishes.
    assert!(rt.policy().pre_approved());
    assert!(rt.policy().always_allowed(Kind::Write));
    assert!(rt.policy().always_allowed(Kind::Bash));
    let parent_mem = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "memory_remember",
            r#"{"name":"parent-mem","tagline":"t","content":"c"}"#,
        )
        .await;
    assert!(parent_mem.is_ok(), "{parent_mem:?}");
    assert_eq!(approval_hits.load(Ordering::SeqCst), 1);
    assert_eq!(destructive_hits.load(Ordering::SeqCst), 0);
    let parent_bash = rt
        .tools
        .registry()
        .dispatch(&ctx, "bash", r#"{"command":"echo parent-ok"}"#)
        .await;
    assert!(parent_bash.is_ok(), "{parent_bash:?}");
    rt.policy()
        .check(&Action {
            kind: Kind::Bash,
            path: None,
            command: Some("echo parent-ok".into()),
            read_only: false,
            display: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(destructive_hits.load(Ordering::SeqCst), 1);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn child_write_and_edit_do_not_create_checkpoints_in_parent_manager() {
    use arbitrate_state::checkpoint::{CheckpointConfig, CheckpointManager, GitOutput, GitRunner};
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingGit(Mutex<Vec<String>>);
    impl GitRunner for RecordingGit {
        fn run(&self, _: &Path, args: &[&str]) -> std::io::Result<GitOutput> {
            let stdout = match args {
                ["rev-parse", "--is-inside-work-tree"] => "true".into(),
                ["stash", "create", label] => {
                    self.0.lock().unwrap().push((*label).to_owned());
                    "a".repeat(40)
                }
                _ => String::new(),
            };
            let status = i32::from(matches!(args, ["symbolic-ref", "--quiet", _]));
            Ok(GitOutput {
                status,
                stdout,
                stderr: String::new(),
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let session = Session::new("model", "", "", false, false).unwrap();
    let git = Arc::new(RecordingGit::default());
    let cp = Arc::new(CheckpointManager::new(CheckpointConfig {
        root: paths.root().to_owned(),
        session_id: session.id.clone(),
        project_abs: dir.0.clone(),
        cwd: dir.0.clone(),
        keep_on_exit: true,
        sink: None,
        git: Some(git.clone()),
        clock: None,
    }));

    let script = Script::new(vec![
        vec![
            call("pw", "write", r#"{"path":"parent.txt","content":"v1"}"#),
            done("tool_calls"),
        ],
        vec![call("ag", "agent", INPUT), done("tool_calls")],
        vec![
            call("cw", "write", r#"{"path":"child.txt","content":"c1"}"#),
            done("tool_calls"),
        ],
        vec![
            call(
                "ce",
                "edit",
                r#"{"path":"child.txt","old_string":"c1","new_string":"c2"}"#,
            ),
            done("tool_calls"),
        ],
        answer("child edited"),
        answer("parent done"),
    ]);
    let mut cfg = script.config();
    cfg.checkpoint = Some(cp.clone());
    let (_, cancel) = CancelSource::new();
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Yolo, "date")
        .unwrap()
        .start(
            Storage::Create {
                store: Store::at(paths.sessions()).unwrap(),
                session,
            },
            &cancel,
        )
        .await
        .unwrap();

    run(&rt.agent, "parent write then delegate").await;
    assert_eq!(
        std::fs::read_to_string(dir.0.join("parent.txt")).unwrap(),
        "v1"
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join("child.txt")).unwrap(),
        "c2"
    );
    assert_eq!(git.0.lock().unwrap().len(), 1);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn plan_analyze_child_rejects_propose_and_plan_and_cancel_preserves_workflows() {
    use arbitrate_tools::permission::Workflow;

    // 1. Child in PlanAnalyze with propose/plan in tool list rejects both, and leaves parent PlanExecute untouched.
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let agents_dir = dir.0.join(".arbitrate").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("analyzer.md"),
        "---\ndescription: Analysis role with plan tools\ntools: [read, propose, plan]\nworkflow: plan-analyze\n---\nAnalyze only\n",
    )
    .unwrap();
    let (_, cancel) = CancelSource::new();
    let script = Script::new(vec![
        vec![
            call("cp", "propose", r#"{"problem":"p","steps":["s1"]}"#),
            call("cl", "plan", r#"{"action":"start","index":1}"#),
            done("tool_calls"),
        ],
        answer("rejected"),
    ]);
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    rt.policy().set_workflow(Workflow::PlanExecute);
    rt.bridge.plan.seed(&["parent step".into()]);
    rt.policy().set_pre_approved(true);

    let ctx = ExecContext::new(rt.policy().clone());
    let reply = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"analyze","prompt":"try plan","subagent_type":"analyzer"}"#,
        )
        .await
        .unwrap();
    assert!(reply.starts_with("[agent: completed] rejected"), "{reply}");
    assert_eq!(rt.policy().workflow(), Workflow::PlanExecute);
    assert!(rt.policy().pre_approved());
    assert_eq!(rt.bridge.plan.snapshot().0[0].text, "parent step");
    {
        let reqs = script.requests.lock().unwrap();
        let prop_res = reqs[1]
            .messages
            .iter()
            .find(|m| m.tool_call_id == "cp")
            .unwrap();
        assert!(prop_res.content.contains("disabled"), "{prop_res:?}");
        let plan_res = reqs[1]
            .messages
            .iter()
            .find(|m| m.tool_call_id == "cl")
            .unwrap();
        assert!(
            plan_res.content.contains("permission denied"),
            "{plan_res:?}"
        );
    }

    // 2. Cancelling a PlanAnalyze child neither loosens child workflow nor mutates parent workflow.
    let (block_tx, mut block_rx) = mpsc::unbounded_channel();
    let mut rt = rt;
    rt.agent
        .set_lane(Lane::Provider(Arc::new(Block(block_tx))), "barrier")
        .unwrap();
    let (child_src, child_cancel) = CancelSource::new();
    let cancel_ctx = ExecContext::with_cancel(rt.policy().clone(), child_cancel);
    let task = tokio::spawn({
        let tools = rt.tools.clone();
        async move {
            tools
                .registry()
                .dispatch(
                    &cancel_ctx,
                    "agent",
                    r#"{"description":"blocked","prompt":"wait","subagent_type":"explore"}"#,
                )
                .await
                .unwrap()
        }
    });
    let sub_id = tokio::time::timeout(Duration::from_secs(5), block_rx.recv())
        .await
        .unwrap()
        .unwrap();
    child_src.cancel();
    let cancelled = task.await.unwrap();
    assert!(
        cancelled.starts_with("[agent: failed reason=canceled]"),
        "{cancelled}"
    );
    assert_eq!(rt.policy().workflow(), Workflow::PlanExecute);
    let sub_dir = paths.subagent_session_dir(&dir.0, &rt.id, &sub_id).unwrap();
    assert!(!sub_dir.join("transcript.jsonl").exists());
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn child_shell_runner_and_memory_snapshot_isolation() {
    use arbitrate_agent::hooks::{HookFuture, ProcessCommand, ProcessExecutor, ProcessOutput};
    use arbitrate_core::paths::canonical_project_root;
    use arbitrate_state::memory::{Entry, ProjectMemory};
    use arbitrate_tools::{bgjob::CaptureStatus, cancel::CancelSignal};
    use std::sync::Mutex;

    #[derive(Default)]
    struct CaptureExec(Mutex<Vec<(std::path::PathBuf, String)>>);
    impl ProcessExecutor for CaptureExec {
        fn run<'a>(
            &'a self,
            request: ProcessCommand,
            _: Option<&'a CancelSignal>,
        ) -> HookFuture<'a, ProcessOutput> {
            let is_syntax = request.args.first().is_some_and(|a| a == "-n");
            if !is_syntax
                && let Some((_, sid)) = request.env.iter().find(|(k, _)| k == "SEEK_SESSION_ID")
            {
                self.0
                    .lock()
                    .unwrap()
                    .push((request.cwd.clone(), sid.clone()));
            }
            Box::pin(async move {
                ProcessOutput {
                    status: CaptureStatus::Exited(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    cleanup_error: None,
                }
            })
        }
    }

    let dir = Dir::new();
    let cwd = canonical_project_root(&dir.0).unwrap();
    let home = cwd.join("home");
    init_git(&cwd, &home);
    let paths = Paths::from_root(&home);
    let user_hooks = paths.user_hooks_toml();
    std::fs::create_dir_all(user_hooks.parent().unwrap()).unwrap();
    std::fs::write(
        &user_hooks,
        "[[pre_prompt]]\nname = 'capture'\ncommand = 'echo ok'\n",
    )
    .unwrap();

    let project_mem = Arc::new(ProjectMemory::load_or_create(&paths, &cwd, 1_700_000_000).unwrap());
    project_mem
        .add(
            Entry::new("initial-rule", "seed rule", "first entry"),
            1_700_000_000,
        )
        .unwrap();

    let exec = Arc::new(CaptureExec::default());
    let script = Script::new(vec![
        answer("parent turn 1"),
        vec![
            call(
                "d1",
                "agent",
                r#"{"description":"isolated","prompt":"check hooks","isolation":"worktree"}"#,
            ),
            done("tool_calls"),
        ],
        answer("child done"),
        answer("parent turn 2"),
        answer("parent turn 3"),
    ]);

    let mut b =
        SessionBuilder::new(&paths, &cwd, script.config(), Preference::Yolo, "date").unwrap();
    b.executor = exec.clone();
    b.memory.project = Some(project_mem.clone());
    b.memory.clock = Arc::new(|| 1_700_000_000);
    let (_, cancel) = CancelSource::new();
    let rt = b.start(create(&paths), &cancel).await.unwrap();

    // Parent Turn 1 snapshots `initial-rule`.
    run(&rt.agent, "p1").await;
    // Add `added-later` before child runs.
    project_mem
        .add(
            Entry::new("added-later", "second rule", "delta entry"),
            1_700_000_010,
        )
        .unwrap();

    // Parent Turn 2 spawns worktree child, then Turn 3 checks parent delta.
    run(&rt.agent, "p2").await;
    run(&rt.agent, "p3").await;

    let reqs = script.requests.lock().unwrap();
    assert_eq!(reqs.len(), 5);
    let child_req = &reqs[2];
    assert!(
        child_req
            .messages
            .iter()
            .any(|m| m.content.contains("memory.index")
                && m.content.contains("initial-rule")
                && m.content.contains("added-later")),
        "{:?}",
        child_req.messages
    );
    let parent_t3 = &reqs[4];
    assert!(
        parent_t3
            .messages
            .iter()
            .any(|m| m.content.contains("memory.delta") && m.content.contains("added-later")),
        "child snapshot must not mutate parent snapshot: {:?}",
        parent_t3.messages
    );

    let list = rt
        .subagents
        .as_ref()
        .unwrap()
        .list_project(ListFilter::default())
        .await
        .unwrap();
    assert_eq!(list.subagents.len(), 1);
    let sub_sid = &list.subagents[0].sub_sid;
    let wt_path = list.subagents[0].worktree_path.as_ref().unwrap();

    let captured = exec.0.lock().unwrap();
    assert!(
        captured
            .iter()
            .any(|(hook_cwd, sid)| hook_cwd == &cwd && sid == &rt.id),
        "{captured:?}"
    );
    assert!(
        captured
            .iter()
            .any(|(hook_cwd, sid)| hook_cwd == wt_path && sid == sub_sid && hook_cwd != &cwd),
        "child ShellRunner must receive child cwd & sub_sid: {captured:?}"
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn cross_lane_memory_observe_drains_without_rerunning_gc() {
    use arbitrate_agent::distill::{ChatClient, ChatFuture, Distiller};
    use arbitrate_core::types::{ChatResponse, Choice, Message};
    use arbitrate_deepseek::wire::ChatRequest as DeepSeekChatRequest;
    use arbitrate_state::memory::{Entry, ProjectMemory};
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    struct AcceptDistill {
        calls: AtomicUsize,
        filtered: Arc<tokio::sync::Notify>,
    }
    impl ChatClient for AcceptDistill {
        fn chat<'a>(&'a self, _: &'a DeepSeekChatRequest) -> ChatFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let filtered = self.filtered.clone();
            Box::pin(async move {
                filtered.notify_one();
                Ok(ChatResponse {
                    choices: vec![Choice {
                        index: 0,
                        message: Message {
                            role: "assistant".into(),
                            content: r#"{"decision":"ACCEPT"}"#.into(),
                            ..Message::default()
                        },
                        finish_reason: "stop".into(),
                    }],
                    ..ChatResponse::default()
                })
            })
        }
    }

    struct ObserveChildProvider {
        step: AtomicUsize,
        filtered: Arc<tokio::sync::Notify>,
        project: Arc<ProjectMemory>,
    }
    impl arbitrate_llm::Provider for ObserveChildProvider {
        fn name(&self) -> &str {
            "observe-child"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a arbitrate_llm::ChatRequest,
            _: watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let filtered = self.filtered.clone();
            let project = self.project.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let events = match n {
                        0 => answer("explore ok"),
                        1 => vec![
                            call(
                                "obs1",
                                "memory_observe",
                                r#"{"name":"child-insight","tagline":"from cross-lane","content":"persisted by child queue"}"#,
                            ),
                            done("tool_calls"),
                        ],
                        _ => {
                            filtered.notified().await;
                            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                            while !project.entries().iter().any(|e| e.name == "child-insight") {
                                assert!(
                                    tokio::time::Instant::now() < deadline,
                                    "child observation never committed"
                                );
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                            assert!(project.load_observe_stats().unwrap().is_none());
                            answer("observed ok")
                        }
                    };
                    for ev in events {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let clock_secs = Arc::new(AtomicI64::new(1_000_000_000));
    let clock_read = clock_secs.clone();
    let project_mem =
        Arc::new(ProjectMemory::load_or_create(&paths, &dir.0, 1_000_000_000).unwrap());
    let old_entry = Entry::new("old-unpinned", "stale test", "created at t0");
    project_mem.add(old_entry, 1_000_000_000).unwrap();

    let filtered = Arc::new(tokio::sync::Notify::new());
    let distill_client = Arc::new(AcceptDistill {
        calls: AtomicUsize::new(0),
        filtered: filtered.clone(),
    });
    let ds_unused = arbitrate_deepseek::Client::with_options(
        "test".into(),
        "http://127.0.0.1:1".parse().unwrap(),
        Duration::from_secs(2),
        reqwest::Client::builder().no_proxy(),
    )
    .unwrap();
    let child_provider = Arc::new(ObserveChildProvider {
        step: AtomicUsize::new(0),
        filtered,
        project: project_mem.clone(),
    });

    let mut b = SessionBuilder::new(
        &paths,
        &dir.0,
        arbitrate_agent::AgentConfig::new(Lane::DeepSeek(Arc::new(ds_unused)), ""),
        Preference::Yolo,
        "date",
    )
    .unwrap();
    b.routes.opencode = Some(Lane::Provider(child_provider));
    b.memory.project = Some(project_mem.clone());
    b.memory.distiller = Some(Arc::new(Distiller::new(distill_client.clone())));
    b.memory.clock = Arc::new(move || clock_read.load(Ordering::SeqCst));

    let (_, cancel) = CancelSource::new();
    let rt = b.start(create(&paths), &cancel).await.unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    // Advance clock well past GC grace/staleness thresholds.
    clock_secs.store(1_000_000_000 + 100 * 86_400, Ordering::SeqCst);

    // 1. Child without `memory_observe` (explore) starts no queue and does not run GC.
    let res1 = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"explore","prompt":"read","subagent_type":"explore","provider":"opencode"}"#,
        )
        .await
        .unwrap();
    assert!(res1.starts_with("[agent: completed] explore ok"), "{res1}");
    assert!(project_mem.load_observe_stats().unwrap().is_none());
    assert_eq!(distill_client.calls.load(Ordering::SeqCst), 0);

    // 2. Cross-lane child with `memory_observe` commits to disk & drains on exit without rerunning GC.
    let res2 = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"observe","prompt":"record insight","provider":"opencode"}"#,
        )
        .await
        .unwrap();
    assert!(res2.starts_with("[agent: completed] observed ok"), "{res2}");
    assert_eq!(distill_client.calls.load(Ordering::SeqCst), 1);

    let reloaded = ProjectMemory::load_or_create(&paths, &dir.0, 1_000_000_000).unwrap();
    assert!(
        reloaded.entries().iter().any(|e| e.name == "child-insight"),
        "{:?}",
        reloaded.entries()
    );
    let old = reloaded
        .entries()
        .into_iter()
        .find(|e| e.name == "old-unpinned")
        .unwrap();
    assert_eq!(old.stale_since, None, "child must not rerun project GC");
    let stats = reloaded.load_observe_stats().unwrap().unwrap();
    assert_eq!(stats.sessions_observed, 1);
    assert_eq!(stats.candidates_seen, 1);
    assert_eq!(stats.candidates_saved, 1);
    assert!(rt.shutdown().await.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn parent_child_and_sibling_background_jobs_and_lsp_are_isolated() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    std::fs::write(dir.0.join("main.go"), "package main\nfunc main() {}\n").unwrap();
    let (_, cancel) = CancelSource::new();
    let script = Script::new(vec![
        // Child 1: cannot see parent's bg-1, starts its own bg-1, runs references, exits without killing its bg-1.
        vec![
            call("c1-mon", "monitor", r#"{"job":"bg-1"}"#),
            call(
                "c1-bash",
                "bash",
                r#"{"command":"printf CHILD1; exec /bin/sleep 30","run_in_background":true}"#,
            ),
            call(
                "c1-lsp",
                "references",
                r#"{"file":"main.go","line":2,"symbol":"main"}"#,
            ),
            done("tool_calls"),
        ],
        answer("child1 done"),
        // Sibling Child 2: cannot see parent's or Child 1's bg-1.
        vec![
            call("c2-mon", "monitor", r#"{"job":"bg-1"}"#),
            done("tool_calls"),
        ],
        answer("child2 done"),
    ]);
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());
    let reg = rt.tools.registry();

    let started = reg
        .dispatch(
            &ctx,
            "bash",
            r#"{"command":"printf PARENT_READY; exec /bin/sleep 30","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(started.contains("bg-1"), "{started}");
    let ready = reg
        .dispatch(
            &ctx,
            "monitor",
            r#"{"job":"bg-1","action":"wait","until_regex":"PARENT_READY","timeout_ms":3000}"#,
        )
        .await
        .unwrap();
    assert!(ready.contains("PARENT_READY"), "{ready}");
    let lsp_before = reg
        .dispatch(
            &ctx,
            "references",
            r#"{"file":"main.go","line":2,"symbol":"main"}"#,
        )
        .await
        .unwrap();
    assert!(!lsp_before.contains("closed"), "{lsp_before}");

    let c1 = reg.dispatch(&ctx, "agent", INPUT).await.unwrap();
    assert!(c1.starts_with("[agent: completed] child1 done"), "{c1}");
    let c2 = reg.dispatch(&ctx, "agent", INPUT).await.unwrap();
    assert!(c2.starts_with("[agent: completed] child2 done"), "{c2}");

    {
        let reqs = script.requests.lock().unwrap();
        let c1_mon = reqs[1]
            .messages
            .iter()
            .find(|m| m.tool_call_id == "c1-mon")
            .unwrap();
        assert!(c1_mon.content.contains("unknown"), "{c1_mon:?}");
        let c2_mon = reqs[3]
            .messages
            .iter()
            .find(|m| m.tool_call_id == "c2-mon")
            .unwrap();
        assert!(c2_mon.content.contains("unknown"), "{c2_mon:?}");
    }

    // Parent job and parent LSP remain alive after child shutdowns.
    let poll = reg
        .dispatch(&ctx, "monitor", r#"{"job":"bg-1"}"#)
        .await
        .unwrap();
    assert!(poll.contains("running"), "{poll}");
    let lsp_after = reg
        .dispatch(
            &ctx,
            "references",
            r#"{"file":"main.go","line":2,"symbol":"main"}"#,
        )
        .await
        .unwrap();
    assert!(!lsp_after.contains("closed"), "{lsp_after}");
    let killed = reg
        .dispatch(&ctx, "monitor", r#"{"job":"bg-1","action":"kill"}"#)
        .await
        .unwrap();
    assert!(
        killed.contains("killed") || killed.contains("stopped"),
        "{killed}"
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn missing_agent_end_with_assistant_message_and_blank_summaries_fail_as_spawn_error() {
    use arbitrate_llm::{Event, ProviderError};

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    std::fs::write(dir.0.join("note.txt"), "hello").unwrap();
    let (_, cancel) = CancelSource::new();
    let script = Script::new(vec![
        // Child 1: Turn 1 produces an assistant message with tool call; Turn 2 errors without AgentEnd.
        vec![
            arbitrate_llm::Event::TextDelta("partial assistant".into()),
            call("r1", "read", r#"{"path":"note.txt"}"#),
            done("tool_calls"),
        ],
        vec![Event::ErrorEvent(ProviderError::InvalidStream(
            "mid-stream abort",
        ))],
        // Child 2: empty response (retried once by Agent).
        vec![done("stop")],
        vec![done("stop")],
        // Child 3: whitespace-only summary.
        vec![
            arbitrate_llm::Event::TextDelta("   \n\t  ".into()),
            done("stop"),
        ],
    ]);
    let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Deny, "date")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    for case in ["partial-no-end", "empty", "whitespace"] {
        let out = rt
            .tools
            .registry()
            .dispatch(&ctx, "agent", INPUT)
            .await
            .unwrap();
        assert!(
            out.starts_with("[agent: failed reason=spawn_error]"),
            "{case}: {out}"
        );
    }
    let list = rt
        .subagents
        .as_ref()
        .unwrap()
        .list_project(ListFilter::default())
        .await
        .unwrap();
    assert_eq!(list.subagents.len(), 3);
    assert!(
        list.subagents
            .iter()
            .all(|s| s.status == Status::Failed && s.reason.as_deref() == Some("spawn_error"))
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn mixed_route_usd_costs_web_search_flat_fee_cross_tier_lock_and_partial_failure_retention() {
    use arbitrate_core::pricing::{self, Tier};
    use arbitrate_core::types::Usage;
    use arbitrate_llm::{Event, ProviderError, TurnDone};
    use std::sync::atomic::AtomicI64;

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    std::fs::write(dir.0.join("f.txt"), "content").unwrap();

    let usage_json = |p: i64, c: i64, hit: i64, miss: i64| {
        serde_json::json!({
            "prompt_tokens": p,
            "completion_tokens": c,
            "total_tokens": p + c,
            "prompt_cache_hit_tokens": hit,
            "prompt_cache_miss_tokens": miss,
        })
    };
    let sse_text = |text: &str, u: serde_json::Value| {
        let chunk = serde_json::json!({
            "choices": [{"delta": {"content": text}, "finish_reason": "stop"}],
            "usage": u,
        });
        http::sse(&format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    };
    let sse_ws = |u: serde_json::Value| {
        let chunk = serde_json::json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "ws-call",
                        "type": "function",
                        "function": {"name": "web_search", "arguments": r#"{"query":"arbitrate"}"#}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": u,
        });
        http::sse(&format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    };

    let u_p1 = Usage {
        prompt_tokens: 1000,
        prompt_cache_hit_tokens: 400,
        prompt_cache_miss_tokens: 600,
        completion_tokens: 200,
        total_tokens: 1200,
    };
    let u_ds1_a = Usage {
        prompt_tokens: 500,
        prompt_cache_hit_tokens: 100,
        prompt_cache_miss_tokens: 400,
        completion_tokens: 100,
        total_tokens: 600,
    };
    let u_ds1_b = Usage {
        prompt_tokens: 700,
        prompt_cache_hit_tokens: 500,
        prompt_cache_miss_tokens: 200,
        completion_tokens: 150,
        total_tokens: 850,
    };
    let u_ds2 = Usage {
        prompt_tokens: 800,
        prompt_cache_hit_tokens: 200,
        prompt_cache_miss_tokens: 600,
        completion_tokens: 300,
        total_tokens: 1100,
    };

    let ds_server = http::MockHttp::start_with(move |req| {
        if req.path == "/v1/tools/search" {
            return http::Reply::Json {
                status: 200,
                body: serde_json::json!({
                    "results": [{"title": "Hit", "url": "https://example.com", "snippet": "sn", "summary": "sum"}]
                })
                .to_string(),
            };
        }
        static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        match TURN.fetch_add(1, Ordering::SeqCst) {
            0 => sse_text("parent turn 1", usage_json(1000, 200, 400, 600)),
            1 => sse_ws(usage_json(500, 100, 100, 400)),
            2 => sse_text("ds1 after search", usage_json(700, 150, 500, 200)),
            _ => sse_text("ds2 offpeak", usage_json(800, 300, 200, 600)),
        }
    });

    let glm_script = Script::new(vec![vec![
        Event::TextDelta("glm done".into()),
        Event::TurnDone(TurnDone {
            finish_reason: "stop".into(),
            input_tokens: 900,
            output_tokens: 250,
            cached_input_tokens: 300,
        }),
    ]]);
    let u_glm = Usage {
        prompt_tokens: 900,
        prompt_cache_hit_tokens: 300,
        prompt_cache_miss_tokens: 600,
        completion_tokens: 250,
        total_tokens: 1150,
    };

    let oc_cancel_source = Arc::new(Mutex::new(None::<CancelSource>));
    let oc_cancel_trigger = oc_cancel_source.clone();
    struct OcMixedProvider {
        step: AtomicUsize,
        cancel_source: Arc<Mutex<Option<CancelSource>>>,
    }
    impl arbitrate_llm::Provider for OcMixedProvider {
        fn name(&self) -> &str {
            "oc-mixed"
        }
        fn chat_stream<'a>(
            &'a self,
            _: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            let cancel_source = self.cancel_source.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    match n {
                        // Child 4: normal OpenCode completion
                        0 => {
                            let _ = tx.send(Event::TextDelta("oc done".into())).await;
                            let _ = tx
                                .send(Event::TurnDone(TurnDone {
                                    finish_reason: "stop".into(),
                                    input_tokens: 600,
                                    output_tokens: 120,
                                    cached_input_tokens: 200,
                                }))
                                .await;
                        }
                        // Child 5: Turn 1 commits tool call, Turn 2 fails
                        1 => {
                            let _ = tx.send(call("r1", "read", r#"{"path":"f.txt"}"#)).await;
                            let _ = tx
                                .send(Event::TurnDone(TurnDone {
                                    finish_reason: "tool_calls".into(),
                                    input_tokens: 400,
                                    output_tokens: 80,
                                    cached_input_tokens: 100,
                                }))
                                .await;
                        }
                        2 => {
                            let _ = tx
                                .send(Event::ErrorEvent(ProviderError::InvalidStream(
                                    "turn 2 boom",
                                )))
                                .await;
                        }
                        // Child 6: Turn 1 commits tool call, Turn 2 cancels
                        3 => {
                            let _ = tx.send(call("r2", "read", r#"{"path":"f.txt"}"#)).await;
                            let _ = tx
                                .send(Event::TurnDone(TurnDone {
                                    finish_reason: "tool_calls".into(),
                                    input_tokens: 300,
                                    output_tokens: 60,
                                    cached_input_tokens: 50,
                                }))
                                .await;
                        }
                        _ => {
                            if let Some(src) = cancel_source.lock().unwrap().take() {
                                src.cancel();
                            }
                            std::future::pending::<()>().await;
                        }
                    }
                });
                Ok(rx)
            })
        }
    }
    let oc_provider = Arc::new(OcMixedProvider {
        step: AtomicUsize::new(0),
        cancel_source: oc_cancel_trigger,
    });
    let u_oc1 = Usage {
        prompt_tokens: 600,
        prompt_cache_hit_tokens: 200,
        prompt_cache_miss_tokens: 400,
        completion_tokens: 120,
        total_tokens: 720,
    };
    let u_oc_fail_t1 = Usage {
        prompt_tokens: 400,
        prompt_cache_hit_tokens: 100,
        prompt_cache_miss_tokens: 300,
        completion_tokens: 80,
        total_tokens: 480,
    };
    let u_oc_cancel_t1 = Usage {
        prompt_tokens: 300,
        prompt_cache_hit_tokens: 50,
        prompt_cache_miss_tokens: 250,
        completion_tokens: 60,
        total_tokens: 360,
    };

    // Start at Beijing peak (2026-06-01T10:00+08:00 = 1780279200).
    let clock_secs = Arc::new(AtomicI64::new(1_780_279_200));
    let clock_read = clock_secs.clone();
    let mut cfg = http::deep(&ds_server);
    cfg.model = "deepseek-flash".into();
    let mut b = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Yolo, "date").unwrap();
    b.memory.clock = Arc::new(move || clock_read.load(Ordering::SeqCst));
    b.routes.glm = Some(Lane::Provider(glm_script));
    b.routes.opencode = Some(Lane::Provider(oc_provider));

    let (_, cancel) = CancelSource::new();
    let rt = b.start(create(&paths), &cancel).await.unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    // Peak phase: parent Turn 1 + DeepSeek child 1 (with 1x web_search).
    run(&rt.agent, "peak parent").await;
    let r_ds1 = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    assert!(
        r_ds1.starts_with("[agent: completed] ds1 after search"),
        "{r_ds1}"
    );

    let expected_peak = pricing::cost("deepseek-flash", Tier::Standard, &u_p1)
        + pricing::cost("deepseek-flash", Tier::Standard, &u_ds1_a)
        + pricing::cost("deepseek-flash", Tier::Standard, &u_ds1_b)
        + pricing::search_cost(1);
    assert!((rt.tracker.cumulative_cost() - expected_peak).abs() < 1e-12);

    // Cross into Beijing off-peak (2026-06-02T00:00+08:00 = 1780329600).
    clock_secs.store(1_780_329_600, Ordering::SeqCst);

    let r_ds2 = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    assert!(
        r_ds2.starts_with("[agent: completed] ds2 offpeak"),
        "{r_ds2}"
    );

    let r_glm = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"glm","prompt":"p","provider":"glm"}"#,
        )
        .await
        .unwrap();
    assert!(r_glm.starts_with("[agent: completed] glm done"), "{r_glm}");

    let r_oc1 = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"oc1","prompt":"p","provider":"opencode"}"#,
        )
        .await
        .unwrap();
    assert!(r_oc1.starts_with("[agent: completed] oc done"), "{r_oc1}");

    let r_oc_fail = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"oc-fail","prompt":"p","provider":"opencode"}"#,
        )
        .await
        .unwrap();
    assert!(
        r_oc_fail.starts_with("[agent: failed reason=spawn_error]"),
        "{r_oc_fail}"
    );

    let (c_src, c_sig) = CancelSource::new();
    *oc_cancel_source.lock().unwrap() = Some(c_src);
    let cancel_ctx = ExecContext::with_cancel(rt.policy().clone(), c_sig);
    let r_oc_cancel = rt
        .tools
        .registry()
        .dispatch(
            &cancel_ctx,
            "agent",
            r#"{"description":"oc-cancel","prompt":"p","provider":"opencode"}"#,
        )
        .await
        .unwrap();
    assert!(
        r_oc_cancel.starts_with("[agent: failed reason=canceled]"),
        "{r_oc_cancel}"
    );

    let expected_total = expected_peak
        + pricing::cost("deepseek-flash", Tier::OffPeak, &u_ds2)
        + pricing::cost("glm-5.3", Tier::OffPeak, &u_glm)
        + pricing::cost("deepseek-v4.1-flash", Tier::OffPeak, &u_oc1)
        + pricing::cost("deepseek-v4.1-flash", Tier::OffPeak, &u_oc_fail_t1)
        + pricing::cost("deepseek-v4.1-flash", Tier::OffPeak, &u_oc_cancel_t1);
    assert!(
        (rt.tracker.cumulative_cost() - expected_total).abs() < 1e-12,
        "expected {expected_total}, got {}",
        rt.tracker.cumulative_cost()
    );

    let mut expected_usage = Usage::default();
    for u in [
        u_p1,
        u_ds1_a,
        u_ds1_b,
        u_ds2,
        u_glm,
        u_oc1,
        u_oc_fail_t1,
        u_oc_cancel_t1,
    ] {
        expected_usage += u;
    }
    assert_eq!(rt.tracker.cumulative(), expected_usage);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn non_git_rejects_worktree_without_fallback_and_cancelled_worktree_settles_with_keep() {
    // 1. Non-git directory rejects isolation="worktree" without falling back to parent cwd.
    {
        let dir = Dir::new();
        let paths = Paths::from_root(dir.0.join("home"));
        let script = Script::new(vec![]);
        let rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date")
            .unwrap()
            .start(create(&paths), &CancelSource::new().1)
            .await
            .unwrap();
        let ctx = ExecContext::new(rt.policy().clone());
        let res = rt
            .tools
            .registry()
            .dispatch(
                &ctx,
                "agent",
                r#"{"description":"nongit","prompt":"run","isolation":"worktree"}"#,
            )
            .await
            .unwrap();
        assert!(
            res.starts_with("[agent: failed reason=spawn_error]"),
            "{res}"
        );
        assert!(script.requests.lock().unwrap().is_empty());
        assert!(!paths.subagents_index(&dir.0).exists());
        assert!(rt.shutdown().await.is_empty());
    }

    // 2. Cancelled worktree tasks settle with independent signal using `keep` (dirty kept, clean removed).
    {
        use std::sync::atomic::Ordering;

        struct DirtyThenCancel {
            step: AtomicUsize,
            cancel_src: Arc<std::sync::Mutex<Option<CancelSource>>>,
        }
        impl arbitrate_llm::Provider for DirtyThenCancel {
            fn name(&self) -> &str {
                "dirty-cancel"
            }
            fn chat_stream<'a>(
                &'a self,
                _: &'a arbitrate_llm::ChatRequest,
                _: tokio::sync::watch::Receiver<bool>,
            ) -> arbitrate_llm::ProviderFuture<'a> {
                let n = self.step.fetch_add(1, Ordering::SeqCst);
                let cancel_src = self.cancel_src.clone();
                Box::pin(async move {
                    let (tx, rx) = mpsc::channel(4);
                    tokio::spawn(async move {
                        if n == 0 {
                            let _ = tx
                                .send(call(
                                    "w1",
                                    "write",
                                    r#"{"path":"dirty.txt","content":"keep me"}"#,
                                ))
                                .await;
                            let _ = tx.send(done("tool_calls")).await;
                        } else {
                            if let Some(src) = cancel_src.lock().unwrap().take() {
                                src.cancel();
                            }
                            std::future::pending::<()>().await;
                        }
                    });
                    Ok(rx)
                })
            }
        }

        let dir = Dir::new();
        let home = dir.0.join("home");
        init_git(&dir.0, &home);
        let paths = Paths::from_root(&home);
        let trigger = Arc::new(std::sync::Mutex::new(None::<CancelSource>));
        let provider = Arc::new(DirtyThenCancel {
            step: AtomicUsize::new(0),
            cancel_src: trigger.clone(),
        });
        let mut cfg = arbitrate_agent::AgentConfig::new(Lane::Provider(provider), "model");
        cfg.retry_backoff = Duration::ZERO;

        let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Yolo, "date")
            .unwrap()
            .start(create(&paths), &CancelSource::new().1)
            .await
            .unwrap();

        // Dirty cancelled worktree -> kept.
        let (dirty_src, dirty_sig) = CancelSource::new();
        *trigger.lock().unwrap() = Some(dirty_src);
        let dirty_ctx = ExecContext::with_cancel(rt.policy().clone(), dirty_sig);
        let dirty_res = rt
            .tools
            .registry()
            .dispatch(
                &dirty_ctx,
                "agent",
                r#"{"description":"dirty-cancel","prompt":"write then cancel","isolation":"worktree"}"#,
            )
            .await
            .unwrap();
        assert!(
            dirty_res.starts_with("[agent: failed reason=canceled]"),
            "{dirty_res}"
        );
        assert!(
            dirty_res.contains("\n— worktree:") && dirty_res.contains("1 changes)"),
            "{dirty_res}"
        );

        // Clean cancelled worktree -> cleaned.
        let (clean_src, clean_sig) = CancelSource::new();
        *trigger.lock().unwrap() = Some(clean_src);
        let clean_ctx = ExecContext::with_cancel(rt.policy().clone(), clean_sig);
        let clean_res = rt
            .tools
            .registry()
            .dispatch(
                &clean_ctx,
                "agent",
                r#"{"description":"clean-cancel","prompt":"cancel immediately","isolation":"worktree"}"#,
            )
            .await
            .unwrap();
        assert!(
            clean_res.starts_with("[agent: failed reason=canceled]"),
            "{clean_res}"
        );
        assert!(!clean_res.contains("worktree:"), "{clean_res}");

        let list = rt
            .subagents
            .as_ref()
            .unwrap()
            .list_project(ListFilter::default())
            .await
            .unwrap();
        let dirty_row = list
            .subagents
            .iter()
            .find(|r| r.description == "dirty-cancel")
            .unwrap();
        let clean_row = list
            .subagents
            .iter()
            .find(|r| r.description == "clean-cancel")
            .unwrap();
        assert_eq!(dirty_row.status, Status::Failed);
        assert_eq!(dirty_row.reason.as_deref(), Some("canceled"));
        assert_eq!(clean_row.status, Status::Failed);
        assert_eq!(clean_row.reason.as_deref(), Some("canceled"));
        let dirty_path = dirty_row.worktree_path.as_ref().unwrap();
        let clean_path = clean_row.worktree_path.as_ref().unwrap();
        assert_eq!(
            std::fs::read_to_string(dirty_path.join("dirty.txt")).unwrap(),
            "keep me"
        );
        assert!(!clean_path.exists());
        assert!(rt.shutdown().await.is_empty());
    }
}

#[tokio::test]
async fn concurrent_out_of_order_children_pair_tool_call_ids_in_call_order() {
    use std::sync::Mutex;
    use tokio::sync::Notify;

    struct OrderedTestProvider {
        parent_requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
        fast_done: Arc<Notify>,
        medium_done: Arc<Notify>,
    }
    impl arbitrate_llm::Provider for OrderedTestProvider {
        fn name(&self) -> &str {
            "out-of-order"
        }
        fn chat_stream<'a>(
            &'a self,
            req: &'a arbitrate_llm::ChatRequest,
            _: tokio::sync::watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let user = req
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let has_tool = req.messages.iter().any(|m| m.role == "tool");
            let is_parent = user.contains("run three");
            if is_parent {
                self.parent_requests.lock().unwrap().push(req.clone());
            }
            let fast_done = self.fast_done.clone();
            let medium_done = self.medium_done.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    let events = if is_parent && !has_tool {
                        vec![
                            call(
                                "call-1",
                                "agent",
                                r#"{"description":"first","prompt":"child-slow"}"#,
                            ),
                            call(
                                "call-2",
                                "agent",
                                r#"{"description":"second","prompt":"child-medium"}"#,
                            ),
                            call(
                                "call-3",
                                "agent",
                                r#"{"description":"third","prompt":"child-fast"}"#,
                            ),
                            done("tool_calls"),
                        ]
                    } else if is_parent {
                        answer("parent all paired")
                    } else if user.contains("child-fast") {
                        fast_done.notify_one();
                        answer("fast-result")
                    } else if user.contains("child-medium") {
                        fast_done.notified().await;
                        medium_done.notify_one();
                        answer("medium-result")
                    } else {
                        medium_done.notified().await;
                        answer("slow-result")
                    };
                    for ev in events {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let provider = Arc::new(OrderedTestProvider {
        parent_requests: Mutex::new(Vec::new()),
        fast_done: Arc::new(Notify::new()),
        medium_done: Arc::new(Notify::new()),
    });
    let mut cfg = arbitrate_agent::AgentConfig::new(Lane::Provider(provider.clone()), "model");
    cfg.retry_backoff = Duration::ZERO;
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Deny, "date")
        .unwrap()
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();

    run(&rt.agent, "run three").await;
    let reqs = provider.parent_requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let tool_msgs: Vec<_> = reqs[1]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .collect();
    assert_eq!(tool_msgs.len(), 3);
    assert_eq!(tool_msgs[0].tool_call_id, "call-1");
    assert!(
        tool_msgs[0]
            .content
            .starts_with("[agent: completed] slow-result")
    );
    assert_eq!(tool_msgs[1].tool_call_id, "call-2");
    assert!(
        tool_msgs[1]
            .content
            .starts_with("[agent: completed] medium-result")
    );
    assert_eq!(tool_msgs[2].tool_call_id, "call-3");
    assert!(
        tool_msgs[2]
            .content
            .starts_with("[agent: completed] fast-result")
    );
    assert!(rt.shutdown().await.is_empty());
}

async fn wait_for_pending_notices(
    manager: &arbitrate_agent::subagent::Manager,
    wake_rx: &mut mpsc::UnboundedReceiver<()>,
    target: usize,
) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while manager.pending_done_count() < target {
            wake_rx
                .recv()
                .await
                .expect("wake channel closed before notice arrived");
        }
    })
    .await
    .expect("timed out waiting for background notice");
}

#[tokio::test]
async fn background_subagent_full_turn_delivery_and_parent_turn_cancel_isolation() {
    use tokio::sync::Notify;

    struct BgE2eProvider {
        parent_requests: Mutex<Vec<arbitrate_llm::ChatRequest>>,
        child_entered: Arc<Notify>,
        child_release: Arc<Notify>,
        turn2_entered: Arc<Notify>,
        parent_step: AtomicUsize,
    }
    impl arbitrate_llm::Provider for BgE2eProvider {
        fn name(&self) -> &str {
            "bg-e2e"
        }
        fn chat_stream<'a>(
            &'a self,
            req: &'a arbitrate_llm::ChatRequest,
            mut cancel: watch::Receiver<bool>,
        ) -> arbitrate_llm::ProviderFuture<'a> {
            let is_child = req
                .messages
                .iter()
                .any(|m| m.role == "user" && m.content.starts_with("child work"));
            if !is_child {
                self.parent_requests.lock().unwrap().push(req.clone());
                let step = self.parent_step.fetch_add(1, Ordering::SeqCst);
                let turn2_entered = self.turn2_entered.clone();
                return Box::pin(async move {
                    let (tx, rx) = mpsc::channel(4);
                    tokio::spawn(async move {
                        match step {
                            0 => {
                                let _ = tx
                                    .send(call(
                                        "bg1",
                                        "agent",
                                        r#"{"description":"bg-job","prompt":"child work","run_in_background":true}"#,
                                    ))
                                    .await;
                                let _ = tx.send(done("tool_calls")).await;
                            }
                            1 => {
                                for ev in answer("parent turn 1 done") {
                                    let _ = tx.send(ev).await;
                                }
                            }
                            2 => {
                                turn2_entered.notify_one();
                                while !*cancel.borrow() {
                                    if cancel.changed().await.is_err() {
                                        break;
                                    }
                                }
                            }
                            _ => {
                                for ev in answer("parent saw bg") {
                                    let _ = tx.send(ev).await;
                                }
                            }
                        }
                    });
                    Ok(rx)
                });
            }

            let child_entered = self.child_entered.clone();
            let child_release = self.child_release.clone();
            Box::pin(async move {
                let (tx, rx) = mpsc::channel(4);
                tokio::spawn(async move {
                    child_entered.notify_one();
                    child_release.notified().await;
                    for ev in answer("bg result") {
                        let _ = tx.send(ev).await;
                    }
                });
                Ok(rx)
            })
        }
    }

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let child_entered = Arc::new(Notify::new());
    let child_release = Arc::new(Notify::new());
    let turn2_entered = Arc::new(Notify::new());
    let provider = Arc::new(BgE2eProvider {
        parent_requests: Mutex::new(Vec::new()),
        child_entered: child_entered.clone(),
        child_release: child_release.clone(),
        turn2_entered: turn2_entered.clone(),
        parent_step: AtomicUsize::new(0),
    });
    let mut cfg = arbitrate_agent::AgentConfig::new(Lane::Provider(provider.clone()), "model");
    cfg.retry_backoff = Duration::ZERO;

    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut b = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Deny, "date").unwrap();
    b.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));
    let rt = b
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let manager = rt.subagents.as_ref().unwrap().clone();

    // Parent Turn 1 spawns background child and returns immediately.
    run(&rt.agent, "start bg").await;
    tokio::time::timeout(Duration::from_secs(5), child_entered.notified())
        .await
        .unwrap();
    assert_eq!(manager.active_count(), 1);
    assert_eq!(manager.pending_done_count(), 0);
    assert!(wake_rx.try_recv().is_ok());

    {
        let reqs = provider.parent_requests.lock().unwrap();
        let tool_msg = reqs[1]
            .messages
            .iter()
            .find(|m| m.tool_call_id == "bg1")
            .unwrap();
        assert!(
            tool_msg
                .content
                .starts_with("[agent: background started sub-sid="),
            "{}",
            tool_msg.content
        );
    }

    // Cancelling parent Turn 2 (Esc) must NOT kill the running background subagent.
    let (_t2_src, t2_sig) = CancelSource::new();
    let mut t2_rx = rt.agent.prompt("turn 2 to cancel", t2_sig).unwrap();
    tokio::time::timeout(Duration::from_secs(5), turn2_entered.notified())
        .await
        .unwrap();
    rt.agent.control().cancel();
    while t2_rx.recv().await.is_some() {}
    rt.agent.wait_idle().await;
    assert_eq!(manager.active_count(), 1);

    // Release background child and wait deterministically for notice enqueue.
    child_release.notify_one();
    wait_for_pending_notices(&manager, &mut wake_rx, 1).await;
    assert_eq!(manager.active_count(), 0);
    let notice = manager.latest_pending_notice().unwrap();
    assert_eq!(notice.status, "completed");
    assert!(
        notice
            .summary
            .starts_with("[agent: background done sub-sid="),
        "{}",
        notice.summary
    );

    // Next parent turn injects `<context>\n...\n</context>` and marks notified.
    run(&rt.agent, "check bg result").await;
    assert_eq!(manager.pending_done_count(), 0);
    {
        let reqs = provider.parent_requests.lock().unwrap();
        let last_req = reqs.last().unwrap();
        let ctx_msg = last_req
            .messages
            .iter()
            .find(|m| {
                m.role == "user" && m.content.starts_with("<context>\n[agent: background done")
            })
            .expect("background notice must be injected as <context> user message");
        assert!(ctx_msg.content.contains("bg result"));
        assert!(ctx_msg.content.ends_with("\n</context>"));
    }
    let list = manager.list_project(ListFilter::default()).await.unwrap();
    assert_eq!(list.subagents.len(), 1);
    assert_eq!(list.subagents[0].status, Status::Completed);
    assert!(list.subagents[0].notified);
    assert_eq!(rt.tracker.cumulative().total_tokens, 28);
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn background_route_provider_and_invalid_route_rejected() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let parent_script = Script::new(vec![answer("parent saw routed")]);
    let glm_script = Script::new(vec![answer("glm bg ok")]);

    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut builder = SessionBuilder::new(
        &paths,
        &dir.0,
        parent_script.config(),
        Preference::Deny,
        "date",
    )
    .unwrap();
    builder.routes.glm = Some(Lane::Provider(glm_script.clone()));
    builder.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));
    let rt = builder
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let manager = rt.subagents.as_ref().unwrap().clone();
    let ctx = ExecContext::new(rt.policy().clone());

    let bad = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"bad-route","prompt":"p","provider":"unknown","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(
        bad.starts_with("[agent: failed reason=spawn_error]"),
        "{bad}"
    );
    assert!(!paths.subagents_index(&dir.0).exists());

    let ok = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"glm-route","prompt":"p","provider":"glm","run_in_background":true}"#,
        )
        .await
        .unwrap();
    assert!(
        ok.starts_with("[agent: background started sub-sid="),
        "{ok}"
    );
    wait_for_pending_notices(&manager, &mut wake_rx, 1).await;
    assert_eq!(glm_script.requests.lock().unwrap().len(), 1);

    run(&rt.agent, "deliver").await;
    let parent_reqs = parent_script.requests.lock().unwrap();
    assert!(
        parent_reqs[0]
            .messages
            .iter()
            .any(|m| m.content.contains("glm bg ok"))
    );
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn sync_and_background_continuation_lifecycle_live_sysprompt_and_billing() {
    use arbitrate_tools::spawner::{format_background_done, format_continued};

    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    let store = Store::at(paths.sessions()).unwrap();
    let (_src, cancel) = CancelSource::new();

    // Session 1: spawn initial child under old date & project_section.
    let script1 = Script::new(vec![answer("first child answer")]);
    let mut b1 = SessionBuilder::new(
        &paths,
        &dir.0,
        script1.config(),
        Preference::Deny,
        "2026-01-01",
    )
    .unwrap();
    b1.project_section = "OLD_PROJ_SECTION".into();
    let rt1 = b1
        .start(
            Storage::Create {
                store: store.clone(),
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &cancel,
        )
        .await
        .unwrap();
    let ctx1 = ExecContext::new(rt1.policy().clone());
    let r1 = rt1
        .tools
        .registry()
        .dispatch(
            &ctx1,
            "agent",
            r#"{"description":"first-run","prompt":"step 1","subagent_type":"general-purpose"}"#,
        )
        .await
        .unwrap();
    assert!(
        r1.starts_with("[agent: completed] first child answer"),
        "{r1}"
    );
    assert_eq!(rt1.tracker.cumulative().total_tokens, 7);

    let list1 = rt1
        .subagents
        .as_ref()
        .unwrap()
        .list_project(ListFilter::default())
        .await
        .unwrap();
    let child1_id = list1.subagents[0].sub_sid.clone();
    let child1_transcript_path = paths
        .subagent_session_dir(&dir.0, &rt1.id, &child1_id)
        .unwrap()
        .join("transcript.jsonl");
    let child1_bytes_before = std::fs::read(&child1_transcript_path).unwrap();
    assert!(rt1.shutdown().await.is_empty());

    // Restart into a brand-new SessionRuntime with updated date, project_section, and a new skill.
    let skill_dir = dir.0.join(".arbitrate").join("skills").join("fresh-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: fresh-skill\ndescription: newly added skill\n---\nSkill body\n",
    )
    .unwrap();
    let (loaded_skills, _) = arbitrate_state::skill::load(&arbitrate_state::skill::LoadOptions {
        project_dir: Some(dir.0.clone()),
        user_skills_dir: Some(paths.user_skills()),
    });

    let script2 = Script::new(vec![
        answer("second child answer"),
        answer("third bg answer"),
        answer("parent ack"),
    ]);
    let (wake_tx, mut wake_rx) = mpsc::unbounded_channel();
    let mut b2 = SessionBuilder::new(
        &paths,
        &dir.0,
        script2.config(),
        Preference::Deny,
        "2026-12-25",
    )
    .unwrap();
    b2.project_section = "LIVE_NEW_PROJECT_SECTION".into();
    b2.skills = Arc::new(loaded_skills);
    b2.on_subagent_wake = Some(Arc::new(move || {
        let _ = wake_tx.send(());
    }));
    let rt2 = b2
        .start(
            Storage::Create {
                store,
                session: Session::new("model", "", "", false, false).unwrap(),
            },
            &cancel,
        )
        .await
        .unwrap();
    let manager2 = rt2.subagents.as_ref().unwrap().clone();
    let ctx2 = ExecContext::new(rt2.policy().clone());

    // Sync continuation passing a mismatched subagent_type ("explore") -> rec.agent_type ("general-purpose") wins.
    let r2 = rt2
        .tools
        .registry()
        .dispatch(
            &ctx2,
            "agent",
            &serde_json::json!({
                "description": "cont-sync",
                "prompt": "follow up 2",
                "session_id": child1_id,
                "subagent_type": "explore"
            })
            .to_string(),
        )
        .await
        .unwrap();
    let list2 = manager2.list_project(ListFilter::default()).await.unwrap();
    let child2_rec = list2
        .subagents
        .iter()
        .find(|s| s.description == "cont-sync")
        .unwrap()
        .clone();
    assert_eq!(
        r2,
        format_continued(&child2_rec.sub_sid, &child1_id, "second child answer", 1, 7)
    );
    assert_eq!(child2_rec.resumed_from.as_deref(), Some(child1_id.as_str()));
    assert!(!child2_rec.background);

    // Original transcript untouched; new transcript self-contained; fresh system prompt assembled live;
    // fresh Tracker bills only the 7 tokens of the continuation turn.
    assert_eq!(
        std::fs::read(&child1_transcript_path).unwrap(),
        child1_bytes_before
    );
    assert_eq!(rt2.tracker.cumulative().total_tokens, 7);

    {
        let reqs = script2.requests.lock().unwrap();
        let sys = &reqs[0].messages[0].content;
        assert!(sys.contains("2026-12-25"), "{sys}");
        assert!(sys.contains("LIVE_NEW_PROJECT_SECTION"), "{sys}");
        assert!(sys.contains("fresh-skill"), "{sys}");
        assert!(!sys.contains("2026-01-01"), "{sys}");
        assert!(!sys.contains("OLD_PROJ_SECTION"), "{sys}");
        let non_sys: Vec<(&str, &str)> = reqs[0]
            .messages
            .iter()
            .skip(1)
            .map(|m| (m.role.as_str(), m.content.as_str()))
            .collect();
        assert_eq!(non_sys.len(), 3, "{non_sys:?}");
        assert_eq!(non_sys[0].0, "user");
        assert!(non_sys[0].1.starts_with("step 1"), "{:?}", non_sys[0]);
        assert_eq!(non_sys[1], ("assistant", "first child answer"));
        assert_eq!(non_sys[2].0, "user");
        assert!(non_sys[2].1.starts_with("follow up 2"), "{:?}", non_sys[2]);
    }

    let child2_loaded = arbitrate_state::subagents::SubagentStore::new(&paths, &dir.0)
        .load_transcript(&rt2.id, &child2_rec.sub_sid)
        .unwrap();
    assert_eq!(child2_loaded.id, child2_rec.sub_sid);
    assert_eq!(child2_loaded.messages[0].role, "system");
    assert!(child2_loaded.messages[0].content.contains("2026-12-25"));
    assert!(
        child2_loaded.messages[0]
            .content
            .contains("LIVE_NEW_PROJECT_SECTION")
    );
    let child2_msgs: Vec<(&str, &str)> = child2_loaded
        .messages
        .iter()
        .skip(1)
        .map(|m| (m.role.as_str(), m.content.as_str()))
        .collect();
    assert_eq!(child2_msgs.len(), 4, "{child2_msgs:?}");
    assert_eq!(child2_msgs[0].0, "user");
    assert!(
        child2_msgs[0].1.starts_with("step 1"),
        "{:?}",
        child2_msgs[0]
    );
    assert_eq!(child2_msgs[1], ("assistant", "first child answer"));
    assert_eq!(child2_msgs[2].0, "user");
    assert!(
        child2_msgs[2].1.starts_with("follow up 2"),
        "{:?}",
        child2_msgs[2]
    );
    assert_eq!(child2_msgs[3], ("assistant", "second child answer"));

    // Background continuation via short SID suffix.
    let short2 = child2_rec.sub_sid.rsplit('-').next().unwrap();
    let r3 = rt2
        .tools
        .registry()
        .dispatch(
            &ctx2,
            "agent",
            &serde_json::json!({
                "description": "cont-bg",
                "prompt": "follow up 3",
                "session_id": short2,
                "run_in_background": true
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(
        r3.starts_with("[agent: background started sub-sid="),
        "{r3}"
    );
    wait_for_pending_notices(&manager2, &mut wake_rx, 1).await;

    let list3 = manager2.list_project(ListFilter::default()).await.unwrap();
    let child3_rec = list3
        .subagents
        .iter()
        .find(|s| s.description == "cont-bg")
        .unwrap();
    assert!(child3_rec.background);
    assert_eq!(
        child3_rec.resumed_from.as_deref(),
        Some(child2_rec.sub_sid.as_str())
    );
    let notice = manager2.latest_pending_notice().unwrap();
    assert_eq!(
        notice.summary,
        format_background_done(
            &child3_rec.sub_sid,
            Some(&child2_rec.sub_sid),
            "third bg answer",
            1,
            7
        )
    );

    // Raw index line for child3 started event explicitly has background=true & resumed_from.
    let raw = std::fs::read_to_string(paths.subagents_index(&dir.0)).unwrap();
    let started3: serde_json::Value = raw
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .find(|v| v["event"] == "started" && v["sub_sid"] == child3_rec.sub_sid)
        .unwrap();
    assert_eq!(started3["background"], true);
    assert_eq!(started3["resumed_from"], child2_rec.sub_sid);

    run(&rt2.agent, "deliver bg cont").await;
    assert_eq!(manager2.pending_done_count(), 0);
    assert!(rt2.shutdown().await.is_empty());
}

#[tokio::test]
async fn continuation_max_turns_and_empty_reply_fail_without_reusing_old_assistant() {
    let dir = Dir::new();
    let paths = Paths::from_root(dir.0.join("home"));
    std::fs::write(dir.0.join("note.txt"), "hello").unwrap();

    let script = Script::new(vec![
        // Initial child completes with valid assistant message.
        answer("old valid assistant answer"),
        // Continuation 1 hits max_turns=1 on a tool call.
        vec![
            call("r1", "read", r#"{"path":"note.txt"}"#),
            done("tool_calls"),
        ],
        // Continuation 2 returns empty text twice (retry).
        vec![done("stop")],
        vec![done("stop")],
        // Continuation 3 returns whitespace-only text.
        vec![
            arbitrate_llm::Event::TextDelta("   \n\t ".into()),
            done("stop"),
        ],
    ]);
    let mut cfg = script.config();
    cfg.max_turns = 1;
    let rt = SessionBuilder::new(&paths, &dir.0, cfg, Preference::Deny, "date")
        .unwrap()
        .start(create(&paths), &CancelSource::new().1)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    let seed = rt
        .tools
        .registry()
        .dispatch(&ctx, "agent", INPUT)
        .await
        .unwrap();
    assert!(
        seed.starts_with("[agent: completed] old valid assistant answer"),
        "{seed}"
    );
    let seed_sid = rt
        .subagents
        .as_ref()
        .unwrap()
        .list_project(ListFilter::default())
        .await
        .unwrap()
        .subagents[0]
        .sub_sid
        .clone();

    for label in ["max-turns", "empty", "whitespace"] {
        let reply = rt
            .tools
            .registry()
            .dispatch(
                &ctx,
                "agent",
                &serde_json::json!({
                    "description": label,
                    "prompt": "continue",
                    "session_id": seed_sid
                })
                .to_string(),
            )
            .await
            .unwrap();
        assert!(
            reply.starts_with("[agent: failed reason=spawn_error]"),
            "{label}: {reply}"
        );
        assert!(
            !reply.contains("old valid assistant answer"),
            "{label} must never reuse old history: {reply}"
        );
    }
    assert!(rt.shutdown().await.is_empty());
}

#[tokio::test]
async fn continuation_across_compact_plan_analyze_and_optional_new_worktree() {
    use arbitrate_tools::permission::Workflow;

    let dir = Dir::new();
    let home = dir.0.join("home");
    init_git(&dir.0, &home);
    let paths = Paths::from_root(&home);
    let (_src, cancel) = CancelSource::new();

    let script = Script::new(vec![
        answer("wt-1"),
        answer("exp-1"),
        answer("compact summary"),
        answer("exp-cont"),
        answer("cont-no-wt"),
        answer("cont-new-wt"),
    ]);
    let mut rt = SessionBuilder::new(&paths, &dir.0, script.config(), Preference::Yolo, "date")
        .unwrap()
        .start(create(&paths), &cancel)
        .await
        .unwrap();
    let ctx = ExecContext::new(rt.policy().clone());

    let r_wt = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"wt-seed","prompt":"run","isolation":"worktree"}"#,
        )
        .await
        .unwrap();
    assert!(r_wt.starts_with("[agent: completed] wt-1"), "{r_wt}");

    let r_exp = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            r#"{"description":"exp-seed","prompt":"inspect","subagent_type":"explore"}"#,
        )
        .await
        .unwrap();
    assert!(r_exp.starts_with("[agent: completed] exp-1"), "{r_exp}");

    let manager = rt.subagents.as_ref().unwrap().clone();
    let list_before = manager.list_project(ListFilter::default()).await.unwrap();
    let wt_seed = list_before
        .subagents
        .iter()
        .find(|s| s.description == "wt-seed")
        .unwrap()
        .clone();
    let exp_seed = list_before
        .subagents
        .iter()
        .find(|s| s.description == "exp-seed")
        .unwrap()
        .clone();
    let old_wt = wt_seed.worktree_path.clone().unwrap();

    // Compact parent session -> active_id changes, continuation still resolves across /compact.
    let compact = rt.compact_session(&cancel, |_| None).await.unwrap();
    assert_ne!(compact.active_id, wt_seed.parent_sid);

    // PlanAnalyze rejects non-readonly historical type even if caller passes "explore",
    // and allows readonly historical type even without passing subagent_type.
    rt.policy().set_workflow(Workflow::PlanAnalyze);
    let denied = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            &serde_json::json!({
                "description": "try-gp",
                "prompt": "follow",
                "session_id": wt_seed.sub_sid,
                "subagent_type": "explore"
            })
            .to_string(),
        )
        .await
        .unwrap_err();
    assert!(denied.is_denied());

    let allowed = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            &serde_json::json!({
                "description": "cont-exp",
                "prompt": "follow",
                "session_id": exp_seed.sub_sid
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(
        allowed.starts_with("[agent: completed] exp-cont"),
        "{allowed}"
    );
    rt.policy().set_workflow(Workflow::None);

    // Sync continuation with isolation=none runs in parent cwd (does not inherit old_wt);
    // sync continuation with isolation=worktree allocates a brand-new worktree.
    let r_no_wt = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            &serde_json::json!({
                "description": "cont-no-wt",
                "prompt": "follow",
                "session_id": wt_seed.sub_sid
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(
        r_no_wt.starts_with("[agent: completed] cont-no-wt"),
        "{r_no_wt}"
    );

    let r_new_wt = rt
        .tools
        .registry()
        .dispatch(
            &ctx,
            "agent",
            &serde_json::json!({
                "description": "cont-new-wt",
                "prompt": "follow",
                "session_id": wt_seed.sub_sid,
                "isolation": "worktree"
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(
        r_new_wt.starts_with("[agent: completed] cont-new-wt"),
        "{r_new_wt}"
    );

    let list_after = manager.list_project(ListFilter::default()).await.unwrap();
    let rec_no_wt = list_after
        .subagents
        .iter()
        .find(|s| s.description == "cont-no-wt")
        .unwrap();
    assert_eq!(rec_no_wt.parent_sid, compact.active_id);
    assert_eq!(rec_no_wt.worktree_path, None);

    let rec_new_wt = list_after
        .subagents
        .iter()
        .find(|s| s.description == "cont-new-wt")
        .unwrap();
    let new_wt = rec_new_wt.worktree_path.as_ref().unwrap();
    assert_ne!(new_wt, &old_wt);

    {
        let reqs = script.requests.lock().unwrap();
        let no_wt_sys = &reqs[4].messages[0].content;
        assert!(
            no_wt_sys.contains(&dir.0.display().to_string()),
            "{no_wt_sys}"
        );
        assert!(
            !no_wt_sys.contains(&old_wt.display().to_string()),
            "{no_wt_sys}"
        );
        let new_wt_sys = &reqs[5].messages[0].content;
        assert!(
            new_wt_sys.contains(&new_wt.display().to_string()),
            "{new_wt_sys}"
        );
    }
    assert!(rt.shutdown().await.is_empty());
}
