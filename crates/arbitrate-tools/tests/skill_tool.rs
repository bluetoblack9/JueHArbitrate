use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arbitrate_state::skill::{SkillSet, parse};
use arbitrate_state::skillstats::{StatsWriter, read_stats};
use arbitrate_tools::cancel::ExecContext;
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::{Registry, ToolError};
use arbitrate_tools::tools::skill::{Env, Skill};

struct Fixture(PathBuf);

impl Fixture {
    fn new(suffix: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "arbitrate-skill-tool-{}-{suffix}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn registry(path: Option<&Path>, body: &str) -> Registry {
    let mut set = SkillSet::new();
    let source = format!("---\nname: fixture\ndescription: fixture\n---\n{body}");
    set.add(parse(source.as_bytes(), "fixture:origin").unwrap());
    let set = Arc::new(set);
    let tool = match path {
        Some(path) => Skill::with_stats(
            set,
            Arc::new(StatsWriter::new(path.to_owned())),
            Arc::new(|| Env {
                ts: 42,
                session_id: "session".into(),
                project_id: "project".into(),
                model: "model".into(),
                provider: "provider".into(),
            }),
        ),
        None => Skill::new(set),
    };
    let mut registry = Registry::new();
    registry.register(Arc::new(tool)).unwrap();
    registry
}

#[tokio::test]
async fn returns_frozen_skill_and_records_only_when_enabled() {
    let fixture = Fixture::new("records");
    let stats = fixture.0.join("stats.jsonl");
    let body = "一".repeat(10000);
    let registry = registry(Some(&stats), &body);
    let policy = Arc::new(Policy::new(".", Preference::Deny).unwrap());
    let ctx = ExecContext::new(policy);
    let args = r#"{"name":"fixture"}"#;
    assert!(!registry.meta("Skill").unwrap().is_read_only);
    let result = registry.dispatch(&ctx, "Skill", args).await.unwrap();
    assert_eq!(
        result,
        format!("# Skill: fixture\n_Source: fixture:origin_\n\n{body}")
    );
    let unknown = registry
        .dispatch(&ctx, "Skill", r#"{"name":"Fixture"}"#)
        .await
        .unwrap_err();
    assert!(unknown.to_string().contains("Available: fixture"));
    assert!(matches!(
        registry
            .dispatch(&ctx, "Skill", r#"{"name":"fixture","args":{}}"#)
            .await,
        Err(ToolError::InvalidArgs(_))
    ));
    let records = read_stats(&stats).unwrap().entries;
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.ts, 42);
    assert_eq!(
        (
            &*record.skill,
            &*record.session_id,
            &*record.project_id,
            &*record.model,
            &*record.provider
        ),
        ("fixture", "session", "project", "model", "provider")
    );
}

#[tokio::test]
async fn analyze_reads_without_stats_write() {
    let fixture = Fixture::new("analyze");
    let registry = registry(Some(&fixture.0.join("stats.jsonl")), "instructions");
    let policy = Arc::new(Policy::new(".", Preference::Ask).unwrap());
    policy.set_workflow(Workflow::PlanAnalyze);
    let ctx = ExecContext::new(policy);
    assert!(
        registry
            .dispatch(&ctx, "Skill", r#"{"name":"fixture"}"#)
            .await
            .unwrap()
            .ends_with("instructions")
    );
    assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 0);
}

#[tokio::test]
async fn a_failed_stats_append_still_delivers_the_skill() {
    let fixture = Fixture::new("failed-append");
    let occupied = fixture.0.join("occupied");
    fs::write(&occupied, b"fixture").unwrap();
    let policy = Arc::new(Policy::new(".", Preference::Ask).unwrap());
    let ctx = ExecContext::new(policy);
    for path in [None, Some(occupied.join("stats.jsonl"))] {
        assert!(
            registry(path.as_deref(), "instructions")
                .dispatch(&ctx, "Skill", r#"{"name":"fixture"}"#)
                .await
                .unwrap()
                .ends_with("instructions")
        );
    }
    assert_eq!(fs::read(&occupied).unwrap(), b"fixture");
}
