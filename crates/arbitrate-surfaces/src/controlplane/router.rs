//! Control-plane message router: bounded EventID LRU deduplication, `direct_at`
//! filtering, validation, 5 control commands (`/bind`, `/projects`, `/switch`,
//! `/new`, `/cancel`), prompt execution via [`Executor`], optional `StreamSender`
//! live forwarding, session writeback, and optional [`ReplySpeaker`] TTS port.

use crate::controlplane::bindings::{Binding, BindingStore, BindingStoreError};
use crate::controlplane::executor::{ExecRequest, Executor};
use crate::controlplane::frontend::{BoxFuture, ConvID, Frontend, Inbound, Reply};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Default capacity for the EventID bounded LRU cache.
pub const DEFAULT_DEDUP_CAPACITY: usize = 1024;

/// Unified hint returned when an unbound conversation sends a prompt, `/switch`, or `/new`.
pub const UNBOUND_HINT: &str =
    "该会话还没绑定项目。先发 /bind <项目路径>（目录必须存在），或 /projects 看候选。";

/// Optional outbound-voice port invoked best-effort AFTER [`Frontend::send`].
///
/// Decoupled here so Plan 7 (`Speaker`) plugs into [`RouterConfig::speaker`] cleanly
/// without any reverse dependency.
pub trait ReplySpeaker: Send + Sync {
    fn speak<'a>(
        &'a self,
        cancel: CancelSignal,
        conv: &'a ConvID,
        text: &'a str,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// Configuration for [`Router`].
#[derive(Default, Clone)]
pub struct RouterConfig {
    /// Candidate directories displayed by `/projects`. Convenience only, not an allowlist.
    pub projects: Vec<String>,
    /// Global `serve.yolo` switch OR'd with per-binding `yolo`.
    pub yolo: bool,
    /// Bounded EventID LRU capacity (`0` falls back to [`DEFAULT_DEDUP_CAPACITY`]).
    pub dedup_capacity: usize,
    /// Optional outbound TTS port called best-effort after text reply delivery.
    pub speaker: Option<Arc<dyn ReplySpeaker>>,
    /// Optional home directory override for `~` expansion (`None` uses `std::env::home_dir()`).
    pub home_dir: Option<PathBuf>,
}

struct TrackedRun {
    id: u64,
    cancel: CancelSource,
}

struct RunTrackerGuard<'a> {
    active: &'a Mutex<HashMap<ConvID, Vec<TrackedRun>>>,
    conv: ConvID,
    id: u64,
}

impl Drop for RunTrackerGuard<'_> {
    fn drop(&mut self) {
        let mut map = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = map.get_mut(&self.conv) {
            list.retain(|r| r.id != self.id);
            if list.is_empty() {
                map.remove(&self.conv);
            }
        }
    }
}

/// Inbound message router for the remote control plane.
pub struct Router {
    fronts: HashMap<String, Arc<dyn Frontend>>,
    store: Arc<BindingStore>,
    exec: Arc<Executor>,
    cfg: RouterConfig,
    dedup: EventDedup,
    next_run_id: AtomicU64,
    active: Mutex<HashMap<ConvID, Vec<TrackedRun>>>,
}

impl Router {
    /// Builds a [`Router`] keyed by each frontend's [`Frontend::name`].
    pub fn new(
        fronts: Vec<Arc<dyn Frontend>>,
        store: Arc<BindingStore>,
        exec: Arc<Executor>,
        mut cfg: RouterConfig,
    ) -> Self {
        let mut by_name = HashMap::with_capacity(fronts.len());
        for fe in fronts {
            by_name.insert(fe.name().to_owned(), fe);
        }
        if cfg.dedup_capacity == 0 {
            cfg.dedup_capacity = DEFAULT_DEDUP_CAPACITY;
        }
        let dedup = EventDedup::new(cfg.dedup_capacity);
        Self {
            fronts: by_name,
            store,
            exec,
            cfg,
            dedup,
            next_run_id: AtomicU64::new(1),
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Processes one inbound message strictly following:
    /// `EventID LRU dedup -> DirectAt filter -> validate -> command / prompt`.
    pub async fn handle(&self, cancel: CancelSignal, msg: Inbound) {
        // 1. Bounded EventID LRU deduplication (empty event_id is never deduped).
        if !msg.event_id.is_empty() && !self.dedup.first_sighting(&msg.event_id) {
            return;
        }

        // 2. DirectAt filter: silent drop for non-directed group chatter.
        if !msg.direct_at {
            return;
        }

        // 3. Validate non-empty text (ConvID is already validated at construction).
        if msg.text.trim().is_empty() {
            eprintln!(
                "controlplane: router: drop empty message from {} (event {:?})",
                msg.conv, msg.event_id
            );
            return;
        }

        // 4. Route commands vs ordinary prompts.
        if let Some((cmd, rest)) = cut_command(&msg.text) {
            self.handle_command(cancel, &msg, cmd, rest).await;
            return;
        }
        // Box the prompt execution branch so `Router::handle` keeps a tiny stack frame
        // even in unoptimized debug builds on Windows's 1 MiB main thread.
        Box::pin(self.handle_prompt(cancel, msg)).await;
    }

    async fn handle_command(&self, cancel: CancelSignal, msg: &Inbound, cmd: &str, rest: &str) {
        match cmd {
            "bind" => self.cmd_bind(cancel, msg, rest).await,
            "switch" => self.cmd_switch(cancel, msg, rest).await,
            "new" => self.cmd_new(cancel, msg).await,
            "projects" => self.cmd_projects(cancel, msg).await,
            "cancel" => self.cmd_cancel(cancel, msg).await,
            _ => {
                let text = format!(
                    "未知指令 /{cmd}。可用：/bind <项目路径> · /projects · /switch <项目路径> · /new · /cancel"
                );
                self.reply(cancel, &msg.conv, &text).await;
            }
        }
    }

    async fn put_binding(&self, cancel: CancelSignal, conv: &ConvID, binding: Binding) -> bool {
        if let Err(err) = self.store.put(binding) {
            let text = format!("写入绑定失败：{err}");
            self.reply(cancel, conv, &text).await;
            return false;
        }
        true
    }

    async fn cmd_bind(&self, cancel: CancelSignal, msg: &Inbound, raw_path: &str) {
        if raw_path.is_empty() {
            self.reply(
                cancel,
                &msg.conv,
                "用法：/bind <项目路径>（目录必须存在；~ 开头会展开）",
            )
            .await;
            return;
        }
        let abs = match resolve_project_path(raw_path, self.cfg.home_dir.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                let text = format!("绑定失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
        };
        let yolo = match self.store.get(&msg.conv) {
            Ok(old) => old.yolo,
            Err(BindingStoreError::NotFound(_)) => false,
            Err(err @ BindingStoreError::Corrupt { .. }) => {
                let text = format!("读取绑定失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
            // Fall through on I/O error (e.g. parent dir is a regular file on Unix ENOTDIR)
            // so `put_binding` surfaces consistent "写入绑定失败" across Unix and Windows.
            Err(_) => false,
        };
        let binding = Binding {
            conv_id: msg.conv.clone(),
            project_path: abs.clone(),
            session_id: String::new(),
            yolo,
            updated_at: 0,
        };
        if !self.put_binding(cancel.clone(), &msg.conv, binding).await {
            return;
        }
        let text = format!("已绑定项目 {abs}（会话已重置）。直接发消息开始。");
        self.reply(cancel, &msg.conv, &text).await;
    }

    async fn cmd_switch(&self, cancel: CancelSignal, msg: &Inbound, raw_path: &str) {
        if raw_path.is_empty() {
            self.reply(cancel, &msg.conv, "用法：/switch <项目路径>")
                .await;
            return;
        }
        let old = match self.store.get(&msg.conv) {
            Ok(b) => b,
            Err(BindingStoreError::NotFound(_)) => {
                self.reply(cancel, &msg.conv, UNBOUND_HINT).await;
                return;
            }
            Err(err) => {
                let text = format!("读取绑定失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
        };
        let abs = match resolve_project_path(raw_path, self.cfg.home_dir.as_deref()) {
            Ok(p) => p,
            Err(err) => {
                let text = format!("切换失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
        };
        let binding = Binding {
            conv_id: msg.conv.clone(),
            project_path: abs.clone(),
            session_id: String::new(),
            yolo: old.yolo,
            updated_at: 0,
        };
        if !self.put_binding(cancel.clone(), &msg.conv, binding).await {
            return;
        }
        let text = format!("已切换项目：{abs}（会话已重置）。");
        self.reply(cancel, &msg.conv, &text).await;
    }

    async fn cmd_new(&self, cancel: CancelSignal, msg: &Inbound) {
        let mut old = match self.store.get(&msg.conv) {
            Ok(b) => b,
            Err(BindingStoreError::NotFound(_)) => {
                self.reply(cancel, &msg.conv, UNBOUND_HINT).await;
                return;
            }
            Err(err) => {
                let text = format!("读取绑定失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
        };
        let project = old.project_path.clone();
        old.session_id.clear();
        if !self.put_binding(cancel.clone(), &msg.conv, old).await {
            return;
        }
        let text = format!("已开新会话（项目不变：{project}）。");
        self.reply(cancel, &msg.conv, &text).await;
    }

    async fn cmd_projects(&self, cancel: CancelSignal, msg: &Inbound) {
        let mut out = String::from("候选项目：\n");
        if self.cfg.projects.is_empty() {
            out.push_str("（config 未配置 serve.projects —— /bind 可绑定任意存在的目录）\n");
        }
        let lookup = self.store.get(&msg.conv);
        let bound_opt = lookup.as_ref().ok();
        for p in &self.cfg.projects {
            let mut mark = "";
            if let Some(bound) = bound_opt
                && let Ok(abs) = abs_clean(Path::new(p))
                && abs.to_string_lossy() == bound.project_path
            {
                mark = "  ← 当前";
            }
            out.push_str("• ");
            out.push_str(p);
            out.push_str(mark);
            out.push('\n');
        }
        match lookup {
            Ok(bound) => {
                out.push_str("当前绑定：");
                out.push_str(&bound.project_path);
                if !bound.session_id.is_empty() {
                    out.push_str("（会话 ");
                    out.push_str(&bound.session_id);
                    out.push('）');
                }
            }
            Err(BindingStoreError::NotFound(_)) => {
                out.push_str("当前未绑定，/bind <路径> 绑定。");
            }
            Err(err) => {
                out.push_str("读取绑定失败：");
                out.push_str(&err.to_string());
            }
        }
        self.reply(cancel, &msg.conv, &out).await;
    }

    async fn cmd_cancel(&self, cancel: CancelSignal, msg: &Inbound) {
        let cancels = {
            let mut map = self.active.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&msg.conv).unwrap_or_default()
        };
        if cancels.is_empty() {
            self.reply(cancel, &msg.conv, "当前没有正在运行的任务。")
                .await;
            return;
        }
        for tracked in &cancels {
            tracked.cancel.cancel();
        }
        let text = if cancels.len() == 1 {
            "已中断 当前 run。".to_owned()
        } else {
            format!("已中断 {} 个排队/运行中的任务。", cancels.len())
        };
        self.reply(cancel, &msg.conv, &text).await;
    }

    async fn handle_prompt(&self, cancel: CancelSignal, msg: Inbound) {
        let mut binding = match self.store.get(&msg.conv) {
            Ok(b) => b,
            Err(BindingStoreError::NotFound(_)) => {
                self.reply(cancel, &msg.conv, UNBOUND_HINT).await;
                return;
            }
            Err(err) => {
                let text = format!("读取绑定失败：{err}");
                self.reply(cancel, &msg.conv, &text).await;
                return;
            }
        };

        let (run_source, run_cancel) = cancel.child();
        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = self.active.lock().unwrap_or_else(|e| e.into_inner());
            map.entry(msg.conv.clone()).or_default().push(TrackedRun {
                id: run_id,
                cancel: run_source,
            });
        }
        let _guard = RunTrackerGuard {
            active: &self.active,
            conv: msg.conv.clone(),
            id: run_id,
        };

        let req = ExecRequest {
            conv: msg.conv.as_str().to_owned(),
            dir: PathBuf::from(&binding.project_path),
            session_id: binding.session_id.clone(),
            message: msg.text,
            yolo: self.cfg.yolo || binding.yolo,
        };

        let source = self.fronts.get(msg.conv.frontend_name());
        let scoped = source.and_then(|fe| fe.for_run());
        let destination = scoped.as_ref().or(source);
        let stream_sender = destination.and_then(|fe| fe.stream_sender());

        let exec_res = if let Some(ss) = stream_sender {
            let conv_for_stream = msg.conv.clone();
            let handler_cancel = cancel.clone();
            self.exec
                .run_stream_with(run_cancel.clone(), req, move |ev| {
                    let ss = Arc::clone(&ss);
                    let conv = conv_for_stream.clone();
                    let hc = handler_cancel.clone();
                    async move {
                        if let Err(err) = ss.send_stream(hc, &conv, ev).await {
                            eprintln!("controlplane: router: stream send to {conv} failed: {err}");
                        }
                    }
                })
                .await
        } else {
            self.exec.run(run_cancel.clone(), req).await
        };

        let res = match exec_res {
            Ok(r) => r,
            Err(err) => {
                if run_cancel.is_cancelled() && !cancel.is_cancelled() {
                    self.deliver(destination, cancel, &msg.conv, "run 已中断。")
                        .await;
                } else {
                    let text = format!("run 失败：{err}");
                    self.deliver(destination, cancel, &msg.conv, &text).await;
                }
                return;
            }
        };

        if !res.session_id.is_empty() && res.session_id != binding.session_id {
            binding.session_id = res.session_id;
            if let Err(err) = self.store.put(binding) {
                eprintln!("controlplane: router: writeback {} failed: {err}", msg.conv);
            }
        }

        let text = if res.reply.trim().is_empty() {
            "（本次运行没有文本输出）"
        } else {
            res.reply.as_str()
        };
        self.deliver(destination, cancel, &msg.conv, text).await;
    }

    async fn reply(&self, cancel: CancelSignal, conv: &ConvID, text: &str) {
        self.deliver(self.fronts.get(conv.frontend_name()), cancel, conv, text)
            .await;
    }

    async fn deliver(
        &self,
        destination: Option<&Arc<dyn Frontend>>,
        cancel: CancelSignal,
        conv: &ConvID,
        text: &str,
    ) {
        let Some(fe) = destination else {
            eprintln!(
                "controlplane: router: no frontend {:?} for {conv} — reply dropped",
                conv.frontend_name()
            );
            return;
        };
        if let Err(err) = fe
            .send(
                cancel.clone(),
                conv,
                Reply {
                    text: text.to_owned(),
                },
            )
            .await
        {
            eprintln!("controlplane: router: send to {conv} failed: {err}");
        }
        if let Some(speaker) = &self.cfg.speaker
            && let Err(err) = speaker.speak(cancel, conv, text).await
        {
            eprintln!("controlplane: router: speak to {conv}: {err}");
        }
    }
}

/// Splits `"/bind /some/path"` into `Some(("bind", "/some/path"))`.
/// Mirrors `router.go:150-156` (splits on first ASCII space, trims rest; bare `"/"` returns `None`).
fn cut_command(text: &str) -> Option<(&str, &str)> {
    let (word, rest) = match text.split_once(' ') {
        Some((w, r)) => (w, r),
        None => (text, ""),
    };
    let cmd = word.strip_prefix('/')?;
    if cmd.is_empty() {
        return None;
    }
    Some((cmd, rest.trim()))
}

/// Pure lexical absolutization & `.` / `..` folding (never calls `fs::canonicalize`).
fn abs_clean(path: &Path) -> io::Result<PathBuf> {
    let abs = std::path::absolute(path)?;
    let mut out = PathBuf::new();
    let mut has_root = false;
    let mut normal_depth = 0usize;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => {
                out.push(comp.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normal_depth > 0 {
                    out.pop();
                    normal_depth -= 1;
                } else if !has_root {
                    out.push(comp.as_os_str());
                }
            }
            Component::Normal(seg) => {
                out.push(seg);
                normal_depth += 1;
            }
        }
    }
    Ok(out)
}

fn resolve_project_path(raw: &str, home_override: Option<&Path>) -> Result<String, String> {
    let expanded: PathBuf = if raw == "~" {
        resolve_home_dir(home_override)?
    } else if let Some(rest) = strip_tilde_prefix(raw) {
        let home = resolve_home_dir(home_override)?;
        if rest.is_empty() {
            home
        } else {
            home.join(rest)
        }
    } else {
        PathBuf::from(raw)
    };

    let abs = abs_clean(&expanded).map_err(|e| format!("解析路径: {e}"))?;
    let abs_str = abs.to_string_lossy().into_owned();
    let meta = std::fs::metadata(&abs).map_err(|_| format!("目录不存在：{abs_str}"))?;
    if !meta.is_dir() {
        return Err(format!("不是目录：{abs_str}"));
    }
    Ok(abs_str)
}

fn strip_tilde_prefix(raw: &str) -> Option<&str> {
    if let Some(rest) = raw.strip_prefix("~/") {
        return Some(trim_leading_seps(rest));
    }
    #[cfg(windows)]
    if let Some(rest) = raw.strip_prefix("~\\") {
        return Some(trim_leading_seps(rest));
    }
    None
}

fn trim_leading_seps(s: &str) -> &str {
    #[cfg(windows)]
    {
        s.trim_start_matches(['/', '\\'])
    }
    #[cfg(not(windows))]
    {
        s.trim_start_matches('/')
    }
}

fn resolve_home_dir(override_dir: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(dir) = override_dir {
        return Ok(dir.to_path_buf());
    }
    std::env::home_dir().ok_or_else(|| "解析 ~ (home): unable to determine home directory".into())
}

// ---- O(1) safe index-based bounded LRU EventID deduplication ----

struct LruNode {
    key: String,
    prev: Option<usize>,
    next: Option<usize>,
}

struct LruState {
    cap: usize,
    nodes: Vec<LruNode>,
    index: HashMap<String, usize>,
    head: Option<usize>,
    tail: Option<usize>,
}

impl LruState {
    fn new(cap: usize) -> Self {
        let cap = if cap == 0 {
            DEFAULT_DEDUP_CAPACITY
        } else {
            cap
        };
        Self {
            cap,
            nodes: Vec::with_capacity(cap.min(1024)),
            index: HashMap::with_capacity(cap.min(1024)),
            head: None,
            tail: None,
        }
    }

    fn detach(&mut self, idx: usize) {
        let prev = self.nodes[idx].prev;
        let next = self.nodes[idx].next;
        match prev {
            Some(p) => self.nodes[p].next = next,
            None => self.head = next,
        }
        match next {
            Some(n) => self.nodes[n].prev = prev,
            None => self.tail = prev,
        }
        self.nodes[idx].prev = None;
        self.nodes[idx].next = None;
    }

    fn push_front(&mut self, idx: usize) {
        self.nodes[idx].prev = None;
        self.nodes[idx].next = self.head;
        match self.head {
            Some(old_head) => self.nodes[old_head].prev = Some(idx),
            None => self.tail = Some(idx),
        }
        self.head = Some(idx);
    }

    fn first_sighting(&mut self, id: &str) -> bool {
        if let Some(&idx) = self.index.get(id) {
            if self.head != Some(idx) {
                self.detach(idx);
                self.push_front(idx);
            }
            return false;
        }
        if self.nodes.len() < self.cap {
            let idx = self.nodes.len();
            self.nodes.push(LruNode {
                key: id.to_owned(),
                prev: None,
                next: None,
            });
            self.index.insert(id.to_owned(), idx);
            self.push_front(idx);
        } else if let Some(evict_idx) = self.tail {
            // Reuse the evicted tail slot in place (O(1), bounded memory).
            self.detach(evict_idx);
            let old_key = std::mem::replace(&mut self.nodes[evict_idx].key, id.to_owned());
            self.index.remove(&old_key);
            self.index.insert(id.to_owned(), evict_idx);
            self.push_front(evict_idx);
        }
        true
    }
}

struct EventDedup {
    mu: Mutex<LruState>,
}

impl EventDedup {
    fn new(capacity: usize) -> Self {
        Self {
            mu: Mutex::new(LruState::new(capacity)),
        }
    }

    fn first_sighting(&self, id: &str) -> bool {
        self.mu
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .first_sighting(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Mirrors upstream TestEventDedup_LRUEvictionAndTouch + capacity 0/1 edge cases.
    #[test]
    fn event_dedup_lru_eviction_and_touch() {
        let d = EventDedup::new(2);
        assert!(d.first_sighting("A"));
        assert!(d.first_sighting("B"));
        assert!(
            !d.first_sighting("A"),
            "repeat A must be deduped and touched"
        );
        assert!(d.first_sighting("C"), "C is novel and evicts B (not A)");
        // Check A BEFORE re-adding B (re-adding B would evict A).
        assert!(!d.first_sighting("A"), "A must remain remembered");
        assert!(d.first_sighting("B"), "B was least-recent and evicted");

        // Capacity 1 edge case.
        let d1 = EventDedup::new(1);
        assert!(d1.first_sighting("X"));
        assert!(!d1.first_sighting("X"));
        assert!(d1.first_sighting("Y"));
        assert!(!d1.first_sighting("Y"));
        assert!(d1.first_sighting("X"));

        // Capacity 0 falls back to DEFAULT_DEDUP_CAPACITY.
        let d0 = EventDedup::new(0);
        assert!(d0.first_sighting("Z"));
        assert!(!d0.first_sighting("Z"));
    }

    #[test]
    fn cut_command_matches_upstream_rules() {
        assert_eq!(cut_command("/bind /tmp/a"), Some(("bind", "/tmp/a")));
        assert_eq!(
            cut_command("/bind   /tmp/a b  "),
            Some(("bind", "/tmp/a b"))
        );
        assert_eq!(cut_command("/projects"), Some(("projects", "")));
        assert_eq!(cut_command("/"), None);
        assert_eq!(cut_command(" /bind /tmp/a"), None);
        assert_eq!(cut_command("hello world"), None);
    }

    #[test]
    fn abs_clean_and_resolve_project_path_tilde_edges() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "router-unit-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("proj");
        std::fs::create_dir_all(&proj).unwrap();

        // `~`, `~/proj`, `~//proj` all expand under injected home.
        assert_eq!(
            resolve_project_path("~", Some(&dir)).unwrap(),
            abs_clean(&dir).unwrap().to_string_lossy()
        );
        assert_eq!(
            resolve_project_path("~/proj", Some(&dir)).unwrap(),
            abs_clean(&proj).unwrap().to_string_lossy()
        );
        assert_eq!(
            resolve_project_path("~//proj", Some(&dir)).unwrap(),
            abs_clean(&proj).unwrap().to_string_lossy()
        );
        // `~foo` must NOT expand.
        assert!(resolve_project_path("~foo", Some(&dir)).is_err());

        // Lexical `..` and trailing slash folding matches clean path.
        let messy = proj.join("sub").join("..");
        assert_eq!(abs_clean(&messy).unwrap(), abs_clean(&proj).unwrap());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
