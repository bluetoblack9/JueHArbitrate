//! One bounded pass over committed root sessions. Only the draft store can
//! publish a candidate; this path has no installation capability.
use std::{path::Path, sync::Arc, time::Duration};

use arbitrate_core::paths::project_id;
use arbitrate_state::{
    memory::IndexEntry,
    session::Session,
    skill::SkillSet,
    skillmgr::{
        DRAFT_STATUS_WEAK, DraftGenerator, DraftSidecar, DraftSource, FilterTraceEntry,
        SkillMgrError,
    },
    skillstats::{PROVIDER_DISTILL_AUTO, SCHEMA_VERSION, StatsEntry},
};
use arbitrate_tools::cancel::CancelSignal;
use tokio::{
    task::spawn_blocking,
    time::{Instant, timeout_at},
};

use super::{
    AutoOptions, FilterDecision, PROMPT_REV, REJECT_THRESHOLD, SkillCandidate, mechanical_gate,
    render_skill_md, trigram_jaccard,
};

const BATCH_LIMIT: Duration = Duration::from_secs(600);
const EXTRACT_LIMIT: Duration = Duration::from_secs(90);
const FILTER_LIMIT: Duration = Duration::from_secs(60);
const MAX_SESSIONS: usize = 50;
// v1 rejects empty skill keys. This value is outside the skill-name grammar.
const SESSION_KEY: &str = "(session)";

pub(super) struct Batch {
    options: Arc<AutoOptions>,
    prev: i64,
    now: i64,
    cancel: CancelSignal,
    deadline: Instant,
    skills: Arc<SkillSet>,
    memory: Vec<IndexEntry>,
}

impl Batch {
    pub(super) fn new(
        options: Arc<AutoOptions>,
        prev: i64,
        now: i64,
        cancel: CancelSignal,
    ) -> Self {
        let skills = options.skills.read().unwrap().clone();
        let memory = options
            .memory
            .as_ref()
            .map(|m| m.index())
            .unwrap_or_default();
        Self {
            options,
            prev,
            now,
            cancel,
            deadline: Instant::now() + BATCH_LIMIT,
            skills,
            memory,
        }
    }

    pub(super) async fn run(self) {
        self.process().await;
        // GC rides on every batch, including empty windows and early exits.
        let options = self.options;
        let _ = spawn_blocking(move || options.drafts.gc_drafts((options.clock)(), 0, 0)).await;
    }

    fn stopped(&self) -> bool {
        self.cancel.is_cancelled() || Instant::now() >= self.deadline
    }

    fn contains(&self, updated: i64) -> bool {
        // Session timestamps have second precision. The trigger second may
        // still receive commits after this scan and belongs to the next pass.
        (self.prev == 0 || updated >= self.prev) && updated < self.now
    }

    async fn process(&self) {
        if self.stopped() {
            return;
        }
        let options = self.options.clone();
        let Ok(Ok(infos)) =
            spawn_blocking(move || options.sessions.list_project(&options.project_id)).await
        else {
            return;
        };
        let mut queue = Vec::new();
        for info in infos
            .into_iter()
            .rev()
            .filter(|i| self.contains(i.updated_at))
            .take(MAX_SESSIONS)
        {
            if self.stopped() {
                return;
            }
            let reader = self.options.sessions.clone();
            let Ok(Ok(session)) = spawn_blocking(move || reader.load(&info.id)).await else {
                continue;
            };
            if self.stopped() {
                return;
            }
            // Recheck the loaded header in case it changed after list_project.
            if !self.contains(session.updated_at)
                || !session.parent_id.is_empty()
                || session.cwd.is_empty()
                || project_id(Path::new(&session.cwd)) != self.options.project_id
            {
                continue;
            }
            let gate = mechanical_gate(&session.messages);
            self.record(
                &session.id,
                SESSION_KEY,
                "L0",
                if gate.pass { "PASS" } else { "DROP" },
            )
            .await;
            if gate.pass {
                queue.push((gate.boost, session));
            }
        }
        queue.sort_by_key(|(boost, _)| !boost);
        for (_, session) in queue {
            if self.stopped() {
                break;
            }
            self.extract(&session).await;
        }
    }

    async fn extract(&self, session: &Session) {
        let id = &session.id;
        let deadline = self.deadline.min(Instant::now() + EXTRACT_LIMIT);
        let mut request = self.options.distiller.request(&self.cancel, Some(deadline));
        let extract = request.extract(&session.messages, &self.skills, &self.memory);
        let Ok(Ok((kept, rejected))) = timeout_at(deadline, extract).await else {
            if request.started() {
                self.record(id, SESSION_KEY, "L1", "ERROR").await;
            }
            return;
        };
        for rejected in rejected {
            if self.stopped() {
                return;
            }
            self.record(id, &rejected.name, rejected.stage, "REJECT")
                .await;
        }
        for candidate in kept {
            if self.stopped() {
                break;
            }
            self.filter_and_merge(id, candidate).await;
        }
    }

    async fn filter_and_merge(&self, id: &str, candidate: SkillCandidate) {
        let deadline = self.deadline.min(Instant::now() + FILTER_LIMIT);
        let mut request = self.options.distiller.request(&self.cancel, Some(deadline));
        let filter = request.filter(&candidate, &self.skills, &self.memory);
        let verdict = match timeout_at(deadline, filter).await {
            Ok(Ok((FilterDecision::Accept, _))) => "ACCEPT",
            Ok(Ok((FilterDecision::Reject, _))) => "REJECT",
            _ if request.started() => "ERROR",
            _ => return,
        };
        self.record(id, &candidate.name, "L3", verdict).await;
        if verdict != "ACCEPT" || self.stopped() {
            return;
        }
        let options = self.options.clone();
        let source = DraftSource {
            session_id: id.into(),
            project_id: options.project_id.clone(),
            at: (options.clock)(),
        };
        let name = candidate.name.clone();
        let signal = self.cancel.clone();
        let end = self.deadline;
        let merged = spawn_blocking(move || {
            if signal.is_cancelled() || Instant::now() >= end {
                return None;
            }
            merge(&options, candidate, source).ok()
        })
        .await;
        if let Ok(Some(action)) = merged {
            self.record(id, &name, "L4", action).await;
        }
    }

    async fn record(&self, id: &str, name: &str, stage: &str, verdict: &str) {
        let Some(writer) = self.options.stats.clone() else {
            return;
        };
        let entry = StatsEntry {
            schema_version: SCHEMA_VERSION,
            ts: (self.options.clock)(),
            skill: name.into(),
            session_id: id.into(),
            project_id: self.options.project_id.clone(),
            model: self.options.distiller.model().into(),
            provider: PROVIDER_DISTILL_AUTO.into(),
            stage: stage.into(),
            verdict: verdict.into(),
        };
        let _ = spawn_blocking(move || writer.append(entry)).await;
    }
}

// DraftStore lists in creation order. A similar earlier draft wins even
// when a later draft matches by name.
fn merge(
    options: &AutoOptions,
    candidate: SkillCandidate,
    source: DraftSource,
) -> Result<&'static str, SkillMgrError> {
    let drafts = &options.drafts;
    let mut trace = vec![FilterTraceEntry {
        stage: "L3".into(),
        verdict: "ACCEPT".into(),
        reason: String::new(),
    }];
    if !candidate.l2_note.is_empty() {
        trace.push(FilterTraceEntry {
            stage: "L2".into(),
            verdict: "GREY".into(),
            reason: candidate.l2_note.clone(),
        });
    }
    let strengthen = |name: &str| {
        drafts.strengthen_draft(name, source.clone(), &candidate.evidence, &trace)?;
        Ok("STRENGTHEN")
    };
    for draft in drafts.list_all_drafts()? {
        if draft.name == candidate.name
            || trigram_jaccard(&candidate.description, &draft.description) >= REJECT_THRESHOLD
        {
            return strengthen(&draft.name);
        }
    }
    let md = render_skill_md(&candidate).map_err(|e| SkillMgrError::InvalidSkill(e.to_string()))?;
    let side = DraftSidecar {
        schema_version: 1,
        created_at: source.at,
        updated_at: source.at,
        status: DRAFT_STATUS_WEAK.into(),
        recurrence: 1,
        suggested_scope: "project".into(),
        sources: vec![source.clone()],
        evidence: candidate.evidence.clone(),
        filter_trace: trace.clone(),
        generator: Some(DraftGenerator {
            model: options.distiller.model().into(),
            prompt_rev: PROMPT_REV.into(),
        }),
    };
    match drafts.write_draft(&md, side) {
        Ok(_) => Ok("DRAFT"),
        Err(SkillMgrError::AlreadyExists(_)) => strengthen(&candidate.name),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        distill::{ChatClient, ChatFuture},
        skilldistill::Distiller,
    };
    use arbitrate_deepseek::wire::ChatRequest;
    use arbitrate_state::{
        session::{Store, generate_id},
        skillmgr::DraftStore,
        skillstats::StatsWriter,
    };
    use arbitrate_tools::cancel::CancelSource;

    struct NeverCalled;

    impl ChatClient for NeverCalled {
        fn chat<'a>(&'a self, _: &'a ChatRequest) -> ChatFuture<'a> {
            panic!("request issued after the batch stopped")
        }
    }

    #[tokio::test]
    async fn stopped_before_dispatch_skips_request_and_telemetry() {
        let dir = std::env::temp_dir().join(generate_id().unwrap());
        std::fs::create_dir(&dir).unwrap();
        let stats = dir.join("stats.jsonl");
        let options = Arc::new(AutoOptions {
            project_id: project_id(&dir),
            project_dir: dir.clone(),
            distiller: Arc::new(Distiller::new(Arc::new(NeverCalled))),
            sessions: Arc::new(Store::at(dir.join("sessions")).unwrap()),
            drafts: Arc::new(DraftStore::new(dir.join("skills"), None)),
            stats: Some(Arc::new(StatsWriter::new(stats.clone()))),
            skills: Arc::default(),
            memory: None,
            clock: Arc::new(|| 100),
            enabled: Arc::new(|| true),
            warnings: Arc::default(),
        });
        let session =
            Session::new_at("model", dir.to_str().unwrap(), "", false, false, 50).unwrap();
        for cancelled in [true, false] {
            let (source, signal) = CancelSource::new();
            let mut batch = Batch::new(options.clone(), 0, 100, signal);
            if cancelled {
                source.cancel();
            } else {
                batch.deadline = Instant::now();
            }
            batch.extract(&session).await;
            batch
                .filter_and_merge(
                    &session.id,
                    SkillCandidate {
                        name: "valid-name".into(),
                        ..Default::default()
                    },
                )
                .await;
            assert!(!stats.exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
