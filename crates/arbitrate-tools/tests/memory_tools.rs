use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arbitrate_core::paths::Paths;
use arbitrate_state::memory::{Entry, ProjectMemory};
use arbitrate_tools::callbacks::{
    ApprovalCallback, ApprovalDecision, ApprovalFuture, ApprovalRequest,
};
use arbitrate_tools::cancel::ExecContext;
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, ToolError};
use arbitrate_tools::tools::memorytool::{EnqueueFn, MemoryTools};

static NEXT_ROOT: AtomicUsize = AtomicUsize::new(0);
const CANDIDATE: &str = r#"{"name":"lesson","tagline":"Write atomically","content":"preserve good bytes","tags":["storage"]}"#;
const RECALL: &str = r#"{"name":"lesson"}"#;

struct Fixture {
    dir: PathBuf,
    cwd: PathBuf,
    paths: Paths,
    memory: Arc<ProjectMemory>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "arbitrate-memory-tool-{}-{}",
            std::process::id(),
            NEXT_ROOT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("project")).unwrap();
        let cwd = arbitrate_core::paths::canonical_project_root(&root.join("project")).unwrap();
        let paths = Paths::from_root(root.join("data"));
        let memory = Arc::new(ProjectMemory::load_or_create(&paths, &cwd, 20).unwrap());
        Self {
            dir: root,
            cwd,
            paths,
            memory,
        }
    }
    fn context(&self, preference: Preference) -> ExecContext {
        ExecContext::new(Arc::new(Policy::new(&self.cwd, preference).unwrap()))
    }
    fn reload(&self) -> ProjectMemory {
        ProjectMemory::load_read_only(&self.paths, &self.cwd)
            .unwrap()
            .unwrap()
    }
    fn auto_entry(&self) {
        let mut entry = Entry::new("lesson", "Write atomically", "the original rationale");
        entry.auto_sourced = true;
        entry.tags.push("Storage".into());
        self.memory.add(entry, 25).unwrap();
    }
    fn registry(&self, save: bool, enqueue: Option<EnqueueFn>) -> Registry {
        registry(Some(self.memory.clone()), save, enqueue)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn registry(
    memory: Option<Arc<ProjectMemory>>,
    save: bool,
    enqueue: Option<EnqueueFn>,
) -> Registry {
    let mut registry = Registry::new();
    for tool in MemoryTools::new(memory, Arc::new(|| 86_400), save, enqueue).into_tools() {
        registry.register(tool).unwrap();
    }
    registry
}

struct Approval {
    decide: ApprovalDecision,
    requests: Mutex<Vec<ApprovalRequest>>,
}

impl Approval {
    fn install(ctx: &ExecContext, decide: ApprovalDecision) -> Arc<Self> {
        let handler = Arc::new(Self {
            decide,
            requests: Mutex::new(Vec::new()),
        });
        ctx.policy().set_approval_callback(Some(handler.clone()));
        handler
    }
}
impl ApprovalCallback for Approval {
    fn approve<'a>(&'a self, request: &'a ApprovalRequest) -> ApprovalFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        Box::pin(async { Ok(self.decide.clone()) })
    }
}

#[tokio::test]
async fn recall_query_and_touch_are_distinct_effects() {
    let fixture = Fixture::new();
    fixture.auto_entry();
    let mut stale = Entry::new("old", "Write atomically", "old rationale");
    stale.stale_since = Some(40);
    fixture.memory.add(stale, 26).unwrap();
    let registry = fixture.registry(true, None);
    let ctx = fixture.context(Preference::Deny);
    let query = registry
        .dispatch(&ctx, "memory_recall", r#"{"query":"sToRaGe"}"#)
        .await
        .unwrap();
    assert!(query.contains("lesson: Write atomically") && query.contains("[Storage]"));
    let query = registry
        .dispatch(&ctx, "memory_recall", r#"{"query":"WrItE"}"#)
        .await
        .unwrap();
    assert!(!query.contains("old"));
    assert_eq!(fixture.reload().get("lesson").unwrap().recall_count, 0);
    assert!(
        registry
            .dispatch(&ctx, "memory_recall", r#"{"name":"old"}"#)
            .await
            .unwrap()
            .contains("old rationale")
    );
    for count in 0..3 {
        let response = registry
            .dispatch(&ctx, "memory_recall", RECALL)
            .await
            .unwrap();
        let old: Entry = serde_json::from_str(&response).unwrap();
        assert_eq!(old.content, "the original rationale");
        assert_eq!(old.recall_count, count);
        assert!(old.auto_sourced);
    }
    let saved = fixture.reload().get("lesson").unwrap();
    assert_eq!(saved.recall_count, 3);
    assert_eq!(saved.last_recalled_at, 86_400);
    assert!(!saved.auto_sourced);
    assert!(!registry.meta("memory_recall").unwrap().is_read_only);
    for bad in [
        r#"{"name":"lesson","query":""}"#,
        r#"{"name":"lesson","extra":true}"#,
        r#"{"name":null}"#,
    ] {
        assert!(matches!(
            registry.dispatch(&ctx, "memory_recall", bad).await,
            Err(ToolError::InvalidArgs(_))
        ));
    }
}

#[tokio::test]
async fn remembers_only_after_gate_and_reloads() {
    let fixture = Fixture::new();
    fixture.auto_entry();
    let registry = fixture.registry(true, None);
    let ctx = fixture.context(Preference::Ask);
    let rejected = Approval::install(&ctx, ApprovalDecision::Deny { reason: None });
    assert!(
        registry
            .dispatch(&ctx, "memory_remember", CANDIDATE)
            .await
            .unwrap_err()
            .is_denied()
    );
    assert_eq!(rejected.requests.lock().unwrap().len(), 1);
    assert_eq!(
        fixture.reload().get("lesson").unwrap().content,
        "the original rationale"
    );
    Approval::install(&ctx, ApprovalDecision::AllowOnce);
    assert!(
        registry
            .dispatch(&ctx, "memory_remember", CANDIDATE)
            .await
            .unwrap()
            .contains("remembered")
    );
    let entry = fixture.reload().get("lesson").unwrap();
    assert_eq!(
        (entry.created_at, entry.updated_at, entry.recall_count),
        (25, 86_400, 0)
    );
    assert_eq!(
        (entry.content.as_str(), entry.tags[0].as_str()),
        ("preserve good bytes", "storage")
    );
    assert!(!entry.auto_sourced);
}

#[tokio::test]
async fn writes_and_observe_share_effect_policy() {
    for preference in [Preference::Ask, Preference::Deny] {
        let fixture = Fixture::new();
        fixture.auto_entry();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let sink = observed.clone();
        let registry = fixture.registry(
            true,
            Some(Arc::new(move |_, entry| sink.lock().unwrap().push(entry))),
        );
        let ctx = fixture.context(preference);
        if preference == Preference::Deny {
            ctx.policy().set_workflow(Workflow::PlanExecute);
        }
        let approved = Approval::install(&ctx, ApprovalDecision::AllowOnce);
        assert_eq!(
            registry
                .dispatch(&ctx, "memory_observe", CANDIDATE)
                .await
                .unwrap(),
            ""
        );
        registry
            .dispatch(&ctx, "memory_recall", RECALL)
            .await
            .unwrap();
        assert_eq!(fixture.reload().get("lesson").unwrap().recall_count, 1);
        assert!(approved.requests.lock().unwrap().is_empty());
        assert_eq!(observed.lock().unwrap()[0].name, "lesson");
        assert!(fixture.reload().get("lesson").unwrap().auto_sourced);
        if preference == Preference::Ask {
            let amend = r#"{"name":"lesson","append_content":"  a detail "}"#;
            registry
                .dispatch(&ctx, "memory_amend", amend)
                .await
                .unwrap();
            assert_eq!(
                fixture.reload().get("lesson").unwrap().content,
                "the original rationale\n\n---\n1970-01-02T00:00:00Z\n\na detail"
            );
            let archive = r#"{"name":"lesson","reason":"  superseded "}"#;
            registry
                .dispatch(&ctx, "memory_archive", archive)
                .await
                .unwrap();
            assert!(fixture.reload().get("lesson").is_none());
            assert_eq!(
                fixture.reload().load_archived().unwrap()[0]
                    .archive_reason
                    .as_deref(),
                Some("superseded")
            );
            assert_eq!(approved.requests.lock().unwrap().len(), 2);
        }
    }
}

fn snapshot(dir: &std::path::Path) -> Vec<(PathBuf, Option<Vec<u8>>)> {
    let mut list = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            list.extend(snapshot(&path));
            list.push((path, None));
        } else {
            list.push((path.clone(), Some(fs::read(path).unwrap())));
        }
    }
    list.sort_unstable();
    list
}

#[tokio::test]
async fn analyze_allows_recall_with_zero_metadata_change() {
    let fixture = Fixture::new();
    fixture.auto_entry();
    let ctx = fixture.context(Preference::Ask);
    ctx.policy().set_workflow(Workflow::PlanAnalyze);
    let approval = Approval::install(&ctx, ApprovalDecision::AllowOnce);
    let enqueue: EnqueueFn = Arc::new(|_, _| panic!("unexpected enqueue"));
    let registry = fixture.registry(true, Some(enqueue.clone()));
    let before = snapshot(&fixture.dir);
    for recall in [RECALL, r#"{"query":"Storage"}"#] {
        assert!(
            registry
                .dispatch(&ctx, "memory_recall", recall)
                .await
                .unwrap()
                .contains("lesson")
        );
    }
    for (tool, args) in [
        ("memory_remember", CANDIDATE),
        ("memory_observe", CANDIDATE),
        (
            "memory_amend",
            r#"{"name":"lesson","append_content":"extra"}"#,
        ),
        ("memory_archive", r#"{"name":"lesson","reason":"outdated"}"#),
    ] {
        assert!(
            registry
                .dispatch(&ctx, tool, args)
                .await
                .unwrap_err()
                .is_denied()
        );
    }
    let no_save = fixture.registry(false, Some(enqueue));
    assert!(no_save.names().is_empty());
    assert!(approval.requests.lock().unwrap().is_empty());
    assert_eq!(before, snapshot(&fixture.dir));
}

#[tokio::test]
async fn unavailable_memory_keeps_explicit_tools_without_approval() {
    let fixture = Fixture::new();
    let ctx = fixture.context(Preference::Ask);
    let approval = Approval::install(&ctx, ApprovalDecision::AllowOnce);
    let registry = registry(
        None,
        true,
        Some(Arc::new(|_, _| panic!("unexpected enqueue"))),
    );
    assert_eq!(registry.names().len(), 4);
    assert!(
        registry
            .dispatch(&ctx, "memory_recall", RECALL)
            .await
            .unwrap()
            .contains("memory is not available")
    );
    assert!(
        registry
            .dispatch(&ctx, "memory_remember", CANDIDATE)
            .await
            .unwrap_err()
            .to_string()
            .contains("memory is not available")
    );
    assert!(approval.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn workflow_change_before_explicit_memory_write_preserves_disk_bytes() {
    let fixture = Fixture::new();
    fixture.auto_entry();
    let ctx = fixture.context(Preference::Yolo);
    let policy = ctx.policy().clone();
    let mut registry = Registry::new();
    let clock = Arc::new(move || {
        policy.set_workflow(Workflow::PlanAnalyze);
        86_400
    });
    for tool in MemoryTools::new(Some(fixture.memory.clone()), clock, true, None).into_tools() {
        registry.register(tool).unwrap();
    }
    let before = snapshot(&fixture.dir);
    for (tool, payload) in [
        ("memory_remember", CANDIDATE),
        (
            "memory_amend",
            r#"{"name":"lesson","append_content":"extra"}"#,
        ),
        ("memory_archive", r#"{"name":"lesson","reason":"obsolete"}"#),
    ] {
        ctx.policy().set_workflow(Workflow::None);
        assert!(
            registry
                .dispatch(&ctx, tool, payload)
                .await
                .unwrap_err()
                .is_denied()
        );
        assert_eq!(snapshot(&fixture.dir), before);
    }
}
