//! Interactive user question policy (`Mode::Ask` / `Mode::Disabled`) and
//! structural validation for single questions, batches, and answers.

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

pub use crate::callbacks::{AskAnswer, AskQuestion, AskUserCallback, QuestionOption};

/// Controls whether [`Policy`] consults callbacks or rejects interactively.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    Ask,
    Disabled,
}

/// Multi-question batch (1..=4 questions) dispatched in a single user turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Batch {
    pub questions: Vec<AskQuestion>,
}

/// Errors produced by [`Policy`] and validation helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskUserError {
    Disabled,
    NoCallback,
    InvalidBatch(String),
    InvalidQuestion(String),
    InvalidAnswer(String),
    CallbackFailed(String),
}

impl fmt::Display for AskUserError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str(
                "askuser: interactive question not available in this mode — rephrase as a plain-text question in your reply",
            ),
            Self::NoCallback => {
                f.write_str("askuser: no callback registered (programming error)")
            }
            Self::InvalidBatch(msg) => write!(f, "invalid batch: {msg}"),
            Self::InvalidQuestion(msg) => write!(f, "invalid question: {msg}"),
            Self::InvalidAnswer(msg) => write!(f, "invalid answer: {msg}"),
            Self::CallbackFailed(msg) => write!(f, "askuser callback failed: {msg}"),
        }
    }
}

impl std::error::Error for AskUserError {}

pub type SingleAskFuture<'a> = Pin<Box<dyn Future<Output = Result<AskAnswer, String>> + Send + 'a>>;

/// Single-question interactive callback (v1 compatibility slot).
pub trait SingleAskCallback: Send + Sync {
    fn ask_one<'a>(&'a self, question: &'a AskQuestion) -> SingleAskFuture<'a>;
}

struct PolicyState {
    mode: Mode,
    batch_cb: Option<Arc<dyn AskUserCallback>>,
    single_cb: Option<Arc<dyn SingleAskCallback>>,
}

/// Concurrency-safe ask-user policy holding mode and dual single/batch callbacks.
pub struct Policy {
    state: RwLock<PolicyState>,
}

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        f.debug_struct("Policy")
            .field("mode", &guard.mode)
            .field("has_batch_cb", &guard.batch_cb.is_some())
            .field("has_single_cb", &guard.single_cb.is_some())
            .finish()
    }
}

fn cancelled_answer() -> AskAnswer {
    AskAnswer {
        chosen_ids: Vec::new(),
        free_text: String::new(),
        cancelled: true,
    }
}

impl Policy {
    /// Creates a new ask-user policy starting in `mode`.
    pub fn new(mode: Mode) -> Self {
        Self {
            state: RwLock::new(PolicyState {
                mode,
                batch_cb: None,
                single_cb: None,
            }),
        }
    }

    pub fn mode(&self) -> Mode {
        self.state.read().unwrap_or_else(|e| e.into_inner()).mode
    }

    pub fn set_mode(&self, mode: Mode) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.mode = mode;
    }

    pub fn set_batch_callback(&self, cb: Option<Arc<dyn AskUserCallback>>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.batch_cb = cb;
    }

    pub fn set_single_callback(&self, cb: Option<Arc<dyn SingleAskCallback>>) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        guard.single_cb = cb;
    }

    /// Asks a single question using `single_cb`, falling back to `batch_cb` when unset.
    pub async fn ask(&self, question: &AskQuestion) -> Result<AskAnswer, AskUserError> {
        let (mode, single_cb, batch_cb) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            (guard.mode, guard.single_cb.clone(), guard.batch_cb.clone())
        };

        if mode == Mode::Disabled {
            return Err(AskUserError::Disabled);
        }

        if let Some(cb) = single_cb {
            return cb
                .ask_one(question)
                .await
                .map_err(AskUserError::CallbackFailed);
        }

        if let Some(cb) = batch_cb {
            let questions = std::slice::from_ref(question);
            let mut answers = cb
                .ask(questions)
                .await
                .map_err(AskUserError::CallbackFailed)?;
            return Ok(answers.drain(..).next().unwrap_or_else(cancelled_answer));
        }

        Err(AskUserError::NoCallback)
    }

    /// Asks a batch of questions using `batch_cb`, falling back to looping `single_cb`.
    pub async fn ask_batch(&self, batch: &Batch) -> Result<Vec<AskAnswer>, AskUserError> {
        let mut answers = self.ask_batch_unaligned(batch).await?;
        answers.resize_with(batch.questions.len(), cancelled_answer);
        Ok(answers)
    }

    /// Asks for an explicit decision, retaining the distinction between an
    /// empty callback result and a real picker cancellation.
    pub async fn ask_decision(&self, question: &AskQuestion) -> Result<AskAnswer, AskUserError> {
        let batch = Batch {
            questions: vec![question.clone()],
        };
        let mut answers = self.ask_batch_unaligned(&batch).await?;
        if answers.len() != 1 {
            return Err(AskUserError::InvalidAnswer(format!(
                "expected one explicit answer, got {}",
                answers.len()
            )));
        }
        Ok(answers.remove(0))
    }

    async fn ask_batch_unaligned(&self, batch: &Batch) -> Result<Vec<AskAnswer>, AskUserError> {
        if batch.questions.is_empty() {
            return Err(AskUserError::InvalidBatch(
                "ask_batch called with empty questions".into(),
            ));
        }

        let (mode, batch_cb, single_cb) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            (guard.mode, guard.batch_cb.clone(), guard.single_cb.clone())
        };

        if mode == Mode::Disabled {
            return Err(AskUserError::Disabled);
        }

        if let Some(cb) = batch_cb {
            return cb
                .ask(&batch.questions)
                .await
                .map_err(AskUserError::CallbackFailed);
        }

        if let Some(cb) = single_cb {
            let mut answers = Vec::with_capacity(batch.questions.len());
            for q in &batch.questions {
                let a = cb.ask_one(q).await.map_err(AskUserError::CallbackFailed)?;
                let cancelled = a.cancelled;
                answers.push(a);
                if cancelled {
                    break;
                }
            }
            return Ok(answers);
        }

        Err(AskUserError::NoCallback)
    }
}

/// Validates structural constraints for a single [`AskQuestion`].
///
/// `AskQuestion.id` is explicitly permitted to be empty for Plan 5 single-question
/// callers matching upstream behavior.
pub fn validate_question(q: &AskQuestion) -> Result<(), AskUserError> {
    if q.prompt.is_empty() {
        return Err(AskUserError::InvalidQuestion("question is required".into()));
    }
    let n = q.options.len();
    if !(2..=4).contains(&n) {
        return Err(AskUserError::InvalidQuestion(format!(
            "must have 2-4 options, got {n}"
        )));
    }
    let mut seen = HashSet::with_capacity(n);
    for (i, o) in q.options.iter().enumerate() {
        if o.id.is_empty() {
            return Err(AskUserError::InvalidQuestion(format!(
                "option {i}: id is required"
            )));
        }
        if o.label.is_empty() {
            return Err(AskUserError::InvalidQuestion(format!(
                "option {i} ({}): label is required",
                o.id
            )));
        }
        if !seen.insert(o.id.as_str()) {
            return Err(AskUserError::InvalidQuestion(format!(
                "option ids must be unique; {:?} appears twice",
                o.id
            )));
        }
        if o.id == "other" {
            return Err(AskUserError::InvalidQuestion(
                "option id \"other\" is reserved — the UI auto-appends an \"Other / type your own\" row; don't include it in options".into(),
            ));
        }
    }
    Ok(())
}

/// Validates structural constraints for a [`Batch`] (1..=4 valid questions).
pub fn validate_batch(b: &Batch) -> Result<(), AskUserError> {
    let n = b.questions.len();
    if !(1..=4).contains(&n) {
        return Err(AskUserError::InvalidBatch(format!(
            "batch must have 1-4 questions, got {n}"
        )));
    }
    for (i, q) in b.questions.iter().enumerate() {
        if let Err(err) = validate_question(q) {
            return Err(AskUserError::InvalidBatch(format!("question {i}: {err}")));
        }
    }
    Ok(())
}

/// Validates strict 3-way mutual exclusion on [`AskAnswer`]:
/// exactly one of `cancelled`, non-empty `chosen_ids`, or non-empty `free_text` must be set.
pub fn validate_answer(a: &AskAnswer) -> Result<(), AskUserError> {
    if a.chosen_ids.iter().any(String::is_empty) {
        return Err(AskUserError::InvalidAnswer(
            "chosen_ids must not contain empty option ids".into(),
        ));
    }
    let has_chosen = !a.chosen_ids.is_empty();
    let has_text = !a.free_text.is_empty();
    let active_modes = usize::from(a.cancelled) + usize::from(has_chosen) + usize::from(has_text);
    if active_modes == 0 {
        return Err(AskUserError::InvalidAnswer(
            "answer must set exactly one of chosen_ids, free_text, or cancelled".into(),
        ));
    }
    if active_modes > 1 {
        return Err(AskUserError::InvalidAnswer(
            "chosen_ids, free_text, and cancelled are mutually exclusive".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::callbacks::AskUserFuture;

    use super::*;

    fn opt(id: &str, label: &str) -> QuestionOption {
        QuestionOption {
            id: id.into(),
            label: label.into(),
            description: None,
            preview: None,
        }
    }

    fn q(prompt: &str, opts: Vec<QuestionOption>) -> AskQuestion {
        AskQuestion {
            id: String::new(),
            header: None,
            prompt: prompt.into(),
            multi_select: false,
            options: opts,
        }
    }

    fn valid_q(prompt: &str) -> AskQuestion {
        q(prompt, vec![opt("a", "Option A"), opt("b", "Option B")])
    }

    struct FnSingle<F>(F);
    impl<F> SingleAskCallback for FnSingle<F>
    where
        F: Fn(&AskQuestion) -> Result<AskAnswer, String> + Send + Sync,
    {
        fn ask_one<'a>(&'a self, question: &'a AskQuestion) -> SingleAskFuture<'a> {
            let res = (self.0)(question);
            Box::pin(async move { res })
        }
    }

    struct FnBatch<F>(F);
    impl<F> AskUserCallback for FnBatch<F>
    where
        F: Fn(&[AskQuestion]) -> Result<Vec<AskAnswer>, String> + Send + Sync,
    {
        fn ask<'a>(&'a self, questions: &'a [AskQuestion]) -> AskUserFuture<'a> {
            let res = (self.0)(questions);
            Box::pin(async move { res })
        }
    }

    fn single_cb(
        f: impl Fn(&AskQuestion) -> Result<AskAnswer, String> + Send + Sync + 'static,
    ) -> Arc<dyn SingleAskCallback> {
        Arc::new(FnSingle(f))
    }

    fn batch_cb(
        f: impl Fn(&[AskQuestion]) -> Result<Vec<AskAnswer>, String> + Send + Sync + 'static,
    ) -> Arc<dyn AskUserCallback> {
        Arc::new(FnBatch(f))
    }

    #[test]
    fn validate_question_rules() {
        // Accepts valid question including empty AskQuestion.id
        validate_question(&valid_q("Pick one")).unwrap();

        // Rejects empty prompt
        assert!(matches!(
            validate_question(&valid_q("")),
            Err(AskUserError::InvalidQuestion(_))
        ));

        // Rejects < 2 options and mentions 2-4
        let err = validate_question(&q("x", vec![opt("only", "only")])).unwrap_err();
        assert!(err.to_string().contains("2-4"));

        // Rejects > 4 options
        let five: Vec<_> = (0..5).map(|i| opt(&format!("id{i}"), "label")).collect();
        assert!(validate_question(&q("x", five)).is_err());

        // Rejects empty option id
        assert!(validate_question(&q("x", vec![opt("", "A"), opt("b", "B")])).is_err());

        // Rejects empty option label
        assert!(validate_question(&q("x", vec![opt("a", ""), opt("b", "B")])).is_err());

        // Rejects duplicate option ids
        let err = validate_question(&q("x", vec![opt("dup", "A"), opt("dup", "B")])).unwrap_err();
        assert!(err.to_string().contains("unique"));

        // Rejects reserved "other" id
        let err =
            validate_question(&q("x", vec![opt("other", "Mine"), opt("a", "A")])).unwrap_err();
        assert!(err.to_string().contains("reserved"));
    }

    #[test]
    fn validate_batch_rules() {
        for n in 1..=4 {
            let b = Batch {
                questions: (0..n).map(|_| valid_q("q")).collect(),
            };
            validate_batch(&b).unwrap();
        }

        let err0 = validate_batch(&Batch { questions: vec![] }).unwrap_err();
        assert!(err0.to_string().contains("1-4"));

        let b5 = Batch {
            questions: (0..5).map(|_| valid_q("q")).collect(),
        };
        assert!(validate_batch(&b5).is_err());

        // Propagates per-question error with 0-based index ("question 1")
        let b_bad = Batch {
            questions: vec![valid_q("q1"), valid_q("")],
        };
        let err = validate_batch(&b_bad).unwrap_err();
        assert!(err.to_string().contains("question 1"), "got: {err}");
    }

    #[test]
    fn validate_answer_strict_three_way_mutex() {
        validate_answer(&AskAnswer {
            chosen_ids: vec!["a".into()],
            free_text: String::new(),
            cancelled: false,
        })
        .unwrap();

        validate_answer(&AskAnswer {
            chosen_ids: vec![],
            free_text: "custom".into(),
            cancelled: false,
        })
        .unwrap();

        validate_answer(&AskAnswer {
            chosen_ids: vec![],
            free_text: String::new(),
            cancelled: true,
        })
        .unwrap();

        // All empty -> invalid
        assert!(matches!(
            validate_answer(&AskAnswer {
                chosen_ids: vec![],
                free_text: String::new(),
                cancelled: false,
            }),
            Err(AskUserError::InvalidAnswer(_))
        ));

        // Chosen + free_text -> invalid
        assert!(
            validate_answer(&AskAnswer {
                chosen_ids: vec!["a".into()],
                free_text: "also".into(),
                cancelled: false,
            })
            .is_err()
        );

        // Cancelled + chosen -> invalid
        assert!(
            validate_answer(&AskAnswer {
                chosen_ids: vec!["a".into()],
                free_text: String::new(),
                cancelled: true,
            })
            .is_err()
        );

        // Cancelled + free_text -> invalid
        assert!(
            validate_answer(&AskAnswer {
                chosen_ids: vec![],
                free_text: "text".into(),
                cancelled: true,
            })
            .is_err()
        );

        // Empty element in chosen_ids -> invalid
        assert!(
            validate_answer(&AskAnswer {
                chosen_ids: vec!["".into()],
                free_text: String::new(),
                cancelled: false,
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn single_and_batch_callbacks_fallback_cancel_and_bounds() {
        // Disabled mode
        let disabled = Policy::new(Mode::Disabled);
        assert_eq!(disabled.mode(), Mode::Disabled);
        assert_eq!(
            disabled.ask(&valid_q("x")).await,
            Err(AskUserError::Disabled)
        );
        assert_eq!(
            disabled
                .ask_batch(&Batch {
                    questions: vec![valid_q("x")]
                })
                .await,
            Err(AskUserError::Disabled)
        );

        // No callback registered
        let no_cb = Policy::new(Mode::Ask);
        assert_eq!(
            no_cb.ask(&valid_q("x")).await,
            Err(AskUserError::NoCallback)
        );
        assert_eq!(
            no_cb
                .ask_batch(&Batch {
                    questions: vec![valid_q("x")]
                })
                .await,
            Err(AskUserError::NoCallback)
        );

        // Empty batch rejected even with callback
        assert!(matches!(
            no_cb.ask_batch(&Batch::default()).await,
            Err(AskUserError::InvalidBatch(_))
        ));

        // Single roundtrip via single callback
        let p = Policy::new(Mode::Ask);
        p.set_single_callback(Some(single_cb(|q| {
            Ok(AskAnswer {
                chosen_ids: vec![q.options[0].id.clone()],
                free_text: String::new(),
                cancelled: false,
            })
        })));
        let ans = p.ask(&valid_q("Pick")).await.unwrap();
        assert_eq!(ans.chosen_ids, vec!["a"]);

        // AskBatch falls back to single callback loop & stops on mid-batch cancel
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let asked_c = Arc::clone(&asked);
        p.set_single_callback(Some(single_cb(move |q| {
            asked_c.lock().unwrap().push(q.prompt.clone());
            if q.prompt == "q2" {
                Ok(AskAnswer {
                    chosen_ids: vec![],
                    free_text: String::new(),
                    cancelled: true,
                })
            } else {
                Ok(AskAnswer {
                    chosen_ids: vec![q.options[0].id.clone()],
                    free_text: String::new(),
                    cancelled: false,
                })
            }
        })));
        let batch_ans = p
            .ask_batch(&Batch {
                questions: vec![valid_q("q1"), valid_q("q2"), valid_q("q3")],
            })
            .await
            .unwrap();
        assert_eq!(*asked.lock().unwrap(), vec!["q1", "q2"]);
        assert_eq!(batch_ans.len(), 3);
        assert!(!batch_ans[0].cancelled);
        assert!(batch_ans[1].cancelled);
        assert!(batch_ans[2].cancelled);

        // Single callback returning Err propagates as CallbackFailed
        p.set_single_callback(Some(single_cb(|_| Err("io boom".into()))));
        assert_eq!(
            p.ask_batch(&Batch {
                questions: vec![valid_q("q1")]
            })
            .await,
            Err(AskUserError::CallbackFailed("io boom".into()))
        );

        // Batch callback wins over single callback; pads short and truncates long
        let single_hits = Arc::new(AtomicUsize::new(0));
        let single_hits_c = Arc::clone(&single_hits);
        p.set_single_callback(Some(single_cb(move |_| {
            single_hits_c.fetch_add(1, Ordering::SeqCst);
            Ok(AskAnswer {
                chosen_ids: vec!["a".into()],
                free_text: String::new(),
                cancelled: false,
            })
        })));
        p.set_batch_callback(Some(batch_cb(|_| {
            Ok(vec![AskAnswer {
                chosen_ids: vec!["a".into()],
                free_text: String::new(),
                cancelled: false,
            }])
        })));
        let padded = p
            .ask_batch(&Batch {
                questions: vec![valid_q("q1"), valid_q("q2"), valid_q("q3")],
            })
            .await
            .unwrap();
        assert_eq!(single_hits.load(Ordering::SeqCst), 0);
        assert_eq!(padded.len(), 3);
        assert!(padded[1].cancelled && padded[2].cancelled);

        p.set_batch_callback(Some(batch_cb(|_| {
            Ok(vec![
                AskAnswer {
                    chosen_ids: vec!["a".into()],
                    free_text: String::new(),
                    cancelled: false,
                },
                AskAnswer {
                    chosen_ids: vec!["b".into()],
                    free_text: String::new(),
                    cancelled: false,
                },
                AskAnswer {
                    chosen_ids: vec!["c".into()],
                    free_text: String::new(),
                    cancelled: false,
                },
            ])
        })));
        let truncated = p
            .ask_batch(&Batch {
                questions: vec![valid_q("q1"), valid_q("q2")],
            })
            .await
            .unwrap();
        assert_eq!(truncated.len(), 2);

        // Single ask() falls back to batch_cb when single_cb is None
        p.set_single_callback(None);
        let fallback_ans = p.ask(&valid_q("one")).await.unwrap();
        assert_eq!(fallback_ans.chosen_ids, vec!["a"]);

        // Empty return from batch_cb on single ask() yields cancelled placeholder
        p.set_batch_callback(Some(batch_cb(|_| Ok(vec![]))));
        let empty_ans = p.ask(&valid_q("one")).await.unwrap();
        assert!(empty_ans.cancelled);
    }

    #[tokio::test]
    async fn concurrent_ask_and_set_mode() {
        let p = Arc::new(Policy::new(Mode::Ask));
        p.set_single_callback(Some(single_cb(|_| {
            Ok(AskAnswer {
                chosen_ids: vec!["a".into()],
                free_text: String::new(),
                cancelled: false,
            })
        })));
        let mut tasks = Vec::new();
        for i in 0..16usize {
            let p_c = Arc::clone(&p);
            tasks.push(tokio::spawn(async move {
                let _ = p_c.ask(&valid_q("x")).await;
                p_c.set_mode(if i % 2 == 0 {
                    Mode::Ask
                } else {
                    Mode::Disabled
                });
                p_c.set_mode(Mode::Ask);
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        assert!(format!("{p:?}").contains("Policy"));
    }
}
