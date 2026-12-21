//! Detached manual distillation jobs for the interactive host.
use std::{path::PathBuf, sync::Arc, time::Duration};

use arbitrate_agent::{
    distill::{self, Distiller},
    session::{ManualDistill, ManualSkillDistill, SessionRuntime},
    skilldistill::{PROMPT_REV, SkillCandidate, mechanical_gate, render_skill_md},
};
use arbitrate_core::types::Message;
use arbitrate_state::{
    memory::ProjectMemory,
    skill::SkillSet,
    skillmgr::{
        DRAFT_STATUS_REVIEWABLE, DraftGenerator, DraftSidecar, DraftSource, DraftStore,
        FilterTraceEntry,
    },
};
use arbitrate_tools::cancel::CancelSignal;
use arbitrate_tui::{
    distill_modal::{DistillSave, dry_run_report},
    ports::{CommandRequest, CommandResult},
    render::Block,
};
use tokio::{task::spawn_blocking, time::timeout};

const DISTILL_TIMEOUT: Duration = Duration::from_secs(90);

pub(super) enum DistillCommand {
    Memory {
        distiller: Arc<Distiller>,
        history: Vec<Message>,
    },
    Skills {
        resources: ManualSkillDistill,
        history: Vec<Message>,
        skills: Arc<SkillSet>,
        project: Arc<ProjectMemory>,
        preview: bool,
    },
    Save {
        resources: ManualDistill,
        session_id: String,
        save: Box<DistillSave>,
    },
    Notice(Option<String>),
}

impl DistillCommand {
    /// Captures owned handles and history before releasing the host's session slot.
    pub(super) fn capture(
        runtime: &SessionRuntime,
        request: CommandRequest,
    ) -> Result<Self, String> {
        let secondary = matches!(request, CommandRequest::DistillSkills { preview: false });
        let resources = match runtime.manual_distill() {
            Ok(resources) => resources,
            // The memory result reports the shared gate on a paired invocation.
            Err(_) if secondary => return Ok(Self::Notice(None)),
            Err(error) => return Err(error),
        };
        if let CommandRequest::Save(save) = request {
            return Ok(Self::Save {
                resources,
                session_id: runtime.id.clone(),
                save,
            });
        }
        let history = runtime.agent.messages();
        if history.len() <= 2 {
            return if secondary {
                Ok(Self::Notice(None))
            } else {
                Err("the session is too short to distill; keep going and try again".into())
            };
        }
        match request {
            CommandRequest::DistillMemory => Ok(Self::Memory {
                distiller: resources.memory_distiller,
                history,
            }),
            CommandRequest::DistillSkills { preview } => {
                let Some(skill) = resources.skill else {
                    return Ok(Self::Notice(Some(
                        "  · skill distillation is unavailable in this session".into(),
                    )));
                };
                Ok(Self::Skills {
                    resources: skill,
                    history,
                    skills: runtime.skills(),
                    project: resources.memory,
                    preview,
                })
            }
            _ => Err("expected a distillation request".into()),
        }
    }

    pub(super) async fn run(self, cancel: CancelSignal) -> Result<CommandResult, String> {
        match self {
            Self::Memory { distiller, history } => {
                timeout(DISTILL_TIMEOUT, distiller.distill(&history, &cancel))
                    .await
                    .map_err(|_| "timed out after 90 seconds".to_owned())?
                    .map(CommandResult::Memory)
                    .map_err(|error| error.to_string())
            }
            Self::Skills {
                resources,
                history,
                skills,
                project,
                preview,
            } => {
                let gate = mechanical_gate(&history);
                if !gate.pass {
                    if preview {
                        return Ok(CommandResult::Blocks(dry_run_report(&gate, &[], &[])));
                    }
                    return Ok(CommandResult::Blocks(vec![Block::Notice(format!(
                        "  · skill drafts skipped — session has {}",
                        gate.detail,
                    ))]));
                }
                let (candidates, rejections) = timeout(DISTILL_TIMEOUT, async move {
                    // The memory index can briefly wait for an observation to finish writing.
                    let index = spawn_blocking(move || project.index())
                        .await
                        .map_err(|error| error.to_string())?;
                    resources
                        .distiller
                        .extract(&history, &skills, &index, &cancel)
                        .await
                        .map_err(|error| error.to_string())
                })
                .await
                .map_err(|_| "skill distillation timed out after 90 seconds".to_owned())??;
                if preview {
                    Ok(CommandResult::Blocks(dry_run_report(
                        &gate,
                        &candidates,
                        &rejections,
                    )))
                } else {
                    Ok(CommandResult::Skills(candidates, rejections))
                }
            }
            Self::Save {
                resources,
                session_id,
                save,
            } => spawn_blocking(move || {
                let now = (resources.clock)();
                match *save {
                    DistillSave::Memory(candidate) => {
                        distill::save_candidate(
                            Some(&resources.memory),
                            true,
                            candidate,
                            now,
                            &cancel,
                        )
                        .map_err(|error| error.to_string())?;
                        Ok(CommandResult::Saved(None))
                    }
                    DistillSave::Skill(candidate) => {
                        let skill = resources.skill.ok_or("skill draft store unavailable")?;
                        let source = DraftSource {
                            session_id,
                            project_id: resources.memory.id().into(),
                            at: now,
                        };
                        let dir = save_skill_draft(
                            &skill.drafts,
                            source,
                            skill.distiller.model(),
                            candidate,
                            &cancel,
                        )?;
                        Ok(CommandResult::Saved(Some(dir)))
                    }
                }
            })
            .await
            .map_err(|error| error.to_string())?,
            Self::Notice(text) => Ok(CommandResult::Blocks(
                text.into_iter().map(Block::Notice).collect(),
            )),
        }
    }
}

fn save_skill_draft(
    store: &DraftStore,
    source: DraftSource,
    model: &str,
    candidate: SkillCandidate,
    cancel: &CancelSignal,
) -> Result<PathBuf, String> {
    let markdown = render_skill_md(&candidate).map_err(|error| error.to_string())?;
    let verdict = if candidate.l2_note.is_empty() {
        "PASS"
    } else {
        "GREY"
    };
    let sidecar = DraftSidecar {
        schema_version: 1,
        created_at: source.at,
        updated_at: source.at,
        status: DRAFT_STATUS_REVIEWABLE.into(),
        recurrence: 1,
        suggested_scope: "project".into(),
        sources: vec![source],
        evidence: candidate.evidence,
        filter_trace: vec![FilterTraceEntry {
            stage: "L2".into(),
            verdict: verdict.into(),
            reason: candidate.l2_note,
        }],
        generator: Some(DraftGenerator {
            model: model.into(),
            prompt_rev: PROMPT_REV.into(),
        }),
    };
    if cancel.is_cancelled() {
        return Err("skill draft save cancelled".into());
    }
    store
        .write_draft(&markdown, sidecar)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arbitrate_agent::skilldistill::PROMPT_REV;
    use arbitrate_state::{skill, skillmgr::DRAFT_STATUS_REVIEWABLE};
    use arbitrate_tools::cancel::CancelSource;
    use std::sync::Arc;

    fn candidate() -> SkillCandidate {
        SkillCandidate {
            name: "replay-journal".into(),
            description: "Recover a partial journal".into(),
            body: "Replay the previous record.".into(),
            evidence: vec!["Journal stopped after the third record".into()],
            l2_note: "borderline overlap with restore (similarity 0.41)".into(),
            ..Default::default()
        }
    }

    fn source() -> DraftSource {
        DraftSource {
            session_id: "session-a".into(),
            project_id: "project-b".into(),
            at: 1_700_000_014,
        }
    }

    #[test]
    fn manual_skill_save_publishes_a_reviewable_draft_with_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().to_owned(), Some(Arc::new(|| 1_700_000_014)));
        let (_, signal) = CancelSource::new();
        let path =
            save_skill_draft(&store, source(), "reasoner-in-test", candidate(), &signal).unwrap();

        assert_eq!(path, store.drafts_dir().join("replay-journal"));
        let read = store.read_draft("replay-journal").unwrap();
        let side = read.side.unwrap();
        assert_eq!(side.status, DRAFT_STATUS_REVIEWABLE);
        assert_eq!(side.recurrence, 1);
        assert_eq!(side.suggested_scope, "project");
        assert_eq!(side.sources, [source()]);
        assert_eq!(side.updated_at, 1_700_000_014);
        assert_eq!(side.evidence, ["Journal stopped after the third record"]);
        assert_eq!(side.filter_trace.len(), 1);
        assert_eq!(side.filter_trace[0].stage, "L2");
        assert_eq!(side.filter_trace[0].verdict, "GREY");
        assert!(side.filter_trace[0].reason.contains("similarity 0.41"));
        let generator = side.generator.unwrap();
        assert_eq!(generator.model, "reasoner-in-test");
        assert_eq!(generator.prompt_rev, PROMPT_REV);
        let markdown = skill::parse(&read.md, "draft").unwrap();
        assert_eq!(markdown.body.trim(), "Replay the previous record.");
        assert!(!dir.path().join("replay-journal").exists());
    }

    #[test]
    fn malformed_or_cancelled_drafts_leave_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = DraftStore::new(dir.path().to_owned(), None);
        let (cancel, signal) = CancelSource::new();
        let invalid = SkillCandidate {
            name: "BAD_NAME".into(),
            ..candidate()
        };
        let result = save_skill_draft(&store, source(), "test", invalid, &signal);
        assert!(matches!(result, Err(error) if error.contains("kebab-case")));

        cancel.cancel();
        let result = save_skill_draft(&store, source(), "test", candidate(), &signal);
        assert!(matches!(result, Err(error) if error.contains("cancelled")));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
