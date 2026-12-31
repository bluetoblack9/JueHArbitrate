use std::fs;
use std::future::{pending, ready};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use arbitrate_core::paths::{Paths, project_mcp_json};
use arbitrate_tools::{
    cancel::{CancelSource, ExecContext},
    mcp::{Client, Limits},
    mcpconfig::{self, Assembly, Authorization},
    mcptool::{DiscoveryOptions, load_servers, prompt_section},
    permission::{Policy, Preference, Workflow},
    registry::{Registry, Tool, ToolError, ToolFuture},
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-registry-mcp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }

    fn assembly(
        &self,
        user: &str,
        project: &str,
        authorize: impl FnOnce(&std::path::Path, &std::path::Path, &str) -> Authorization,
    ) -> Assembly {
        let paths = Paths::from_root(&self.0);
        fs::write(paths.mcp_config(), user).unwrap();
        let path = project_mcp_json(&self.0);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, project).unwrap();
        mcpconfig::assemble(
            mcpconfig::load_user(&paths),
            mcpconfig::load_project(&self.0, authorize),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Static(&'static str);
impl Tool for Static {
    fn name(&self) -> &str {
        self.0
    }
    fn description(&self) -> &str {
        ""
    }
    fn schema_json(&self) -> &str {
        "{}"
    }
    fn execute<'a>(&'a self, _: &'a ExecContext, _: &'a str) -> ToolFuture<'a> {
        Box::pin(ready(Ok(String::new())))
    }
}

type Trace = Arc<Mutex<Vec<Value>>>;

fn peer(list: &'static str, trace: Trace, stall: bool) -> (Client, tokio::task::JoinHandle<()>) {
    let (client, server) = tokio::io::duplex(16 * 1024);
    let (read, write) = tokio::io::split(client);
    let client = Client::from_streams(read, write, Limits::default());
    let close = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server);
        let mut lines = BufReader::new(read).lines();
        while let Some(line) = lines.next_line().await.unwrap() {
            let value: Value = serde_json::from_str(&line).unwrap();
            trace.lock().unwrap().push(value.clone());
            let Some(id) = value.get("id") else {
                continue;
            };
            let result = match value["method"].as_str().unwrap() {
                "initialize" if stall => continue,
                "initialize" => r#"{"protocolVersion":"2024-11-05","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}"#.into(),
                "tools/list" => list.into(),
                "tools/call" => {
                    let flag = value["params"]["arguments"]["outcome"].as_str();
                    match flag {
                        Some("error") => r#"{"isError":true,"content":[{"type":"text","text":"from child"}]}"#.into(),
                        Some("empty") => r#"{"content":[{"type":"image"},{"type":"text","text":""}]}"#.into(),
                        _ => json!({"content":[{"type":"text","text":value["params"]["name"]},{"type":"text","text":"second"}]}).to_string(),
                    }
                }
                _ => panic!("unexpected request {value}"),
            };
            let frame = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#);
            if write
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
    });
    (client, close)
}

const SIMPLE: &str = r#"{"tools":[{"name":"raw","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}}]}"#;
const EMPTY: &str = r#"{"tools":[]}"#;

#[tokio::test]
async fn discovery_allows_cold_start_but_honors_explicit_deadlines() {
    let defaults = DiscoveryOptions::default();
    assert_eq!(defaults.discovery_timeout, Duration::from_secs(45));
    assert_eq!(defaults.call_timeout, Duration::from_secs(60));

    let fixture = Fixture::new();
    let assembly = fixture.assembly(
        r#"{"mcpServers":{"slow":{"command":"fixture"}}}"#,
        "{}",
        |_, _, _| Authorization::Approved,
    );
    let (_source, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    let discovery = tokio::time::timeout(
        Duration::from_secs(2),
        load_servers(
            &mut registry,
            &assembly,
            &cancel,
            DiscoveryOptions {
                discovery_timeout: Duration::from_millis(25),
                ..defaults
            },
            |_, _| pending(),
        ),
    )
    .await
    .expect("custom discovery deadline was ignored")
    .unwrap();
    assert!(discovery.servers.is_empty());
    assert_eq!(discovery.diagnostics.len(), 1);
    assert!(
        discovery.diagnostics[0]
            .to_string()
            .contains("connection deadline exceeded")
    );
}

#[tokio::test]
async fn child_projects_only_authorized_mcp_handles_and_does_not_close_them() {
    use arbitrate_state::skill::SkillSet;
    use arbitrate_tools::{
        askuser, bgjob, lspclient,
        tools::{
            BuiltinDependencies, DeepSeekTools, MemoryDependencies, SessionOptions, assemble_child,
            assemble_session, bash, plan, propose, skillinstall,
        },
    };

    struct Sink;
    impl propose::Sink for Sink {
        fn approved(&self, _: &[String], _: bool) {}
        fn adjust_requested(&self, _: &str) {}
        fn cancelled(&self) {}
    }

    let fixture = Fixture::new();
    let deps = || BuiltinDependencies {
        worktrees: None,
        ask_user: Arc::new(askuser::Policy::new(askuser::Mode::Disabled)),
        proposal_sink: Arc::new(Sink),
        proposal: Default::default(),
        plan: Arc::new(plan::Plan::new(None)),
        jobs: Arc::new(bgjob::Manager::new()),
        lsp: Arc::new(lspclient::Manager::new(&fixture.0)),
        bash: bash::BashOptions::default(),
        skills: Arc::new(SkillSet::new()),
        skill_stats: None,
        skill_install: skillinstall::SkillInstallOptions {
            cwd: fixture.0.clone(),
            user_skills_dir: fixture.0.join("skills"),
            tarball_fetcher: None,
            git_fetcher: None,
        },
        memory: MemoryDependencies {
            project: None,
            clock: Arc::new(|| 0),
            enqueue: None,
        },
        deepseek: None,
    };
    let assembly = fixture.assembly(
        r#"{"mcpServers":{"server":{"command":"fixture"}}}"#,
        "{}",
        |_, _, _| Authorization::Approved,
    );
    let (_, cancel) = CancelSource::new();
    let trace = Trace::default();
    let mut registry = Registry::new();
    registry
        .register(Arc::new(Static("server__forged")))
        .unwrap();
    registry.register(Arc::new(Static("think"))).unwrap();
    let discovery = load_servers(
        &mut registry,
        &assembly,
        &cancel,
        DiscoveryOptions::default(),
        |_, _| ready(Ok(peer(SIMPLE, trace.clone(), false).0)),
    )
    .await
    .unwrap();
    let parent = assemble_session(registry, deps(), SessionOptions::default(), None, &cancel)
        .await
        .unwrap();
    let mut child_deps = deps();
    child_deps.deepseek = Some(DeepSeekTools {
        client: Arc::new(arbitrate_deepseek::Client::new("fixture-key".into()).unwrap()),
        cost: None,
        fim_model: String::new(),
        think_settings: Arc::new(Default::default),
    });
    let child = assemble_child(
        &parent,
        &[
            "server__raw".into(),
            "server__forged".into(),
            "server__raw".into(),
            "think".into(),
        ],
        child_deps,
        SessionOptions::default(),
        None,
    )
    .unwrap();
    assert_eq!(child.registry().names(), ["server__raw"]);
    let policy = Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap());
    let ctx = ExecContext::new(policy.clone());
    policy.set_workflow(Workflow::PlanAnalyze);
    assert!(
        child
            .registry()
            .dispatch(&ctx, "server__raw", "{}")
            .await
            .unwrap_err()
            .is_denied()
    );
    policy.set_workflow(Workflow::None);
    assert_eq!(
        child
            .registry()
            .dispatch(&ctx, "server__raw", "{}")
            .await
            .unwrap(),
        "raw\nsecond"
    );
    assert!(child.shutdown().await.is_empty());
    drop(child);
    assert_eq!(
        parent
            .registry()
            .dispatch(&ctx, "server__raw", "{}")
            .await
            .unwrap(),
        "raw\nsecond"
    );
    assert_eq!(
        trace
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request["method"] == "tools/call")
            .count(),
        2
    );
    discovery.session.close().await.unwrap();
}

#[tokio::test]
async fn untrusted_project_never_connects_but_user_server_connects() {
    let fixture = Fixture::new();
    for reason in [
        "rejected",
        "empty trust store",
        "hooks-only approval",
        "digest mismatch",
    ] {
        let assembly = fixture.assembly(
            r#"{"mcpServers":{"user":{"command":"fixture"}}}"#,
            r#"{"mcpServers":{"project":{"command":"fixture"}}}"#,
            |_, _, _| Authorization::Skip(reason.into()),
        );
        let (_, cancel) = CancelSource::new();
        let mut registry = Registry::new();
        let mut connections = Vec::new();
        let discovery = load_servers(
            &mut registry,
            &assembly,
            &cancel,
            DiscoveryOptions::default(),
            |name, _| {
                connections.push(name.to_owned());
                ready(Ok(peer(SIMPLE, Trace::default(), false).0))
            },
        )
        .await
        .unwrap();
        assert_eq!(connections, ["user"]);
        assert_eq!(registry.names(), ["user__raw"]);
        assert_eq!(discovery.diagnostics.len(), 1);
        discovery.session.close().await.unwrap();
    }
}

#[tokio::test]
async fn approval_uses_the_same_bytes_after_file_changes() {
    let fixture = Fixture::new();
    let approved = fixture.assembly(
        "{}",
        r#"{"mcpServers":{"original":{"command":"original"}}}"#,
        |_, file, digest| {
            assert_eq!(
                digest,
                "2a98cadbfe23ccdf9cb6adbe38a5e44dd1d9c160e929634a6f0bcb27486685ce"
            );
            fs::write(
                file,
                r#"{"mcpServers":{"replacement":{"command":"replacement"}}}"#,
            )
            .unwrap();
            Authorization::Approved
        },
    );
    let (_, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    let discovery = load_servers(
        &mut registry,
        &approved,
        &cancel,
        DiscoveryOptions::default(),
        |name, server| {
            assert_eq!(name, "original");
            assert_eq!(server.entry.command, "original");
            assert_eq!(server.project_cwd(), Some(fixture.0.as_path()));
            ready(Ok(peer(SIMPLE, Trace::default(), false).0))
        },
    )
    .await
    .unwrap();
    assert_eq!(registry.names(), ["original__raw"]);
    discovery.session.close().await.unwrap();
}

#[tokio::test]
async fn discovery_orders_servers_and_continues_after_failure() {
    let fixture = Fixture::new();
    let assembly = fixture.assembly(r#"{"mcpServers":{"z":{"command":"fixture"},"a":{"command":"fixture"},"m":{"command":"fixture"}}}"#, "{}", |_, _, _| Authorization::Approved);
    let (_, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    let mut connections = Vec::new();
    let mut peers = Vec::new();
    let discovery = load_servers(
        &mut registry,
        &assembly,
        &cancel,
        DiscoveryOptions::default(),
        |name, _| {
            connections.push(name.to_owned());
            let data = match name {
                "a" => r#"{"tools":[],"nextCursor":"page"}"#,
                "m" => EMPTY,
                _ => SIMPLE,
            };
            let (client, task) = peer(data, Trace::default(), false);
            peers.push(task);
            ready(Ok(client))
        },
    )
    .await
    .unwrap();
    assert_eq!(connections, ["a", "m", "z"]);
    assert_eq!(registry.names(), ["z__raw"]);
    assert_eq!(discovery.diagnostics.len(), 1);
    assert!(discovery.diagnostics[0].to_string().contains("paginated"));
    for task in peers.drain(..2) {
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
    discovery.session.close().await.unwrap();
    peers.pop().unwrap().await.unwrap();
}

#[tokio::test]
async fn no_prefix_respects_static_reserved_and_discovered_names() {
    let fixture = Fixture::new();
    let assembly = fixture.assembly(r#"{"mcpServers":{"b":{"command":"fixture","prefix":false},"a":{"command":"fixture","prefix":false}}}"#, "{}", |_, _, _| Authorization::Approved);
    let (_, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    registry.register(Arc::new(Static("local"))).unwrap();
    registry.register(Arc::new(Static("a__local"))).unwrap();
    let discovery = load_servers(&mut registry, &assembly, &cancel, DiscoveryOptions::default(), |name, _| {
        let tools = if name == "a" {
            r#"{"tools":[{"name":"raw","inputSchema":{}},{"name":"local","inputSchema":{}},{"name":"agent","inputSchema":{}},{"name":"enter_worktree","inputSchema":{}},{"name":"exit_worktree","inputSchema":{}},{"name":"schedule_wakeup","inputSchema":{}},{"name":"dupe","inputSchema":{}},{"name":"dupe","inputSchema":{"type":"integer"}},{"name":"invalid","inputSchema":[]},{"name":"missing"},{"name":"","inputSchema":{}}]}"#
        } else { SIMPLE };
        ready(Ok(peer(tools, Trace::default(), false).0))
    }).await.unwrap();
    assert_eq!(
        registry.names(),
        [
            "a__agent",
            "a__enter_worktree",
            "a__exit_worktree",
            "a__local",
            "a__schedule_wakeup",
            "b__raw",
            "local",
            "raw",
        ]
    );
    assert_eq!(discovery.diagnostics.len(), 5);
    discovery.session.close().await.unwrap();
}

#[tokio::test]
async fn registry_dispatch_uses_original_tool_name_and_maps_results() {
    let fixture = Fixture::new();
    let assembly = fixture.assembly(
        r#"{"mcpServers":{"a":{"command":"fixture"}}}"#,
        "{}",
        |_, _, _| Authorization::Approved,
    );
    let (source, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    let trace = Trace::default();
    let discovery = load_servers(
        &mut registry,
        &assembly,
        &cancel,
        DiscoveryOptions::default(),
        |_, _| ready(Ok(peer(SIMPLE, Arc::clone(&trace), false).0)),
    )
    .await
    .unwrap();
    let live = ExecContext::with_cancel(
        Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap()),
        cancel,
    );
    let analysis_policy = Arc::new(Policy::new(&fixture.0, Preference::Deny).unwrap());
    analysis_policy.set_workflow(Workflow::PlanAnalyze);
    let analysis = ExecContext::new(analysis_policy);
    assert!(
        registry
            .dispatch(&analysis, "a__raw", "{}")
            .await
            .unwrap_err()
            .is_denied()
    );
    assert!(!registry.meta("a__raw").unwrap().is_read_only);
    assert!(!registry.meta("a__raw").unwrap().supports_streaming);
    for args in ["null", "[]", "'broken'"] {
        assert!(matches!(
            registry.dispatch(&live, "a__raw", args).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
    assert_eq!(
        registry
            .dispatch(&live, "a__raw", r#"{"custom":7}"#)
            .await
            .unwrap(),
        "raw\nsecond"
    );
    assert_eq!(
        registry
            .dispatch(&live, "a__raw", r#"{"outcome":"empty"}"#)
            .await
            .unwrap(),
        "mcptool a__raw: (empty response)"
    );
    let error = registry
        .dispatch(&live, "a__raw", r#"{"outcome":"error"}"#)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ToolError::Execution(detail) if detail == "mcptool a__raw: tool error: from child")
    );
    source.cancel();
    assert!(
        registry
            .dispatch(&live, "a__raw", "{}")
            .await
            .unwrap_err()
            .is_cancelled()
    );
    let calls: Vec<_> = trace
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "tools/call")
        .cloned()
        .collect();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[0]["params"],
        json!({"name":"raw","arguments":{"custom":7}})
    );
    discovery.session.close().await.unwrap();
}

#[tokio::test]
async fn prompt_tiers_and_schema_document_order() {
    let fixture = Fixture::new();
    let assembly = fixture.assembly(r#"{"mcpServers":{"semble":{"command":"fixture"},"hint":{"command":"fixture","hint":"  first\n\n  second  "},"generic":{"command":"fixture"}}}"#, "{}", |_, _, _| Authorization::Approved);
    let (_, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    let listings = r#"{"tools":[{"name":"z","description":"  First\n sentence. More. ","inputSchema":{"properties":{"doc_last":{},"doc_first":{}},"required":["doc_last"]}},{"name":"a","inputSchema":{"properties":[]}}]}"#;
    let discovery = load_servers(
        &mut registry,
        &assembly,
        &cancel,
        DiscoveryOptions::default(),
        |_, _| ready(Ok(peer(listings, Trace::default(), false).0)),
    )
    .await
    .unwrap();
    let prompt = prompt_section(&discovery.servers, assembly.prompt_enabled());
    assert_eq!(
        prompt,
        concat!(
            "MCP tools (external servers loaded this session):\n\n",
            "- generic (external MCP server):\n",
            "  Tools: generic__a(), generic__z(doc_last, doc_first?).\n",
            "  First sentence.\n\n",
            "- hint:\n",
            "  Tools: hint__a(), hint__z(doc_last, doc_first?).\n",
            "  first\n\n    second\n\n",
            "- semble (semantic code search, local & indexed):\n",
            "  Tools: semble__a(), semble__z(doc_last, doc_first?).\n",
            "  Routing: natural-language intent (\"where is auth handled\", \"find the retry\n",
            "  logic\") → semble__search; known exact symbol/string → grep (cheaper, exact).\n",
            "  After reading a hit, semble__find_related(file, line) finds semantically\n",
            "  similar code. Follow up with read() for exact line context before editing.\n",
        )
    );
    assert!(prompt_section(&discovery.servers, false).is_empty());
    assert!(prompt_section(&[], true).is_empty());
    discovery.session.close().await.unwrap();
}

#[tokio::test]
async fn frozen_registry_is_rejected_before_connecting() {
    let fixture = Fixture::new();
    let assembly = fixture.assembly(
        r#"{"mcpServers":{"a":{"command":"fixture"}}}"#,
        "{}",
        |_, _, _| Authorization::Approved,
    );
    let (_, cancel) = CancelSource::new();
    let mut registry = Registry::new();
    assert!(!registry.is_frozen());
    registry.wire();
    assert!(registry.is_frozen());
    let result = load_servers(
        &mut registry,
        &assembly,
        &cancel,
        DiscoveryOptions::default(),
        |_, _| {
            panic!("must reject before connecting");
            #[allow(unreachable_code)]
            pending::<Result<Client, arbitrate_tools::mcp::Error>>()
        },
    )
    .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn interrupted_discovery_closes_every_connected_service_without_registering() {
    for abort in [true, false] {
        let fixture = Fixture::new();
        let assembly = fixture.assembly(r#"{"mcpServers":{"a":{"command":"fixture"},"b":{"command":"fixture"},"c":{"command":"fixture"}}}"#, "{}", |_, _, _| Authorization::Approved);
        let (source, cancel) = CancelSource::new();
        let mut registry = Registry::new();
        registry.register(Arc::new(Static("local"))).unwrap();
        let mut peers = Vec::new();
        let trace = Trace::default();
        let mut discovery = Box::pin(load_servers(
            &mut registry,
            &assembly,
            &cancel,
            DiscoveryOptions::default(),
            |name, _| {
                assert_ne!(name, "c");
                let (client, task) = peer(SIMPLE, Arc::clone(&trace), name == "b");
                peers.push(task);
                ready(Ok(client))
            },
        ));
        tokio::select! {
            _ = &mut discovery => panic!("discovery returned during B's stalled handshake"),
            _ = tokio::time::timeout(Duration::from_secs(1), async {
                while trace.lock().unwrap().len() < 4 {
                    tokio::task::yield_now().await;
                }
            }) => assert_eq!(trace.lock().unwrap().len(), 4),
        }
        if !abort {
            source.cancel();
            assert!(discovery.as_mut().await.is_err());
        }
        drop(discovery);
        assert_eq!(registry.names(), ["local"]);
        assert_eq!(peers.len(), 2);
        for task in peers {
            tokio::time::timeout(Duration::from_secs(1), task)
                .await
                .unwrap()
                .unwrap();
        }
    }
}
