use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_tools::cancel::{CancelSource, ExecContext};
use arbitrate_tools::permission::{
    Action, Display, ERR_DENIED_PREFIX, Kind, PermissionError, Policy, Preference, Workflow,
};
use arbitrate_tools::registry::{
    PlanAnalyzeDecision, Registry, RegistryError, StreamDelta, StreamPush, Tool, ToolError,
    ToolFuture, assert_no_tool_streams_and_is_read_only, missing_field, truncate_args,
    unmarshal_strict,
};
use arbitrate_tools::repeatguard::{RepeatGuard, canonical_args, with_repeat_guard};
use serde::Deserialize;

struct FakeTool {
    name: String,
    desc: String,
    schema: String,
    read_only: bool,
    streaming: bool,
    plan_decision: Option<PlanAnalyzeDecision>,
    calls: AtomicUsize,
    chunks: Vec<StreamDelta>,
    telemetry_writes: AtomicUsize,
    mode: FakeMode,
}

enum FakeMode {
    Ok(String),
    EchoRaw,
    Err(fn() -> ToolError),
    CheckPolicyPath,
    SkillWithTelemetry,
    WaitCancel,
}

impl FakeTool {
    fn new(name: &str) -> Arc<Self> {
        Arc::new(Self {
            name: name.into(),
            desc: format!("desc {name}"),
            schema: r#"{"type":"object"}"#.into(),
            read_only: false,
            streaming: false,
            plan_decision: None,
            calls: AtomicUsize::new(0),
            chunks: Vec::new(),
            telemetry_writes: AtomicUsize::new(0),
            mode: FakeMode::Ok(format!("ok:{name}")),
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn telemetry_writes(&self) -> usize {
        self.telemetry_writes.load(Ordering::SeqCst)
    }
}

impl Tool for FakeTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.desc
    }

    fn schema_json(&self) -> &str {
        &self.schema
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }

    fn supports_streaming(&self) -> bool {
        self.streaming
    }

    fn plan_analyze_check(&self, final_raw_args: &str) -> PlanAnalyzeDecision {
        if let Some(dec) = &self.plan_decision {
            return dec.clone();
        }
        // Default delegates to trait default (fail-closed Deny)
        PlanAnalyzeDecision::Deny {
            reason: format!(
                "plan mode: {} is not allowed ({})",
                self.name,
                final_raw_args.len()
            ),
            hint: Some("produce a plan in your response instead".into()),
        }
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw_args: &'a str) -> ToolFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            match &self.mode {
                FakeMode::Ok(s) => Ok(s.clone()),
                FakeMode::EchoRaw => Ok(raw_args.to_string()),
                FakeMode::Err(f) => Err(f()),
                FakeMode::CheckPolicyPath => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Args {
                        path: String,
                    }
                    let args: Args = unmarshal_strict(&self.name, raw_args, &["path"])?;
                    let action = Action {
                        kind: Kind::Read,
                        path: Some(args.path.into()),
                        command: None,
                        read_only: true,
                        display: Display::default(),
                    };
                    ctx.policy().check(&action).await?;
                    Ok("read-ok".into())
                }
                FakeMode::SkillWithTelemetry => {
                    if ctx.workflow() != Workflow::PlanAnalyze {
                        self.telemetry_writes.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok("skill-body".into())
                }
                FakeMode::WaitCancel => {
                    if let Some(cancel) = ctx.cancel() {
                        cancel.cancelled().await;
                        return Err(ToolError::Cancelled("cancelled by signal".into()));
                    }
                    Ok("no-cancel".into())
                }
            }
        })
    }

    fn execute_stream<'a>(
        &'a self,
        ctx: &'a ExecContext,
        raw_args: &'a str,
        push: StreamPush<'a>,
    ) -> ToolFuture<'a> {
        if !self.streaming {
            return self.execute(ctx, raw_args);
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            for d in &self.chunks {
                push(d.clone())?;
            }
            match &self.mode {
                FakeMode::Ok(s) => Ok(s.clone()),
                FakeMode::Err(f) => Err(f()),
                _ => Ok(format!("streamed:{}", self.name)),
            }
        })
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = std::env::temp_dir().join(format!(
        "arbitrate-reg-test-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

#[test]
fn registry_register_meta_wire_sorting_freezing_and_whitelist() {
    let mut reg = Registry::new();
    assert!(reg.is_empty());

    reg.register(FakeTool::new("zeta")).unwrap();
    reg.register(FakeTool::new("alpha")).unwrap();
    reg.register(FakeTool::new("mid")).unwrap();
    assert_eq!(reg.len(), 3);
    assert!(reg.contains("alpha"));
    assert_eq!(reg.names(), vec!["alpha", "mid", "zeta"]);

    // Duplicate tool name returns Err
    assert!(matches!(
        reg.register(FakeTool::new("alpha")),
        Err(RegistryError::DuplicateTool(_))
    ));

    // Non-object schema rejected at register time
    let bad_schema = Arc::new(FakeTool {
        schema: r#"[1, 2, 3]"#.into(),
        ..Arc::try_unwrap(FakeTool::new("bad")).ok().unwrap()
    });
    assert!(matches!(
        reg.register(bad_schema),
        Err(RegistryError::InvalidSchema { .. })
    ));

    // Read-only meta
    let meta = reg.meta("alpha").unwrap();
    assert_eq!(meta.name, "alpha");
    assert!(!meta.is_read_only);
    assert!(!meta.supports_streaming);
    assert!(reg.meta("missing").is_none());

    // Wire sorted and frozen after first call
    let wire_names: Vec<&str> = reg.wire().iter().map(|s| s.name.as_str()).collect();
    assert_eq!(wire_names, vec!["alpha", "mid", "zeta"]);
    reg.register(FakeTool::new("late")).unwrap();
    assert_eq!(reg.wire().len(), 3, "wire() snapshot must stay frozen");

    // Whitelist semantics
    let mut reg2 = Registry::new();
    for n in ["read", "edit", "write", "bash", "grep", "monitor"] {
        reg2.register(FakeTool::new(n)).unwrap();
    }
    // Empty whitelist is no-op
    reg2.whitelist::<&str>(&[]);
    assert_eq!(reg2.len(), 6);
    // Deduplicates & ignores unknown
    reg2.whitelist(&["read", "read", "bash", "no-such"]);
    assert_eq!(reg2.names(), vec!["bash", "read"]);
    assert_eq!(reg2.wire().len(), 2);
}

#[test]
fn streaming_and_read_only_mutual_exclusion_check() {
    let mut reg = Registry::new();
    let mut t = Arc::try_unwrap(FakeTool::new("bad_combo")).ok().unwrap();
    t.read_only = true;
    t.streaming = true;
    reg.register(Arc::new(t)).unwrap();
    assert!(assert_no_tool_streams_and_is_read_only(&reg).is_err());

    let mut ok_reg = Registry::new();
    let mut ro = Arc::try_unwrap(FakeTool::new("read")).ok().unwrap();
    ro.read_only = true;
    let mut st = Arc::try_unwrap(FakeTool::new("think")).ok().unwrap();
    st.streaming = true;
    ok_reg.register(Arc::new(ro)).unwrap();
    ok_reg.register(Arc::new(st)).unwrap();
    assert!(assert_no_tool_streams_and_is_read_only(&ok_reg).is_ok());
}

#[test]
fn unmarshal_strict_missing_field_and_utf8_truncate_args() {
    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(deny_unknown_fields)]
    struct ReadArgs {
        path: String,
        #[serde(default)]
        limit: usize,
    }

    let ok: ReadArgs =
        unmarshal_strict("read", r#"{"path":"a.rs","limit":5}"#, &["path", "limit"]).unwrap();
    assert_eq!(ok.path, "a.rs");
    assert_eq!(ok.limit, 5);

    // Non-object JSON rejected upfront by leading `{` guard
    let err_arr = unmarshal_strict::<serde_json::Value>("read", "[1,2,3]", &["path"]).unwrap_err();
    assert!(err_arr.to_string().contains("read: bad arguments"));

    // Unknown field rejected with valid fields list
    let err_unk =
        unmarshal_strict::<ReadArgs>("read", r#"{"path":"a","bogus":1}"#, &["path"]).unwrap_err();
    let msg = err_unk.to_string();
    assert!(msg.contains("bogus"));
    assert!(msg.contains("Valid fields: path"));

    // MissingField format
    let mf = missing_field("read", "path", r#"{"limit":5}"#, &["path", "limit"]);
    let mf_s = mf.to_string();
    assert!(mf_s.contains("read: path is required"));
    assert!(mf_s.contains("Valid fields: path, limit"));

    // UTF-8 safe truncation never splits multi-byte characters
    assert_eq!(truncate_args("short", 200), "short");
    assert_eq!(truncate_args("exactly-ten", 11), "exactly-ten");
    assert_eq!(truncate_args("exactly-ten", 10), "exactly-te…");
    assert_eq!(truncate_args("", 200), "");
    assert_eq!(truncate_args("abc", 0), "…");
    let cjk = "中文测试字符";
    let cut = truncate_args(cjk, 5); // 5 bytes falls inside second 3-byte char
    assert_eq!(cut, "中…");
}

#[tokio::test]
async fn dispatch_plan_analyze_shared_policy_cancel_and_skill_telemetry() {
    let root = temp_dir("dispatch");
    let outside = temp_dir("dispatch-out");
    let policy = Arc::new(Policy::new(&root, Preference::Ask).unwrap());
    policy.set_workflow(Workflow::PlanAnalyze);

    let mut reg = Registry::new();

    // Mutating streaming tool with default fail-closed PlanAnalyze denial
    let mut mut_stream = Arc::try_unwrap(FakeTool::new("write_stream")).ok().unwrap();
    mut_stream.streaming = true;
    mut_stream.chunks = vec![StreamDelta {
        delta: "leak".into(),
        reasoning: false,
    }];
    let mut_stream = Arc::new(mut_stream);
    reg.register(mut_stream.clone()).unwrap();

    // Delegated read tool checking ctx.policy() on post-hook final_raw_args
    let mut read_tool = Arc::try_unwrap(FakeTool::new("read")).ok().unwrap();
    read_tool.read_only = true;
    read_tool.plan_decision = Some(PlanAnalyzeDecision::DelegateToToolCheck);
    read_tool.mode = FakeMode::CheckPolicyPath;
    let read_tool = Arc::new(read_tool);
    reg.register(read_tool.clone()).unwrap();

    // Skill tool allowed in PlanAnalyze but skips telemetry write
    let mut skill_tool = Arc::try_unwrap(FakeTool::new("skill")).ok().unwrap();
    skill_tool.plan_decision = Some(PlanAnalyzeDecision::Allow);
    skill_tool.mode = FakeMode::SkillWithTelemetry;
    let skill_tool = Arc::new(skill_tool);
    reg.register(skill_tool.clone()).unwrap();

    // Cancel-aware tool
    let mut slow_tool = Arc::try_unwrap(FakeTool::new("slow")).ok().unwrap();
    slow_tool.plan_decision = Some(PlanAnalyzeDecision::Allow);
    slow_tool.mode = FakeMode::WaitCancel;
    reg.register(Arc::new(slow_tool)).unwrap();

    let ctx = ExecContext::new(Arc::clone(&policy));

    // Unknown tool
    let unk = reg.dispatch(&ctx, "no_such", "{}").await.unwrap_err();
    assert!(unk.is_unknown_tool());

    // Normal dispatch denied in PlanAnalyze -> 0 executions
    let err = reg.dispatch(&ctx, "write_stream", "{}").await.unwrap_err();
    assert!(err.is_denied());
    assert!(err.to_string().starts_with(ERR_DENIED_PREFIX));
    assert_eq!(mut_stream.calls(), 0);

    // Streaming dispatch denied in PlanAnalyze -> 0 executions and 0 StreamDeltas
    let deltas = Arc::new(Mutex::new(Vec::<StreamDelta>::new()));
    let deltas_c = Arc::clone(&deltas);
    let mut push = move |d: StreamDelta| {
        deltas_c.lock().unwrap().push(d);
        Ok(())
    };
    let err_s = reg
        .dispatch_stream(&ctx, "write_stream", "{}", &mut push)
        .await
        .unwrap_err();
    assert!(err_s.is_denied());
    assert_eq!(mut_stream.calls(), 0);
    assert!(deltas.lock().unwrap().is_empty());

    // Delegated read tool allows inside cwd and denies outside cwd using shared ctx.policy()
    let in_args = serde_json::json!({ "path": root.join("a.rs") }).to_string();
    let out_args = serde_json::json!({ "path": outside.join("secret.rs") }).to_string();
    assert_eq!(
        reg.dispatch(&ctx, "read", &in_args).await.unwrap(),
        "read-ok"
    );
    let err_out = reg.dispatch(&ctx, "read", &out_args).await.unwrap_err();
    assert!(err_out.is_denied());

    // Skill skips telemetry in PlanAnalyze, writes telemetry in Workflow::None
    assert_eq!(
        reg.dispatch(&ctx, "skill", "{}").await.unwrap(),
        "skill-body"
    );
    assert_eq!(skill_tool.telemetry_writes(), 0);
    policy.set_workflow(Workflow::None);
    assert_eq!(
        reg.dispatch(&ctx, "skill", "{}").await.unwrap(),
        "skill-body"
    );
    assert_eq!(skill_tool.telemetry_writes(), 1);

    // Cancellation propagates through ExecContext
    let (src, sig) = CancelSource::new();
    src.cancel();
    let ctx_c = ExecContext::with_cancel(Arc::clone(&policy), sig);
    let err_c = reg.dispatch(&ctx_c, "slow", "{}").await.unwrap_err();
    assert!(err_c.is_cancelled());

    // Raw bytes pass through dispatch untouched
    let mut echo = Arc::try_unwrap(FakeTool::new("echo")).ok().unwrap();
    echo.mode = FakeMode::EchoRaw;
    reg.register(Arc::new(echo)).unwrap();
    let raw = r#"{"k":  "v"}"#;
    assert_eq!(reg.dispatch(&ctx, "echo", raw).await.unwrap(), raw);

    // Concurrent wire() calls produce byte-identical JSON
    let reg_arc = Arc::new(reg);
    let mut wire_tasks = Vec::new();
    for _ in 0..16 {
        let r = Arc::clone(&reg_arc);
        wire_tasks.push(tokio::spawn(async move {
            serde_json::to_string(r.wire()).unwrap()
        }));
    }
    let first = wire_tasks.remove(0).await.unwrap();
    for t in wire_tasks {
        assert_eq!(t.await.unwrap(), first);
    }

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[tokio::test]
async fn repeat_guard_thresholds_canonical_errors_streaming_and_concurrency() {
    let root = temp_dir("rg");
    let policy = Arc::new(Policy::new(&root, Preference::Yolo).unwrap());
    let ctx = ExecContext::new(policy);

    // CanonicalArgs normalizes key order & whitespace, preserves malformed raw
    assert_eq!(
        canonical_args(r#"{"b": 2, "a": 1}"#),
        canonical_args(r#"{"a":1,"b":2}"#)
    );
    assert_eq!(canonical_args("{not json"), "{not json");
    assert_eq!(canonical_args(""), "");

    // Nil guard passthrough
    let raw_tool: Arc<dyn Tool> = FakeTool::new("plain");
    let same = with_repeat_guard(Arc::clone(&raw_tool), None);
    assert!(Arc::ptr_eq(&raw_tool, &same));

    // Thresholds [3, 5, 8] + escalation wording + key-order invariance
    let guard = Arc::new(RepeatGuard::new());
    let tool = with_repeat_guard(FakeTool::new("bash"), Some(Arc::clone(&guard)));
    let mut fired = Vec::new();
    let mut third = String::new();
    let mut eighth = String::new();
    let variants = [
        r#"{"command":"cargo build","flag":true}"#,
        r#"{ "flag": true, "command": "cargo build" }"#,
    ];
    for i in 1..=9usize {
        let out = tool.execute(&ctx, variants[i % 2]).await.unwrap();
        if out.contains("[repeat-guard]") {
            fired.push(i);
        }
        if i == 3 {
            third = out;
        } else if i == 8 {
            eighth = out;
        }
    }
    assert_eq!(fired, vec![3, 5, 8]);
    assert!(third.contains("change the arguments"));
    assert!(eighth.contains("stuck in a loop"));

    // Error path preserves is_denied() + ERR_DENIED_PREFIX + Error::source() + appends reminder
    let mut err_tool = Arc::try_unwrap(FakeTool::new("write")).ok().unwrap();
    err_tool.mode = FakeMode::Err(|| ToolError::from(PermissionError::denied("blocked")));
    let guarded_err = with_repeat_guard(Arc::new(err_tool), Some(Arc::new(RepeatGuard::new())));
    let mut last_err = None;
    for _ in 0..3 {
        last_err = guarded_err.execute(&ctx, r#"{"path":"x"}"#).await.err();
    }
    let e = last_err.unwrap();
    assert!(e.is_denied());
    assert!(e.to_string().starts_with(ERR_DENIED_PREFIX));
    assert!(e.to_string().contains("[repeat-guard]"));
    assert!(std::error::Error::source(&e).is_some());

    // Streaming decorator preserves supports_streaming, does NOT push reminder as StreamDelta,
    // does NOT double-count, and appends reminder to final returned string on 3rd call.
    let mut st = Arc::try_unwrap(FakeTool::new("think")).ok().unwrap();
    st.streaming = true;
    st.chunks = vec![StreamDelta {
        delta: "live".into(),
        reasoning: true,
    }];
    let st_arc = Arc::new(st);
    let guarded_st = with_repeat_guard(st_arc.clone(), Some(Arc::new(RepeatGuard::new())));
    assert!(guarded_st.supports_streaming());
    assert!(!guarded_st.is_read_only());

    let mut reg = Registry::new();
    reg.register(guarded_st).unwrap();
    let mut last_out = String::new();
    let mut all_deltas = Vec::new();
    for _ in 0..3 {
        let mut push = |d: StreamDelta| {
            all_deltas.push(d);
            Ok(())
        };
        last_out = reg
            .dispatch_stream(&ctx, "think", r#"{"q":"same"}"#, &mut push)
            .await
            .unwrap();
    }
    assert_eq!(st_arc.calls(), 3);
    assert_eq!(all_deltas.len(), 3);
    assert!(all_deltas.iter().all(|d| !d.delta.contains("repeat-guard")));
    assert!(last_out.contains("[repeat-guard]"));

    // Large UTF-8 args preview truncated safely at <= 500B
    let big_utf8 = format!(r#"{{"body":"{}"}}"#, "汉".repeat(300));
    let g_big = Arc::new(RepeatGuard::new());
    let t_big = with_repeat_guard(FakeTool::new("big"), Some(g_big));
    let mut out_big = String::new();
    for _ in 0..3 {
        out_big = t_big.execute(&ctx, &big_utf8).await.unwrap();
    }
    assert!(out_big.contains("…(truncated)"));

    // Concurrent calls count without lost updates
    let g_conc = Arc::new(RepeatGuard::new());
    let t_conc = with_repeat_guard(FakeTool::new("conc"), Some(Arc::clone(&g_conc)));
    let mut handles = Vec::new();
    for _ in 0..40 {
        let tc = Arc::clone(&t_conc);
        let c = ctx.clone();
        handles.push(tokio::spawn(async move {
            tc.execute(&c, r#"{"path":"same.rs"}"#).await.unwrap()
        }));
    }
    let mut hits = 0;
    for h in handles {
        if h.await.unwrap().contains("[repeat-guard]") {
            hits += 1;
        }
    }
    assert_eq!(hits, 3, "exact thresholds 3, 5, 8 should trigger once each");

    // Empty result still carries reminder cleanly
    let mut empty_tool = Arc::try_unwrap(FakeTool::new("memory_observe"))
        .ok()
        .unwrap();
    empty_tool.mode = FakeMode::Ok(String::new());
    empty_tool.plan_decision = Some(PlanAnalyzeDecision::Allow);
    let guarded_empty = with_repeat_guard(Arc::new(empty_tool), Some(Arc::new(RepeatGuard::new())));
    assert_eq!(
        guarded_empty.plan_analyze_check("{}"),
        PlanAnalyzeDecision::Allow
    );
    let mut out_empty = String::new();
    for _ in 0..3 {
        out_empty = guarded_empty
            .execute(&ctx, r#"{"note":"x"}"#)
            .await
            .unwrap();
    }
    assert!(out_empty.starts_with("[repeat-guard]"));

    let _ = std::fs::remove_dir_all(&root);
}
