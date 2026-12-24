//! Session memory snapshots, deltas, and observation queue.

mod observe;

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use arbitrate_state::memory::{Entry, MAX_M_INDEX_TOKENS, ProjectMemory};
use arbitrate_state::soul::{Soul, estimate_tokens, truncate_soul_stable};
use arbitrate_tools::cancel::{CancelSignal, ExecContext};
use arbitrate_tools::tools::memorytool::{ClockFn, EnqueueFn};
use tokio::sync::mpsc;

use crate::distill::Distiller;
use crate::hooks::{
    HookError, HookFuture, Observer, PostToolUseEvent, PrePromptHook, PrePromptIn, PrePromptOut,
    Registry, SessionEndEvent, SessionStartEvent,
};
use observe::ObserveQueue;
pub use observe::{ObserveOutcome, ObserveResult};

pub const ENV_AUTO_DISTILL: &str = "SEEK_AUTO_DISTILL";
pub const ENV_OBSERVE_MAX: &str = "SEEK_OBSERVE_MAX";
pub const DEFAULT_OBSERVE_MAX: NonZeroUsize = NonZeroUsize::new(10).unwrap();

pub fn auto_distill_enabled_from(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "" | "1" | "true" | "yes" | "on"
    )
}

pub fn observe_max_from(value: Option<&str>) -> NonZeroUsize {
    value
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(DEFAULT_OBSERVE_MAX)
}

#[derive(Clone)]
pub struct MemoryHookOptions {
    pub project: Option<Arc<ProjectMemory>>,
    pub soul: Option<Arc<Soul>>,
    pub save: bool,
    pub clock: ClockFn,
    pub auto_distill: bool,
    pub distiller: Option<Arc<Distiller>>,
    pub observe_max: NonZeroUsize,
    pub observe_results: Option<mpsc::Sender<ObserveResult>>,
}

impl Default for MemoryHookOptions {
    fn default() -> Self {
        Self {
            project: None,
            soul: None,
            save: true,
            clock: Arc::new(unix_now),
            auto_distill: true,
            distiller: None,
            observe_max: DEFAULT_OBSERVE_MAX,
            observe_results: None,
        }
    }
}

pub struct MemoryHook {
    project: Option<Arc<ProjectMemory>>,
    soul: Option<Arc<Soul>>,
    save: bool,
    clock: ClockFn,
    recall_registered: AtomicBool,
    snapshot: Mutex<Arc<OnceLock<HashSet<String>>>>,
    observations: Option<Arc<ObserveQueue>>,
    warnings: Mutex<Vec<String>>,
    lifecycle: tokio::sync::Mutex<()>,
}

impl MemoryHook {
    pub fn new(options: MemoryHookOptions) -> Self {
        let observations = if options.save && options.auto_distill {
            options
                .project
                .clone()
                .zip(options.distiller)
                .map(|(project, distiller)| {
                    Arc::new(ObserveQueue::new(
                        project,
                        distiller,
                        options.clock.clone(),
                        options.observe_max.get(),
                        options.observe_results,
                    ))
                })
        } else {
            None
        };
        Self {
            project: options.project,
            soul: options.soul,
            save: options.save,
            clock: options.clock,
            recall_registered: AtomicBool::new(false),
            snapshot: Mutex::default(),
            observations,
            warnings: Mutex::default(),
            lifecycle: tokio::sync::Mutex::new(()),
        }
    }

    /// Registers this session's memory hooks before other prompt decorators.
    pub fn register(self: &Arc<Self>, registry: &mut Registry) {
        registry.prepend_prompt_hook("memory", self.clone());
        registry.register_session_start("memory", self.clone());
        registry.register_session_end("memory", self.clone());
        registry.register_post_tool_use("memory", self.clone());
    }

    /// Supplies the tool callback before assembly freezes its wire definitions.
    pub fn enqueue(&self) -> Option<EnqueueFn> {
        let queue = self.observations.clone()?;
        Some(Arc::new(move |ctx: &ExecContext, entry| {
            queue.enqueue(ctx, entry)
        }))
    }

    /// Uses the final tool registry's availability when rendering recall guidance.
    pub fn set_recall_registered(&self, registered: bool) {
        self.recall_registered.store(registered, Ordering::Relaxed);
    }

    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.warnings))
    }

    pub async fn session_start(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        self.finish_observations().await;
        *lock(&self.snapshot) = Arc::default();
        if self.save
            && let Some(project) = &self.project
            && let Err(error) = project.run_gc((self.clock)())
        {
            self.warn(format!("project memory GC: {error}"));
        }
        self.start_child();
    }

    /// Child hooks own their observation queues. Project GC is a root-session action.
    pub(crate) fn start_child(&self) {
        if let Some(queue) = &self.observations {
            queue.start();
        }
    }

    pub async fn session_end(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        self.finish_observations().await;
    }

    async fn finish_observations(&self) {
        if let Some(queue) = &self.observations
            && let Err(error) = queue.finish().await
        {
            self.warn(format!("memory_observe statistics: {error}"));
        }
    }

    fn warn(&self, message: String) {
        lock(&self.warnings).push(message);
    }

    fn prepare(&self) -> PrePromptOut {
        let snapshot = lock(&self.snapshot).clone();
        let entries: Vec<_> = self
            .project
            .as_ref()
            .map_or_else(Vec::new, |project| project.entries())
            .into_iter()
            .filter(|entry| !entry.is_stale())
            .collect();
        if let Some(known) = snapshot.get() {
            return PrePromptOut {
                prepend: delta(&entries, known).into_iter().collect(),
                ..PrePromptOut::default()
            };
        }

        let mut prepend = Vec::new();
        if let Some(soul) = &self.soul
            && !soul.stable.trim().is_empty()
        {
            let stable = truncate_soul_stable(&soul.stable);
            prepend.push(context_block("memory.soul", &stable));
        }
        let stats = self.stat_line();
        if !entries.is_empty() {
            let body = index(
                &entries,
                self.recall_registered.load(Ordering::Relaxed),
                stats.as_deref(),
            );
            prepend.push(context_block("memory.index", &body));
        }
        let names = entries.into_iter().map(|entry| entry.name).collect();
        PrePromptOut {
            prepend,
            on_commit: Some(Box::new(move || {
                let _ = snapshot.set(names);
            })),
            ..PrePromptOut::default()
        }
    }

    fn stat_line(&self) -> Option<String> {
        match self.project.as_ref()?.load_observe_stats() {
            Ok(Some(stats)) if stats.candidates_seen > 0 => Some(format!(
                "最近 memory_observe 统计：{} 次调用，{} 条保存",
                stats.candidates_seen, stats.candidates_saved
            )),
            Ok(_) => None,
            Err(error) => {
                self.warn(format!("memory_observe statistics: {error}"));
                None
            }
        }
    }
}

impl PrePromptHook for MemoryHook {
    fn on_pre_prompt<'a>(
        &'a self,
        _: PrePromptIn<'a>,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, Result<PrePromptOut, HookError>> {
        Box::pin(async move { Ok(self.prepare()) })
    }
}

impl Observer<SessionStartEvent> for MemoryHook {
    fn observe<'a>(
        &'a self,
        _: &'a SessionStartEvent,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(self.session_start())
    }
}

impl Observer<SessionEndEvent> for MemoryHook {
    fn observe<'a>(
        &'a self,
        _: &'a SessionEndEvent,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        Box::pin(self.session_end())
    }
}

impl Observer<PostToolUseEvent> for MemoryHook {
    fn observe<'a>(
        &'a self,
        _: &'a PostToolUseEvent,
        _: Option<&'a CancelSignal>,
    ) -> HookFuture<'a, ()> {
        // The tool already enqueued its candidate during execution.
        Box::pin(async {})
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            elapsed.as_secs().try_into().unwrap_or(i64::MAX)
        })
}

fn context_block(source: &str, body: &str) -> String {
    format!("<context source=\"{source}\">\n{body}\n</context>")
}

fn delta(entries: &[Entry], known: &HashSet<String>) -> Option<String> {
    let mut additions: Vec<_> = entries
        .iter()
        .filter(|entry| !known.contains(&entry.name))
        .collect();
    if additions.is_empty() {
        return None;
    }
    additions.sort_unstable_by(|left, right| left.name.cmp(&right.name));
    let mut body = String::from("New entries added since session start:\n");
    for entry in additions {
        append_entry(&mut body, entry);
    }
    Some(context_block("memory.delta", body.trim_end_matches('\n')))
}

fn index(entries: &[Entry], recall_registered: bool, stats: Option<&str>) -> String {
    let mut ranked: Vec<_> = entries.iter().collect();
    let full = grouped_index(&ranked, recall_registered, None, stats);
    if estimate_tokens(&full) <= MAX_M_INDEX_TOKENS {
        return full;
    }
    ranked.sort_unstable_by(|left, right| {
        right
            .pinned
            .cmp(&left.pinned)
            .then_with(|| right.recall_count.cmp(&left.recall_count))
            .then_with(|| left.name.cmp(&right.name))
    });
    let mut body = grouped_index(&[], recall_registered, None, stats);
    let mut included = 0;
    for count in 1..=ranked.len() {
        let candidate = grouped_index(&ranked[..count], recall_registered, None, stats);
        if estimate_tokens(&candidate) > MAX_M_INDEX_TOKENS {
            break;
        }
        body = candidate;
        included = count;
    }
    let notice = format!(
        "... and {} more (truncated to fit token budget)",
        ranked.len() - included
    );
    let with_notice = grouped_index(&ranked[..included], recall_registered, Some(&notice), stats);
    if estimate_tokens(&with_notice) <= MAX_M_INDEX_TOKENS {
        return with_notice;
    }
    body
}

fn grouped_index(
    entries: &[&Entry],
    recall_registered: bool,
    notice: Option<&str>,
    stats: Option<&str>,
) -> String {
    let mut groups: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    let mut general = Vec::new();
    for &entry in entries {
        if let Some(tag) = entry.tags.first().filter(|tag| !tag.is_empty()) {
            groups.entry(tag).or_default().push(entry);
        } else {
            general.push(entry);
        }
    }
    let mut body = if recall_registered {
        String::from(
            "Project memory index — call memory_recall(name) to fetch full content for any entry below.",
        )
    } else {
        String::from("Project memory index")
    };
    for (group, mut entries) in groups
        .into_iter()
        .chain((!general.is_empty()).then_some(("general", general)))
    {
        entries.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        let _ = write!(body, "\n\n### {group}\n");
        for entry in entries {
            append_entry(&mut body, entry);
        }
        body.pop();
    }
    if let Some(notice) = notice {
        let _ = write!(body, "\n{notice}");
    }
    if let Some(stats) = stats {
        let _ = write!(body, "\n\n{stats}");
    }
    body
}

fn append_entry(body: &mut String, entry: &Entry) {
    let prefix = if entry.auto_sourced { "[auto] " } else { "" };
    let _ = writeln!(body, "- {prefix}{}: {}", entry.name, entry.tagline);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grouped_index_places_empty_first_tag_in_general() {
        let mut entry = Entry::new("alpha", "first", "content");
        entry.tags = vec![String::new(), "later".to_owned()];

        assert_eq!(
            grouped_index(&[&entry], false, None, None),
            "Project memory index\n\n### general\n- alpha: first"
        );
    }
}
