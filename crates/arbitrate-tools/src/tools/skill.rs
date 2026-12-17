//! On-demand delivery of a session's loaded skills.

use std::sync::{Arc, RwLock};

use arbitrate_state::skill::SkillSet;
use arbitrate_state::skillstats::{SCHEMA_VERSION, StatsEntry, StatsWriter};
use serde::Deserialize;

use crate::cancel::ExecContext;
use crate::permission::Workflow;
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, missing_field, truncate_args,
    unmarshal_strict,
};

const SCHEMA: &str = r#"{"type":"object","properties":{"name":{"type":"string","description":"The skill's name as listed under Available skills."}},"required":["name"],"additionalProperties":false}"#;

#[derive(Default)]
pub struct Env {
    pub ts: i64,
    pub session_id: String,
    pub project_id: String,
    pub model: String,
    pub provider: String,
}

/// Reads telemetry metadata at call time, including the current session and clock.
pub type EnvFn = Arc<dyn Fn() -> Env + Send + Sync>;

/// Dynamically replaceable handle to the active skill set.
pub type SkillSetSlot = Arc<RwLock<Arc<SkillSet>>>;

enum SkillSource {
    Static(Arc<SkillSet>),
    Dynamic(SkillSetSlot),
}

impl SkillSource {
    fn current(&self) -> Arc<SkillSet> {
        match self {
            Self::Static(skills) => Arc::clone(skills),
            Self::Dynamic(slot) => slot.read().unwrap_or_else(|e| e.into_inner()).clone(),
        }
    }
}

pub struct Skill {
    skills: SkillSource,
    stats: Option<(Arc<StatsWriter>, EnvFn)>,
}

impl Skill {
    pub fn new(skills: Arc<SkillSet>) -> Self {
        Self {
            skills: SkillSource::Static(skills),
            stats: None,
        }
    }

    pub fn with_stats(skills: Arc<SkillSet>, writer: Arc<StatsWriter>, env: EnvFn) -> Self {
        Self {
            skills: SkillSource::Static(skills),
            stats: Some((writer, env)),
        }
    }

    pub fn new_dynamic(skills: SkillSetSlot) -> Self {
        Self {
            skills: SkillSource::Dynamic(skills),
            stats: None,
        }
    }

    pub fn with_stats_dynamic(skills: SkillSetSlot, writer: Arc<StatsWriter>, env: EnvFn) -> Self {
        Self {
            skills: SkillSource::Dynamic(skills),
            stats: Some((writer, env)),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    name: String,
}

impl Tool for Skill {
    fn name(&self) -> &str {
        "Skill"
    }

    fn description(&self) -> &str {
        "Fetch the full Markdown instructions for a skill listed under Available skills. Call when the user's request matches the skill's description."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Allow
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            const FIELDS: &[&str] = &["name"];
            let args: Args = unmarshal_strict(self.name(), raw, FIELDS)?;
            if args.name.trim().is_empty() {
                return Err(missing_field(self.name(), "name", raw, FIELDS));
            }
            let skills = self.skills.current();
            let skill = skills.get(&args.name).ok_or_else(|| {
                let names = skills
                    .list()
                    .into_iter()
                    .map(|skill| skill.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                ToolError::Execution(format!(
                    "Skill: {:?} not found. Available: {}",
                    truncate_args(&args.name, 200),
                    truncate_args(&names, 4096)
                ))
            })?;
            if let Some((writer, env)) = &self.stats
                && ctx.workflow() != Workflow::PlanAnalyze
                && !ctx.is_cancelled()
            {
                let env = env();
                let _ = ctx.policy().allow_automatic_effect(|| {
                    if !ctx.is_cancelled() {
                        let _ = writer.append(StatsEntry {
                            schema_version: SCHEMA_VERSION,
                            ts: env.ts,
                            skill: skill.name.clone(),
                            session_id: env.session_id,
                            project_id: env.project_id,
                            model: env.model,
                            provider: env.provider,
                            stage: String::new(),
                            verdict: String::new(),
                        });
                    }
                });
            }
            Ok(format!(
                "# Skill: {}\n_Source: {}_\n\n{}",
                skill.name, skill.source, skill.body
            ))
        })
    }
}
