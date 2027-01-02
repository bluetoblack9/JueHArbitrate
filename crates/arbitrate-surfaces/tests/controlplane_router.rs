mod cp_stub;
#[path = "controlplane_router/speaker.rs"]
mod speaker;
#[path = "controlplane_router/web.rs"]
mod web;
mod web_support;

use arbitrate_surfaces::controlplane::{
    Binding, BindingStore, BindingStoreError, BoxFuture, ConvID, EXIT_CLEAN, Executor,
    ExecutorConfig, FakeFrontend, Frontend, FrontendError, Inbound, Reply, ReplySpeaker, Router,
    RouterConfig, RunEvent, ServeConfig, StreamSender, exit_code, serve,
};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use cp_stub::{TempDir, argv_has, maybe_run_stub, read_invocations, run_harness};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

fn main() -> ExitCode {
    maybe_run_stub();
    run_harness(&[
        ("router_real_speaker", speaker::router_real_speaker),
        ("router_unbound_prompt", router_unbound_prompt),
        (
            "router_bind_then_prompt_runs_in_project",
            router_bind_then_prompt_runs_in_project,
        ),
        ("router_bind_path_validation", router_bind_path_validation),
        ("router_rebind_resets_session", router_rebind_resets_session),
        ("router_bind_tilde_expands", router_bind_tilde_expands),
        (
            "router_switch_changes_project_and_clears_session",
            router_switch_changes_project_and_clears_session,
        ),
        (
            "router_new_keeps_project_clears_session",
            router_new_keeps_project_clears_session,
        ),
        ("router_projects_rendering", router_projects_rendering),
        ("router_cancel_active_run", router_cancel_active_run),
        ("router_cancel_nothing_active", router_cancel_nothing_active),
        (
            "router_cancel_queued_and_cross_conv_isolation",
            router_cancel_queued_and_cross_conv_isolation,
        ),
        ("router_event_id_dedup", router_event_id_dedup),
        (
            "router_empty_event_id_not_deduped",
            router_empty_event_id_not_deduped,
        ),
        ("router_direct_at_filter", router_direct_at_filter),
        ("router_malformed_skipped", router_malformed_skipped),
        ("router_unknown_command", router_unknown_command),
        (
            "router_reply_goes_to_owning_frontend",
            router_reply_goes_to_owning_frontend,
        ),
        ("router_run_failure_surfaced", router_run_failure_surfaced),
        (
            "router_bare_end_keeps_stored_session",
            router_bare_end_keeps_stored_session,
        ),
        (
            "router_global_yolo_passed_through",
            router_global_yolo_passed_through,
        ),
        (
            "router_prompt_streams_to_stream_sender",
            router_prompt_streams_to_stream_sender,
        ),
        (
            "router_stream_send_error_best_effort",
            router_stream_send_error_best_effort,
        ),
        ("router_serve_integration", router_serve_integration),
        (
            "router_store_failures_surface_as_replies",
            router_store_failures_surface_as_replies,
        ),
        (
            "router_corrupt_store_reports_on_commands_without_overwriting",
            router_corrupt_store_reports_on_commands_without_overwriting,
        ),
        (
            "router_no_frontend_for_conv_drops_reply",
            router_no_frontend_for_conv_drops_reply,
        ),
        (
            "router_speaker_called_after_send_and_best_effort",
            router_speaker_called_after_send_and_best_effort,
        ),
        (
            "controlplane_full_e2e_loop_with_stream_speaker_and_serve",
            controlplane_full_e2e_loop_with_stream_speaker_and_serve,
        ),
        ("web_router_commands_and_resume", web::commands_and_resume),
        ("web_router_live_multiturn", web::live_multiturn),
        (
            "web_router_voice_reply_during_chat",
            web::voice_reply_during_chat,
        ),
        ("web_router_overlapping_runs", web::overlapping_runs),
        (
            "web_router_cancel_and_isolate_conversations",
            web::cancel_and_isolate_conversations,
        ),
    ])
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
        .block_on(f)
}

fn conv1() -> ConvID {
    ConvID::new("feishu", "c1").unwrap()
}

fn inbound(text: &str, event_id: &str) -> Inbound {
    Inbound {
        conv: conv1(),
        text: text.to_owned(),
        sender: "u1".into(),
        event_id: event_id.to_owned(),
        direct_at: true,
    }
}

fn build_router(
    stub_dir: &TempDir,
    store_dir: &TempDir,
    extra_env: &[(&str, &str)],
    mutate_exec: impl FnOnce(&mut ExecutorConfig),
    rcfg: RouterConfig,
) -> (Arc<Router>, Arc<FakeFrontend>, Arc<BindingStore>) {
    let mut env = vec![(
        "CP_STUB_DIR".to_owned(),
        stub_dir.path().display().to_string(),
    )];
    for (k, v) in extra_env {
        env.push(((*k).to_owned(), (*v).to_owned()));
    }
    let mut ecfg = ExecutorConfig {
        binary: std::env::current_exe().unwrap(),
        timeout: Duration::from_secs(15),
        env,
        ..ExecutorConfig::default()
    };
    mutate_exec(&mut ecfg);
    let exec = Arc::new(Executor::new(ecfg));
    let store = Arc::new(BindingStore::open_at(
        store_dir.path().join("bindings.json"),
    ));
    let fe = Arc::new(FakeFrontend::new("feishu"));
    let router = Arc::new(Router::new(
        vec![fe.clone() as Arc<dyn Frontend>],
        Arc::clone(&store),
        exec,
        rcfg,
    ));
    (router, fe, store)
}

// Mirrors upstream TestRouter_UnboundPrompt.
fn router_unbound_prompt() {
    block_on(async {
        let stub_dir = TempDir::new("r-unbound-stub");
        let store_dir = TempDir::new("r-unbound-store");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(sig, inbound("hello?", "e1")).await;
        let sends = fe.sent();
        assert_eq!(sends.len(), 1);
        assert!(sends[0].1.text.contains("/bind"));
        assert!(read_invocations(stub_dir.path()).is_empty());
    });
}

// Mirrors upstream TestRouter_BindThenPromptRunsInProject.
fn router_bind_then_prompt_runs_in_project() {
    block_on(async {
        let stub_dir = TempDir::new("r-bind-stub");
        let store_dir = TempDir::new("r-bind-store");
        let project = TempDir::new("r-bind-proj");
        let (r, fe, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        let proj_str = project.path().display().to_string();
        r.handle(sig.clone(), inbound(&format!("/bind {proj_str}"), "e1"))
            .await;
        assert_eq!(fe.sent().len(), 1);
        assert!(fe.sent()[0].1.text.contains("已绑定"));

        r.handle(sig.clone(), inbound("hello world", "e2")).await;
        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 1);
        assert_eq!(
            fs::canonicalize(&invs[0].cwd).unwrap(),
            fs::canonicalize(project.path()).unwrap()
        );
        assert!(argv_has(&invs[0], "-p", "hello world"));
        assert!(!argv_has(&invs[0], "-resume", ""));
        assert_eq!(fe.sent()[1].1.text, "Hello hello world");

        let b = store.get(&conv1()).unwrap();
        assert_eq!(b.session_id, "S1");

        r.handle(sig, inbound("again", "e3")).await;
        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert!(argv_has(&invs[1], "-resume", "S1"));
    });
}

// Mirrors upstream TestRouter_BindPathValidation.
fn router_bind_path_validation() {
    block_on(async {
        let stub_dir = TempDir::new("r-bindval-stub");
        let store_dir = TempDir::new("r-bindval-store");
        let file_dir = TempDir::new("r-bindval-file");
        let plain_file = file_dir.path().join("plain-file");
        fs::write(&plain_file, "x").unwrap();

        let (r, fe, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(sig.clone(), inbound("/bind", "e1")).await;
        assert!(fe.sent()[0].1.text.contains("用法"));

        r.handle(
            sig.clone(),
            inbound("/bind /nonexistent/definitely/not/here", "e2"),
        )
        .await;
        assert!(fe.sent()[1].1.text.contains("不存在"));

        r.handle(
            sig,
            inbound(&format!("/bind {}", plain_file.display()), "e3"),
        )
        .await;
        assert!(fe.sent()[2].1.text.contains("不是目录"));

        assert!(matches!(
            store.get(&conv1()),
            Err(BindingStoreError::NotFound(_))
        ));
    });
}

// Mirrors upstream TestRouter_RebindResetsSession.
fn router_rebind_resets_session() {
    block_on(async {
        let stub_dir = TempDir::new("r-rebind-stub");
        let store_dir = TempDir::new("r-rebind-store");
        let a = TempDir::new("r-rebind-a");
        let b = TempDir::new("r-rebind-b");
        let (r, _, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        store
            .put(Binding {
                conv_id: conv1(),
                project_path: a.path().display().to_string(),
                session_id: String::new(),
                yolo: true,
                updated_at: 0,
            })
            .unwrap();

        r.handle(sig.clone(), inbound("hi", "e1")).await;
        assert!(!store.get(&conv1()).unwrap().session_id.is_empty());

        // Rebind same path resets session and preserves yolo.
        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", a.path().display()), "e2"),
        )
        .await;
        let got = store.get(&conv1()).unwrap();
        assert!(got.session_id.is_empty());
        assert!(got.yolo);

        // Rebind other path resets session and preserves yolo.
        r.handle(sig, inbound(&format!("/bind {}", b.path().display()), "e3"))
            .await;
        let got = store.get(&conv1()).unwrap();
        assert_eq!(got.project_path, b.path().display().to_string());
        assert!(got.session_id.is_empty());
        assert!(got.yolo);
    });
}

// Mirrors upstream TestRouter_BindTildeExpands (works on Unix + Windows via RouterConfig.home_dir).
fn router_bind_tilde_expands() {
    block_on(async {
        let stub_dir = TempDir::new("r-tilde-stub");
        let store_dir = TempDir::new("r-tilde-store");
        let fake_home = TempDir::new("r-tilde-home");
        let proj = fake_home.path().join("proj");
        fs::create_dir(&proj).unwrap();

        let rcfg = RouterConfig {
            home_dir: Some(fake_home.path().to_path_buf()),
            ..RouterConfig::default()
        };
        let (r, _, store) = build_router(&stub_dir, &store_dir, &[], |_| {}, rcfg);
        let (_src, sig) = CancelSource::new();

        r.handle(sig, inbound("/bind ~/proj", "e1")).await;
        let got = store.get(&conv1()).unwrap();
        assert_eq!(got.project_path, proj.display().to_string());
    });
}

// Mirrors upstream TestRouter_SwitchChangesProjectAndClearsSession.
fn router_switch_changes_project_and_clears_session() {
    block_on(async {
        let stub_dir = TempDir::new("r-switch-stub");
        let store_dir = TempDir::new("r-switch-store");
        let a = TempDir::new("r-switch-a");
        let b = TempDir::new("r-switch-b");
        let (r, fe, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/switch {}", b.path().display()), "e1"),
        )
        .await;
        assert!(fe.sent()[0].1.text.contains("/bind"));

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", a.path().display()), "e2"),
        )
        .await;
        let mut bound = store.get(&conv1()).unwrap();
        bound.yolo = true;
        store.put(bound).unwrap();

        r.handle(sig.clone(), inbound("hi", "e3")).await;
        assert!(!store.get(&conv1()).unwrap().session_id.is_empty());

        r.handle(
            sig.clone(),
            inbound(&format!("/switch {}", b.path().display()), "e4"),
        )
        .await;
        let got = store.get(&conv1()).unwrap();
        assert_eq!(got.project_path, b.path().display().to_string());
        assert!(got.session_id.is_empty());
        assert!(got.yolo, "/switch must preserve yolo flag");

        r.handle(sig.clone(), inbound("after switch", "e5")).await;
        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert_eq!(
            fs::canonicalize(&invs[1].cwd).unwrap(),
            fs::canonicalize(b.path()).unwrap()
        );
        assert!(!argv_has(&invs[1], "-resume", ""));

        r.handle(sig, inbound("/switch /nonexistent/dir", "e6"))
            .await;
        assert_eq!(
            store.get(&conv1()).unwrap().project_path,
            b.path().display().to_string()
        );
    });
}

// Mirrors upstream TestRouter_NewKeepsProjectClearsSession.
fn router_new_keeps_project_clears_session() {
    block_on(async {
        let stub_dir = TempDir::new("r-new-stub");
        let store_dir = TempDir::new("r-new-store");
        let proj = TempDir::new("r-new-proj");
        let (r, fe, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(sig.clone(), inbound("/new", "e1")).await;
        assert!(fe.sent()[0].1.text.contains("/bind"));

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e2"),
        )
        .await;
        r.handle(sig.clone(), inbound("hi", "e3")).await;

        r.handle(sig.clone(), inbound("/new", "e4")).await;
        let got = store.get(&conv1()).unwrap();
        assert_eq!(got.project_path, proj.path().display().to_string());
        assert!(got.session_id.is_empty());

        r.handle(sig, inbound("fresh", "e5")).await;
        let invs = read_invocations(stub_dir.path());
        assert_eq!(invs.len(), 2);
        assert!(!argv_has(&invs[1], "-resume", ""));
    });
}

// Mirrors upstream TestRouter_ProjectsRendering.
fn router_projects_rendering() {
    block_on(async {
        let stub_dir = TempDir::new("r-proj-stub");
        let store_dir = TempDir::new("r-proj-store");
        let a = TempDir::new("r-proj-a");
        let b = TempDir::new("r-proj-b");
        let a_str = a.path().display().to_string();
        let b_str = b.path().display().to_string();

        let (r, fe, store) = build_router(
            &stub_dir,
            &store_dir,
            &[],
            |_| {},
            RouterConfig {
                projects: vec![a_str.clone(), b_str.clone()],
                ..RouterConfig::default()
            },
        );
        let (_src, sig) = CancelSource::new();

        r.handle(sig.clone(), inbound("/projects", "e1")).await;
        let text = &fe.sent()[0].1.text;
        assert!(text.contains(&a_str));
        assert!(text.contains(&b_str));
        assert!(text.contains("未绑定"));
        assert!(!text.contains("← 当前"));

        store
            .put(Binding {
                conv_id: conv1(),
                project_path: b_str.clone(),
                session_id: "S9".into(),
                yolo: false,
                updated_at: 0,
            })
            .unwrap();
        r.handle(sig.clone(), inbound("/projects", "e2")).await;
        let text2 = &fe.sent()[1].1.text;
        assert!(text2.contains(&format!("{b_str}  ← 当前")));
        assert!(text2.contains(&format!("当前绑定：{b_str}（会话 S9）")));

        // No candidates configured.
        let stub_dir2 = TempDir::new("r-proj2-stub");
        let store_dir2 = TempDir::new("r-proj2-store");
        let (r2, fe2, _) = build_router(
            &stub_dir2,
            &store_dir2,
            &[],
            |_| {},
            RouterConfig::default(),
        );
        r2.handle(sig, inbound("/projects", "e3")).await;
        assert!(fe2.sent()[0].1.text.contains("未配置"));
    });
}

async fn wait_stub_started(stub_dir: &Path) {
    let parent_ready = stub_dir.join("parent.ready");
    let grandchild_ready = stub_dir.join("grandchild.ready");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !(parent_ready.is_file() && grandchild_ready.is_file()) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for hang_tree sentinels"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// Mirrors upstream TestRouter_CancelActiveRun.
fn router_cancel_active_run() {
    block_on(async {
        let stub_dir = TempDir::new("r-cancel-stub");
        let store_dir = TempDir::new("r-cancel-store");
        let proj = TempDir::new("r-cancel-proj");

        let (r, fe, store) = build_router(
            &stub_dir,
            &store_dir,
            &[("CP_STUB_MODE", "hang_tree")],
            |c| c.timeout = Duration::from_secs(30),
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;

        let r_run = Arc::clone(&r);
        let sig_run = sig.clone();
        let run_handle = tokio::spawn(async move {
            r_run.handle(sig_run, inbound("long running", "e2")).await;
        });

        wait_stub_started(stub_dir.path()).await;

        r.handle(sig, inbound("/cancel", "e3")).await;
        tokio::time::timeout(Duration::from_secs(10), run_handle)
            .await
            .expect("cancelled prompt did not finish")
            .unwrap();

        let texts: Vec<String> = fe.sent().into_iter().map(|(_, r)| r.text).collect();
        assert!(
            texts.iter().any(|t| t.contains("已中断 当前")),
            "missing /cancel ack: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("run 已中断")),
            "missing terminal interrupted reply: {texts:?}"
        );
        assert!(store.get(&conv1()).unwrap().session_id.is_empty());
    });
}

// Mirrors upstream TestRouter_CancelNothingActive.
fn router_cancel_nothing_active() {
    block_on(async {
        let stub_dir = TempDir::new("r-cancel-idle-stub");
        let store_dir = TempDir::new("r-cancel-idle-store");
        let proj = TempDir::new("r-cancel-idle-proj");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r.handle(sig, inbound("/cancel", "e2")).await;
        assert!(fe.sent()[1].1.text.contains("没有"));
    });
}

// Rust reinforcement: /cancel cancels BOTH active & queued runs on the same conv and leaves other conv untouched.
fn router_cancel_queued_and_cross_conv_isolation() {
    block_on(async {
        let stub_dir = TempDir::new("r-cancel-multi-stub");
        let store_dir = TempDir::new("r-cancel-multi-store");
        let proj = TempDir::new("r-cancel-multi-proj");
        let (r, fe, store) = build_router(
            &stub_dir,
            &store_dir,
            &[("CP_STUB_MODE", "hang_tree")],
            |c| {
                c.timeout = Duration::from_secs(30);
                c.max_parallel = 4;
            },
            RouterConfig::default(),
        );
        let conv2 = ConvID::new("feishu", "c2").unwrap();
        for c in [conv1(), conv2.clone()] {
            store
                .put(Binding {
                    conv_id: c,
                    project_path: proj.path().display().to_string(),
                    session_id: String::new(),
                    yolo: false,
                    updated_at: 0,
                })
                .unwrap();
        }
        let (_src, sig) = CancelSource::new();

        // Start active + queued runs on conv1.
        let r1 = Arc::clone(&r);
        let s1 = sig.clone();
        let h1 = tokio::spawn(async move { r1.handle(s1, inbound("active", "e1")).await });

        wait_stub_started(stub_dir.path()).await;

        let r2 = Arc::clone(&r);
        let s2 = sig.clone();
        let h2 = tokio::spawn(async move { r2.handle(s2, inbound("queued", "e2")).await });
        tokio::time::sleep(Duration::from_millis(80)).await;

        // /cancel on conv2 must report idle and NOT disturb conv1.
        r.handle(
            sig.clone(),
            Inbound {
                conv: conv2.clone(),
                text: "/cancel".into(),
                sender: "u2".into(),
                event_id: "e-other".into(),
                direct_at: true,
            },
        )
        .await;
        assert!(
            fe.sent()
                .iter()
                .any(|(c, rep)| *c == conv2 && rep.text.contains("没有"))
        );

        // /cancel on conv1 interrupts both active and queued runs.
        r.handle(sig, inbound("/cancel", "e3")).await;
        let (res1, res2) =
            tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(h1, h2) })
                .await
                .expect("conv1 runs did not terminate");
        res1.unwrap();
        res2.unwrap();

        assert!(
            fe.sent()
                .iter()
                .any(|(c, rep)| *c == conv1() && rep.text.contains("2 个排队/运行中的任务"))
        );
    });
}

// Mirrors upstream TestRouter_EventIDDedup.
fn router_event_id_dedup() {
    block_on(async {
        let stub_dir = TempDir::new("r-dedup-stub");
        let store_dir = TempDir::new("r-dedup-store");
        let proj = TempDir::new("r-dedup-proj");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e0"),
        )
        .await;
        r.handle(sig.clone(), inbound("once", "dup-1")).await;
        r.handle(sig, inbound("once", "dup-1")).await;

        assert_eq!(read_invocations(stub_dir.path()).len(), 1);
        assert_eq!(fe.sent().len(), 2);
    });
}

// Mirrors upstream TestRouter_EmptyEventIDNotDeduped.
fn router_empty_event_id_not_deduped() {
    block_on(async {
        let stub_dir = TempDir::new("r-emptyev-stub");
        let store_dir = TempDir::new("r-emptyev-store");
        let proj = TempDir::new("r-emptyev-proj");
        let (r, _, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e0"),
        )
        .await;
        r.handle(sig.clone(), inbound("a", "")).await;
        r.handle(sig, inbound("b", "")).await;
        assert_eq!(read_invocations(stub_dir.path()).len(), 2);
    });
}

// Mirrors upstream TestRouter_DirectAtFilter.
fn router_direct_at_filter() {
    block_on(async {
        let stub_dir = TempDir::new("r-direct-stub");
        let store_dir = TempDir::new("r-direct-store");
        let proj = TempDir::new("r-direct-proj");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        for (text, eid) in [("hello?", "e1"), ("/projects", "e2")] {
            r.handle(
                sig.clone(),
                Inbound {
                    conv: conv1(),
                    text: text.into(),
                    sender: "u1".into(),
                    event_id: eid.into(),
                    direct_at: false,
                },
            )
            .await;
        }
        assert!(fe.sent().is_empty());

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e3"),
        )
        .await;
        r.handle(sig, inbound("real question", "e4")).await;
        assert_eq!(read_invocations(stub_dir.path()).len(), 1);
        assert_eq!(fe.sent().len(), 2);
    });
}

// Mirrors upstream TestRouter_MalformedSkipped (malformed ConvID is statically prevented by ConvID::parse).
fn router_malformed_skipped() {
    block_on(async {
        let stub_dir = TempDir::new("r-mal-stub");
        let store_dir = TempDir::new("r-mal-store");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        assert!(ConvID::parse("").is_none());
        assert!(ConvID::parse("oc_noprefix").is_none());

        r.handle(sig.clone(), inbound("", "e3")).await;
        r.handle(sig, inbound("   \t\n ", "e4")).await;
        assert!(fe.sent().is_empty());
        assert!(read_invocations(stub_dir.path()).is_empty());
    });
}

// Mirrors upstream TestRouter_UnknownCommand.
fn router_unknown_command() {
    block_on(async {
        let stub_dir = TempDir::new("r-unk-stub");
        let store_dir = TempDir::new("r-unk-store");
        let proj = TempDir::new("r-unk-proj");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e0"),
        )
        .await;
        r.handle(sig, inbound("/frobnicate", "e1")).await;
        let sends = fe.sent();
        assert_eq!(sends.len(), 2);
        assert!(sends[1].1.text.contains("未知指令"));
        assert!(sends[1].1.text.contains("/switch"));
        assert!(read_invocations(stub_dir.path()).is_empty());
    });
}

// Mirrors upstream TestRouter_ReplyGoesToOwningFrontend.
fn router_reply_goes_to_owning_frontend() {
    block_on(async {
        let stub_dir = TempDir::new("r-own-stub");
        let store_dir = TempDir::new("r-own-store");
        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let feishu = Arc::new(FakeFrontend::new("feishu"));
        let telegram = Arc::new(FakeFrontend::new("telegram"));
        let r = Router::new(
            vec![
                feishu.clone() as Arc<dyn Frontend>,
                telegram.clone() as Arc<dyn Frontend>,
            ],
            store,
            ex,
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig,
            Inbound {
                conv: ConvID::new("telegram", "t9").unwrap(),
                text: "hi".into(),
                sender: "u".into(),
                event_id: "e1".into(),
                direct_at: true,
            },
        )
        .await;
        assert_eq!(telegram.sent().len(), 1);
        assert!(telegram.sent()[0].1.text.contains("/bind"));
        assert!(feishu.sent().is_empty());
    });
}

// Mirrors upstream TestRouter_RunFailureSurfaced.
fn router_run_failure_surfaced() {
    block_on(async {
        let stub_dir = TempDir::new("r-fail-stub");
        let store_dir = TempDir::new("r-fail-store");
        let proj = TempDir::new("r-fail-proj");
        let missing = "/nonexistent/arbitrate-router-test";
        let (r, fe, _) = build_router(
            &stub_dir,
            &store_dir,
            &[],
            |c| c.binary = PathBuf::from(missing),
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r.handle(sig, inbound("doomed", "e2")).await;
        let sends = fe.sent();
        assert_eq!(sends.len(), 2);
        assert!(sends[1].1.text.contains("run 失败"));
        assert!(sends[1].1.text.contains(missing));
    });
}

// Mirrors upstream TestRouter_BareEndKeepsStoredSession.
fn router_bare_end_keeps_stored_session() {
    block_on(async {
        let stub_dir = TempDir::new("r-bare-stub");
        let store_dir = TempDir::new("r-bare-store");
        let proj = TempDir::new("r-bare-proj");
        let (r1, _, store) =
            build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        r1.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r1.handle(sig.clone(), inbound("first", "e2")).await;
        assert_eq!(store.get(&conv1()).unwrap().session_id, "S1");

        // Second router with same store & bare_end stub mode.
        let exec2 = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            timeout: Duration::from_secs(15),
            env: vec![
                ("CP_STUB_DIR".into(), stub_dir.path().display().to_string()),
                ("CP_STUB_MODE".into(), "bare_end".into()),
            ],
            ..ExecutorConfig::default()
        }));
        let fe2 = Arc::new(FakeFrontend::new("feishu"));
        let r2 = Router::new(
            vec![fe2.clone() as Arc<dyn Frontend>],
            Arc::clone(&store),
            exec2,
            RouterConfig::default(),
        );
        r2.handle(sig, inbound("second", "e3")).await;
        assert!(fe2.sent()[0].1.text.contains("没有文本输出"));
        assert_eq!(
            store.get(&conv1()).unwrap().session_id,
            "S1",
            "empty session_id must not clobber stored session"
        );
    });
}

// Mirrors upstream TestRouter_GlobalYoloPassedThrough.
fn router_global_yolo_passed_through() {
    block_on(async {
        let stub_dir = TempDir::new("r-gyolo-stub");
        let store_dir = TempDir::new("r-gyolo-store");
        let proj = TempDir::new("r-gyolo-proj");
        let (r, _, _) = build_router(
            &stub_dir,
            &store_dir,
            &[],
            |_| {},
            RouterConfig {
                yolo: true,
                ..RouterConfig::default()
            },
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r.handle(sig, inbound("go", "e2")).await;
        let invs = read_invocations(stub_dir.path());
        assert!(argv_has(invs.last().unwrap(), "--yolo", ""));
    });
}

struct StreamFake {
    inner: FakeFrontend,
    stream_err: bool,
    state: Arc<Mutex<StreamFakeState>>,
}

#[derive(Default)]
struct StreamFakeState {
    events: Vec<RunEvent>,
    order: Vec<String>,
    calls: usize,
}

impl StreamFake {
    fn new(name: &str, stream_err: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: FakeFrontend::new(name),
            stream_err,
            state: Arc::new(Mutex::new(StreamFakeState::default())),
        })
    }

    fn recorded(&self) -> (Vec<RunEvent>, Vec<String>, usize) {
        let g = self.state.lock().unwrap();
        (g.events.clone(), g.order.clone(), g.calls)
    }
}

struct StreamFakeSender {
    stream_err: bool,
    state: Arc<Mutex<StreamFakeState>>,
}

impl StreamSender for StreamFakeSender {
    fn send_stream<'a>(
        &'a self,
        _cancel: CancelSignal,
        _conv: &'a ConvID,
        event: RunEvent,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            let mut g = self.state.lock().unwrap();
            g.order.push(format!("stream:{}", event.kind));
            g.calls += 1;
            if self.stream_err {
                return Err(FrontendError("stream sink down".into()));
            }
            g.events.push(event);
            Ok(())
        })
    }
}

impl Frontend for StreamFake {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.inner.run(cancel, inbound)
    }

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            self.state
                .lock()
                .unwrap()
                .order
                .push(format!("send:{}", reply.text));
            self.inner.send(cancel, conv, reply).await
        })
    }

    fn stream_sender(&self) -> Option<Arc<dyn StreamSender>> {
        Some(Arc::new(StreamFakeSender {
            stream_err: self.stream_err,
            state: Arc::clone(&self.state),
        }))
    }
}

// Mirrors upstream TestRouter_PromptStreamsToStreamSender.
fn router_prompt_streams_to_stream_sender() {
    block_on(async {
        let stub_dir = TempDir::new("r-stream-stub");
        let store_dir = TempDir::new("r-stream-store");
        let proj = TempDir::new("r-stream-proj");
        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            timeout: Duration::from_secs(15),
            env: vec![
                ("CP_STUB_DIR".into(), stub_dir.path().display().to_string()),
                ("CP_STUB_MODE".into(), "stream_batches".into()),
            ],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let fe = StreamFake::new("feishu", false);
        let r = Router::new(
            vec![fe.clone() as Arc<dyn Frontend>],
            Arc::clone(&store),
            ex,
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        let (_, order_after_bind, _) = fe.recorded();
        assert_eq!(order_after_bind.len(), 1);
        assert!(order_after_bind[0].starts_with("send:"));

        r.handle(sig, inbound("hello", "e2")).await;
        let (got, order, _) = fe.recorded();
        let want_types = vec![
            "agent_start",
            "turn_start",
            "text_delta",
            "reasoning_delta",
            "text_delta",
            "text_delta",
            "tool_start",
            "tool_end",
            "turn_end",
            "agent_end",
        ];
        let got_types: Vec<&str> = got.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(got_types, want_types);
        assert_eq!(got[3].delta, "thinking");
        assert!(got[3].reasoning);
        assert_eq!(got[6].name, "read");
        assert_eq!(got[9].session_id, "SB");

        assert_eq!(order.len(), 12);
        for (i, want) in want_types.iter().enumerate() {
            assert_eq!(order[i + 1], format!("stream:{want}"));
        }
        assert_eq!(order[11], "send:Hello world");
        assert_eq!(store.get(&conv1()).unwrap().session_id, "SB");
    });
}

// Mirrors upstream TestRouter_StreamSendErrorBestEffort.
fn router_stream_send_error_best_effort() {
    block_on(async {
        let stub_dir = TempDir::new("r-strerr-stub");
        let store_dir = TempDir::new("r-strerr-store");
        let proj = TempDir::new("r-strerr-proj");
        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            timeout: Duration::from_secs(15),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let fe = StreamFake::new("feishu", true);
        let r = Router::new(
            vec![fe.clone() as Arc<dyn Frontend>],
            store,
            ex,
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r.handle(sig, inbound("hello", "e2")).await;
        let sends = fe.inner.sent();
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[1].1.text, "Hello hello");
        let (_, order, calls) = fe.recorded();
        assert_eq!(calls, 6);
        assert_eq!(order.len(), 8);
    });
}

// Mirrors upstream TestRouter_ServeIntegration.
fn router_serve_integration() {
    block_on(async {
        let stub_dir = TempDir::new("r-serve-stub");
        let store_dir = TempDir::new("r-serve-store");
        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());

        fe.push(Inbound {
            conv: ConvID::new("feishu", "s1").unwrap(),
            text: "hi".into(),
            sender: "u1".into(),
            event_id: "e1".into(),
            direct_at: true,
        })
        .unwrap();
        fe.push(Inbound {
            conv: ConvID::new("feishu", "s2").unwrap(),
            text: "hello there".into(),
            sender: "u2".into(),
            event_id: "e2".into(),
            direct_at: true,
        })
        .unwrap();

        let (cancel_src, cancel_sig) = CancelSource::new();
        let router_h = Arc::clone(&r);
        let fe_src: Arc<dyn Frontend> = fe.clone();
        let serve_task = tokio::spawn(async move {
            serve(
                cancel_sig,
                vec![fe_src],
                move |hc, msg| {
                    let router = Arc::clone(&router_h);
                    async move {
                        router.handle(hc, msg).await;
                    }
                },
                ServeConfig::default(),
            )
            .await
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fe.sent().len() < 2 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for replies"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for (_, rep) in fe.sent() {
            assert!(rep.text.contains("/bind"));
        }

        cancel_src.cancel();
        let res = tokio::time::timeout(Duration::from_secs(5), serve_task)
            .await
            .expect("serve timeout")
            .unwrap();
        assert!(res.is_ok());
    });
}

// Mirrors upstream TestRouter_StoreFailuresSurfaceAsReplies.
fn router_store_failures_surface_as_replies() {
    block_on(async {
        let stub_dir = TempDir::new("r-storeerr-stub");
        let dir_root = TempDir::new("r-storeerr-dir");
        let dir_store_path = dir_root.path().join("bindings.json");
        fs::create_dir(&dir_store_path).unwrap();

        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let fe = Arc::new(FakeFrontend::new("feishu"));
        let r = Router::new(
            vec![fe.clone() as Arc<dyn Frontend>],
            Arc::new(BindingStore::open_at(&dir_store_path)),
            Arc::clone(&ex),
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(sig.clone(), inbound("hi", "e1")).await;
        assert_eq!(fe.sent().len(), 1);
        assert!(fe.sent()[0].1.text.contains("读取绑定失败"));

        // Store whose parent is a plain file → /bind surfaces write failure.
        let block_root = TempDir::new("r-storeerr-block");
        let blocker = block_root.path().join("blocker");
        fs::write(&blocker, "x").unwrap();
        let fe2 = Arc::new(FakeFrontend::new("feishu"));
        let r2 = Router::new(
            vec![fe2.clone() as Arc<dyn Frontend>],
            Arc::new(BindingStore::open_at(blocker.join("bindings.json"))),
            ex,
            RouterConfig::default(),
        );
        let proj = TempDir::new("r-storeerr-proj");
        r2.handle(
            sig,
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        assert_eq!(fe2.sent().len(), 1);
        assert!(fe2.sent()[0].1.text.contains("写入绑定失败"));
    });
}

// Rust D09 reinforcement: corrupt bindings.json surfaces explicit read error on all 4 commands
// and prompt, and NEVER overwrites disk bytes.
fn router_corrupt_store_reports_on_commands_without_overwriting() {
    block_on(async {
        let stub_dir = TempDir::new("r-corrupt-stub");
        let store_dir = TempDir::new("r-corrupt-store");
        let proj = TempDir::new("r-corrupt-proj");
        let store_path = store_dir.path().join("bindings.json");
        let corrupt = r#"{"schema_version":99,"bindings":[]}"#;
        fs::write(&store_path, corrupt).unwrap();

        let (r, fe, _) = build_router(&stub_dir, &store_dir, &[], |_| {}, RouterConfig::default());
        let (_src, sig) = CancelSource::new();

        let p = proj.path().display().to_string();
        for (i, text) in [
            format!("/bind {p}"),
            format!("/switch {p}"),
            "/new".into(),
            "/projects".into(),
            "hello".into(),
        ]
        .into_iter()
        .enumerate()
        {
            r.handle(sig.clone(), inbound(&text, &format!("e{i}")))
                .await;
        }
        let sends = fe.sent();
        assert_eq!(sends.len(), 5);
        for (i, (_, rep)) in sends.iter().enumerate() {
            assert!(
                rep.text.contains("读取绑定失败"),
                "case {i} must report corrupt read failure, got: {:?}",
                rep.text
            );
            assert!(
                !rep.text.contains("还没绑定"),
                "case {i} must not pretend unbound on corrupt store: {:?}",
                rep.text
            );
        }
        assert_eq!(fs::read_to_string(&store_path).unwrap(), corrupt);
    });
}

// Mirrors upstream TestRouter_NoFrontendForConvDropsReply.
fn router_no_frontend_for_conv_drops_reply() {
    block_on(async {
        let stub_dir = TempDir::new("r-nofe-stub");
        let store_dir = TempDir::new("r-nofe-store");
        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let other = Arc::new(FakeFrontend::new("telegram"));
        let r = Router::new(
            vec![other.clone() as Arc<dyn Frontend>],
            store,
            ex,
            RouterConfig::default(),
        );
        let (_src, sig) = CancelSource::new();

        r.handle(sig, inbound("hi", "e1")).await;
        assert!(other.sent().is_empty());
    });
}

struct RecordingSpeaker {
    log: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl ReplySpeaker for RecordingSpeaker {
    fn speak<'a>(
        &'a self,
        _cancel: CancelSignal,
        conv: &'a ConvID,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("speak:{conv}:{text}"));
            if self.fail {
                return Err("tts backend down".into());
            }
            Ok(())
        })
    }
}

struct OrderedFrontend {
    inner: FakeFrontend,
    log: Arc<Mutex<Vec<String>>>,
}

impl Frontend for OrderedFrontend {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn run<'a>(
        &'a self,
        cancel: CancelSignal,
        inbound: mpsc::Sender<Inbound>,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        self.inner.run(cancel, inbound)
    }

    fn send<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        reply: Reply,
    ) -> BoxFuture<'a, Result<(), FrontendError>> {
        Box::pin(async move {
            self.log
                .lock()
                .unwrap()
                .push(format!("send:{conv}:{}", reply.text));
            self.inner.send(cancel, conv, reply).await
        })
    }
}

// Mirrors upstream speaker_test.go:433,465 — ReplySpeaker runs AFTER Send and failure never blocks text.
fn router_speaker_called_after_send_and_best_effort() {
    block_on(async {
        let stub_dir = TempDir::new("r-spk-stub");
        let store_dir = TempDir::new("r-spk-store");
        let proj = TempDir::new("r-spk-proj");
        let log = Arc::new(Mutex::new(Vec::<String>::new()));

        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let fe = Arc::new(OrderedFrontend {
            inner: FakeFrontend::new("feishu"),
            log: Arc::clone(&log),
        });
        let spk = Arc::new(RecordingSpeaker {
            log: Arc::clone(&log),
            fail: true,
        });
        let r = Router::new(
            vec![fe.clone() as Arc<dyn Frontend>],
            store,
            ex,
            RouterConfig {
                speaker: Some(spk),
                ..RouterConfig::default()
            },
        );
        let (_src, sig) = CancelSource::new();

        r.handle(
            sig.clone(),
            inbound(&format!("/bind {}", proj.path().display()), "e1"),
        )
        .await;
        r.handle(sig, inbound("hello voice", "e2")).await;

        assert_eq!(fe.inner.sent().len(), 2);
        assert_eq!(fe.inner.sent()[1].1.text, "Hello hello voice");

        let entries = log.lock().unwrap().clone();
        assert_eq!(entries.len(), 4);
        assert!(entries[0].starts_with("send:feishu:c1:已绑定"));
        assert!(entries[1].starts_with("speak:feishu:c1:已绑定"));
        assert_eq!(entries[2], "send:feishu:c1:Hello hello voice");
        assert_eq!(entries[3], "speak:feishu:c1:Hello hello voice");
    });
}

// T6 full closed-loop test: StreamFake -> serve() -> Router -> Executor -> stub -> ReplySpeaker -> graceful drain.
fn controlplane_full_e2e_loop_with_stream_speaker_and_serve() {
    block_on(async {
        let stub_dir = TempDir::new("e2e-stub");
        let store_dir = TempDir::new("e2e-store");
        let proj = TempDir::new("e2e-proj");
        let spk_log = Arc::new(Mutex::new(Vec::<String>::new()));

        let ex = Arc::new(Executor::new(ExecutorConfig {
            binary: std::env::current_exe().unwrap(),
            timeout: Duration::from_secs(15),
            env: vec![("CP_STUB_DIR".into(), stub_dir.path().display().to_string())],
            ..ExecutorConfig::default()
        }));
        let store = Arc::new(BindingStore::open_at(
            store_dir.path().join("bindings.json"),
        ));
        let fe = StreamFake::new("web", false);
        let spk = Arc::new(RecordingSpeaker {
            log: Arc::clone(&spk_log),
            fail: false,
        });
        let router = Arc::new(Router::new(
            vec![fe.clone() as Arc<dyn Frontend>],
            Arc::clone(&store),
            ex,
            RouterConfig {
                speaker: Some(spk),
                ..RouterConfig::default()
            },
        ));

        let conv = ConvID::new("web", "session-1").unwrap();
        let (cancel_src, cancel_sig) = CancelSource::new();
        let fe_src: Arc<dyn Frontend> = fe.clone();
        let router_h = Arc::clone(&router);
        let serve_task = tokio::spawn(async move {
            serve(
                cancel_sig,
                vec![fe_src],
                move |hc, msg| {
                    let r = Arc::clone(&router_h);
                    async move {
                        r.handle(hc, msg).await;
                    }
                },
                ServeConfig::default(),
            )
            .await
        });

        fe.inner
            .push(Inbound {
                conv: conv.clone(),
                text: format!("/bind {}", proj.path().display()),
                sender: "u".into(),
                event_id: "e1".into(),
                direct_at: true,
            })
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fe.inner.sent().is_empty() {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        fe.inner
            .push(Inbound {
                conv: conv.clone(),
                text: "end to end".into(),
                sender: "u".into(),
                event_id: "e2".into(),
                direct_at: true,
            })
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while fe.inner.sent().len() < 2 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        // Exercise /cancel on idle inside the full serve loop before shutting down.
        fe.inner
            .push(Inbound {
                conv: conv.clone(),
                text: "/cancel".into(),
                sender: "u".into(),
                event_id: "e3".into(),
                direct_at: true,
            })
            .unwrap();

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fe.inner.sent().len() < 3 || spk_log.lock().unwrap().len() < 3 {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        cancel_src.cancel();
        let res = tokio::time::timeout(Duration::from_secs(5), serve_task)
            .await
            .expect("serve drain timeout")
            .unwrap();
        assert_eq!(exit_code(res.as_ref().err()), EXIT_CLEAN);
        assert_eq!(store.get(&conv).unwrap().session_id, "S1");
        let (events, order, _) = fe.recorded();
        assert_eq!(events.len(), 6);
        assert_eq!(order[order.len() - 2], "send:Hello end to end");
        assert!(order.last().unwrap().contains("没有正在运行的任务"));
        assert_eq!(
            spk_log.lock().unwrap()[1],
            "speak:web:session-1:Hello end to end"
        );
    });
}
