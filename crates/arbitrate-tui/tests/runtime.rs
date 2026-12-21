use arbitrate_tui::{
    elm::{AppModel, CoreMsg},
    model::{Model, Startup},
    msg::{Effect, Msg},
    test_driver::TestHarness,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
fn key(k: KeyCode) -> Msg {
    Msg::Core(CoreMsg::Key(KeyEvent::new(k, KeyModifiers::NONE)))
}
#[test]
fn stale_preparation_cannot_start_another_turn() {
    let mut a = TestHarness::new(80, 24, 1, Model::new(Startup::default()));
    a.send(key(KeyCode::Char('a')));
    let effects = a.send(key(KeyCode::Enter));
    let id = effects
        .iter()
        .find_map(|e| match e {
            Effect::Prepare(id, _) => Some(*id),
            _ => None,
        })
        .unwrap();
    a.send(key(KeyCode::Esc));
    a.send(key(KeyCode::Enter));
    assert!(a.send(Msg::Prepared(id, Ok(Default::default()))).is_empty());
    a.render();
    a.assert_no_line_overflow();
}

#[test]
fn zero_size_and_width_change_do_not_acknowledge_unwritten_scrollback() {
    use arbitrate_tui::terminal::InlineTerminal;
    use ratatui::{backend::TestBackend, text::Line};
    let mut t = InlineTerminal::from_backend(TestBackend::new(20, 6), 1).unwrap();
    let lines = [Line::from("A")];
    for (w, h) in [(0, 0), (20, 0), (10, 6)] {
        t.shared_backend().with_mut(|b| b.resize(w, h));
        assert!(!t.try_commit(20, &lines).unwrap());
    }
    assert!(t.try_commit(10, &lines).unwrap());
}

use arbitrate_agent::{Event, agent::SummaryError};
use arbitrate_core::types::{FilePart, ImagePart, Message, Usage};
use arbitrate_tools::cancel::{CancelSignal, CancelSource};
use arbitrate_tui::{
    loop_driver::{LoopChannels, TerminalInput, TurnCancelSlot},
    ports::{AgentHandle, BoxFuture, Host, PredictionToken, TuiOptions},
    run::{Runtime, drive},
    terminal::InlineTerminal,
};
use ratatui::backend::TestBackend;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;

struct Agent {
    writes: Option<mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>>,
    requests: mpsc::UnboundedSender<(String, mpsc::Sender<Event>, CancelSignal)>,
    log: Mutex<Vec<String>>,
}
impl Host for Agent {
    fn prediction(&self, _: CancelSignal) -> Option<arbitrate_tui::ports::Prediction> {
        self.writes.as_ref()?;
        Some(arbitrate_tui::ports::Prediction {
            token: PredictionToken {
                session_id: "session".into(),
                turn_version: 9,
            },
            result: Box::pin(async { "next".into() }),
        })
    }
    fn turn_version(&self) -> u64 {
        9
    }
}
impl AgentHandle for Agent {
    fn prompt(&self, text: &str, cancel: CancelSignal) -> Result<mpsc::Receiver<Event>, String> {
        let (tx, rx) = mpsc::channel(4);
        self.log.lock().unwrap().push(text.to_owned());
        self.requests.send((text.to_owned(), tx, cancel)).unwrap();
        Ok(rx)
    }
    fn prompt_files(
        &self,
        text: &str,
        images: Vec<ImagePart>,
        files: Vec<FilePart>,
        cancel: CancelSignal,
    ) -> Result<mpsc::Receiver<Event>, String> {
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].asset, "a b.png");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].asset, "c.txt");
        self.log.lock().unwrap().push("attachments".into());
        self.prompt(text, cancel)
    }
    fn messages(&self) -> Vec<Message> {
        vec![]
    }
    fn reset(&self, _: Vec<Message>) -> Result<(), String> {
        unreachable!()
    }
    fn summarise(&self, _: CancelSignal) -> BoxFuture<'_, Result<(String, Usage), SummaryError>> {
        unreachable!()
    }
    fn set_model(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn set_effort(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn set_mode_label(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn attach_predicted_next(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
    fn record_prediction(
        &self,
        token: PredictionToken,
        text: String,
        _: CancelSignal,
    ) -> BoxFuture<'_, Result<bool, String>> {
        Box::pin(async move {
            assert_eq!(token.turn_version, 9);
            assert_eq!(text, "next");
            let (release, wait) = tokio::sync::oneshot::channel();
            self.writes.as_ref().unwrap().send(release).unwrap();
            wait.await.unwrap();
            self.log.lock().unwrap().push("attached".into());
            Ok(true)
        })
    }
    fn cancel(&self) {}
    fn wait_idle(&self) -> BoxFuture<'_, ()> {
        Box::pin(async { self.log.lock().unwrap().push("idle".into()) })
    }
}

#[tokio::test]
async fn queue_dispatches_latest_after_idle_and_stop_cancels_second() {
    let (requests, mut rx) = mpsc::unbounded_channel();
    let agent = Arc::new(Agent {
        requests,
        log: Default::default(),
        writes: None,
    });
    let (tx, inputs) = mpsc::channel(1);
    let (_cancel, signal) = CancelSource::new();
    let mut channels = LoopChannels::minimal(signal.clone());
    channels.terminal_rx = Some(inputs);
    let runtime = Runtime::new(
        TuiOptions::new(agent.clone()),
        agent.clone(),
        TurnCancelSlot::new(signal),
    );
    let mut t = InlineTerminal::from_backend(TestBackend::new(80, 20), 1).unwrap();
    let mut m = Model::new(Startup::default());
    let send = |key| TerminalInput::Key(KeyEvent::new(key, KeyModifiers::NONE));
    let interact = async move {
        tx.send(send(KeyCode::Char('a'))).await.unwrap();
        tx.send(send(KeyCode::Enter)).await.unwrap();
        let (first, events, _) = rx.recv().await.unwrap();
        assert_eq!(first, "a");
        for c in ['b', 'c'] {
            tx.send(send(KeyCode::Char(c))).await.unwrap();
            tx.send(send(KeyCode::Enter)).await.unwrap();
        }
        tx.send(send(KeyCode::Left)).await.unwrap();
        events
            .send(Event::MessageEnd {
                message: Message {
                    role: "assistant".into(),
                    content: "response".into(),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        events
            .send(Event::TurnEnd {
                index: 1,
                tool_calls: 0,
                usage: Usage::default(),
            })
            .await
            .unwrap();
        drop(events);
        let (second, events, stop) = rx.recv().await.unwrap();
        assert_eq!(second, "c");
        drop(tx);
        stop.cancelled().await;
        events
            .send(Event::TurnEnd {
                index: 2,
                tool_calls: 1,
                usage: Usage::default(),
            })
            .await
            .unwrap();
        drop(events);
    };
    let mut output = vec![];
    tokio::time::timeout(Duration::from_secs(3), async {
        let (result, ()) = tokio::join!(
            drive(&mut t, &mut m, runtime, channels, &mut output),
            interact
        );
        result.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(*agent.log.lock().unwrap(), ["a", "idle", "c", "idle"]);
    assert_eq!(m.stream.stats.turns, 2);
}

use arbitrate_tui::{
    loop_driver::{BlockingInputSource, InputPoll},
    markdown::ThemeKind,
    run::run_with,
    terminal::{RestoreCoordinator, TerminalOps},
};
use std::io::{self, Write};

#[path = "fixtures/test_dir.rs"]
mod test_dir;

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<&'static str>>>);
impl Trace {
    fn push(&self, tag: &'static str) {
        self.0.lock().unwrap().push(tag)
    }
}
impl TerminalOps for Trace {
    fn enable_raw_mode(&self) -> io::Result<()> {
        self.push("raw");
        Ok(())
    }
    fn enable_bracketed_paste(&self) -> io::Result<()> {
        self.push("paste");
        Ok(())
    }
    fn disable_bracketed_paste(&self) -> io::Result<()> {
        self.push("disable");
        Ok(())
    }
    fn show_cursor(&self) -> io::Result<()> {
        self.push("cursor");
        Ok(())
    }
    fn disable_raw_mode(&self) -> io::Result<()> {
        self.push("restore");
        Ok(())
    }
    fn flush(&self) -> io::Result<()> {
        Ok(())
    }
}
struct Source(Trace);
impl BlockingInputSource for Source {
    fn poll_next(&mut self, _: Duration) -> InputPoll {
        self.0.push("poll");
        InputPoll::Closed
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.0.push("join")
    }
}
struct Output(Trace, &'static str, Vec<u8>);
impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.push(self.1);
        if self.1 == "fail" {
            return Err(io::Error::other("writer failed"));
        }
        self.2.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn reader_pauses_until_replay_and_raw_mode_and_joins_on_startup_errors() {
    for case in ["ok", "replay", "enter", "no-save"] {
        let trace = Trace::default();
        let agent = Arc::new(Agent {
            requests: mpsc::unbounded_channel().0,
            log: Default::default(),
            writes: None,
        });
        let (_, cancel) = CancelSource::new();
        let mut opts = TuiOptions::new(agent.clone());
        opts.no_save = case == "no-save";
        let rt = Runtime::new(opts, agent, TurnCancelSlot::new(cancel.clone()));
        let mut stdout = Output(
            trace.clone(),
            if case == "replay" { "fail" } else { "history" },
            vec![],
        );
        let mut stderr = Output(trace.clone(), "summary", vec![]);
        let probe = trace.clone();
        let coord = Arc::new(RestoreCoordinator::new(Arc::new(trace.clone())));
        let start = Startup {
            counts: Some((2, 3)),
            resumed: true,
            session_id: "abc".into(),
            history: vec![Message {
                role: "user".into(),
                content: "prior".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            run_with(
                start,
                rt,
                LoopChannels::minimal(cancel),
                Source(trace.clone()),
                move || {
                    probe.push("probe");
                    (ThemeKind::Light, vec![TerminalInput::Paste("draft".into())])
                },
                || 40,
                || {
                    if case == "enter" {
                        return Err(io::Error::other("raw failed"));
                    }
                    let guard = coord.enter_raw_mode()?;
                    Ok(InlineTerminal::from_backend(TestBackend::new(40, 12), 1)
                        .unwrap()
                        .with_raw_guard(guard))
                },
                &mut stdout,
                &mut stderr,
            ),
        )
        .await
        .unwrap();
        let log = trace.0.lock().unwrap();
        if matches!(case, "replay" | "enter") {
            assert!(result.is_err());
            assert_eq!(log.last(), Some(&"join"));
            assert!(!log.contains(&"poll"));
            assert!(stderr.2.is_empty());
        } else {
            result.unwrap();
            assert_eq!(
                &log[..9],
                [
                    "probe", "history", "raw", "paste", "poll", "join", "disable", "cursor",
                    "restore"
                ]
            );
            assert_eq!(log[9], "summary");
            let stderr = String::from_utf8(stderr.2).unwrap();
            assert_eq!(stderr.contains("arbitrate --resume abc"), case == "ok");
            assert!(stderr.contains("2 turns · 3 tools") && stderr.contains("resumed"));
        }
    }
}

#[tokio::test]
async fn no_save_rejects_logs_under_all_three_roots_and_preserves_legacy_decoys() {
    use std::fs;
    let temp = test_dir::TestDir::new();
    let roots = ["home", "sessions", ".arbitrate"].map(|name| temp.0.join(name));
    let legacy = temp.0.join(".seek");
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("keybindings.toml"), "not a binding").unwrap();
    for present in [false, true] {
        if present {
            for root in &roots {
                fs::create_dir(root).unwrap();
                fs::write(root.join("keep"), "original").unwrap()
            }
        }
        for root in &roots {
            let agent = Arc::new(Agent {
                requests: mpsc::unbounded_channel().0,
                log: Default::default(),
                writes: None,
            });
            let (_, signal) = CancelSource::new();
            let mut options = TuiOptions::new(agent.clone());
            options.no_save = true;
            let mut runtime = Runtime::new(options, agent, TurnCancelSlot::new(signal.clone()));
            runtime.keylog = Some(root.join("unexpected"));
            runtime.protected_dirs = roots.to_vec();
            let mut channels = LoopChannels::minimal(signal);
            let (tx, rx) = mpsc::channel(4);
            tx.send(TerminalInput::Paste("one\ntwo\nthree\nfour".into()))
                .await
                .unwrap();
            tx.send(TerminalInput::Key(KeyEvent::new(
                KeyCode::Char('x'),
                KeyModifiers::NONE,
            )))
            .await
            .unwrap();
            drop(tx);
            channels.terminal_rx = Some(rx);
            let mut m = Model::new(Startup::default());
            let mut t = InlineTerminal::from_backend(TestBackend::new(40, 12), 1).unwrap();
            drive(&mut t, &mut m, runtime, channels, &mut vec![])
                .await
                .unwrap();
            assert!(m.editor.text().starts_with("📋 pasted 4 lines"));
            assert_eq!(root.exists(), present);
            if present {
                assert_eq!(fs::read_dir(root).unwrap().count(), 1);
                assert_eq!(fs::read_to_string(root.join("keep")).unwrap(), "original");
            }
        }
    }
    assert_eq!(
        fs::read_to_string(legacy.join("keybindings.toml")).unwrap(),
        "not a binding"
    );
}

use ratatui::{
    backend::{Backend, ClearType, WindowSize},
    buffer::Cell,
    layout::{Position, Size},
};
struct Fallible {
    backend: TestBackend,
    remaining: usize,
    zero_after: Option<Arc<std::sync::atomic::AtomicUsize>>,
}
impl Backend for Fallible {
    type Error = io::Error;
    fn draw<'a, I: Iterator<Item = (u16, u16, &'a Cell)>>(&mut self, content: I) -> io::Result<()> {
        if self.remaining == 0 {
            return Err(io::Error::other("synthetic draw failure"));
        }
        self.remaining -= 1;
        self.backend.draw(content).unwrap();
        Ok(())
    }
    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.backend.append_lines(n).unwrap();
        Ok(())
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.backend.hide_cursor().unwrap();
        Ok(())
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.backend.show_cursor().unwrap();
        Ok(())
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.backend.get_cursor_position().unwrap())
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> io::Result<()> {
        self.backend.set_cursor_position(p).unwrap();
        Ok(())
    }
    fn clear(&mut self) -> io::Result<()> {
        self.backend.clear().unwrap();
        Ok(())
    }
    fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
        self.backend.clear_region(t).unwrap();
        Ok(())
    }
    fn size(&self) -> io::Result<Size> {
        use std::sync::atomic::Ordering;
        if let Some(count) = &self.zero_after
            && count.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)) == Ok(1)
        {
            return Ok(Size::new(0, 0));
        }
        Ok(self.backend.size().unwrap())
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(self.backend.window_size().unwrap())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
#[tokio::test]
async fn failing_draw_restores_after_releasing_backpressured_reader() {
    for remaining in [0, 1] {
        let trace = Trace::default();
        let coord = Arc::new(RestoreCoordinator::new(Arc::new(trace.clone())));
        let agent = Arc::new(Agent {
            requests: mpsc::unbounded_channel().0,
            log: Default::default(),
            writes: None,
        });
        let (_, signal) = CancelSource::new();
        let rt = Runtime::new(
            TuiOptions::new(agent.clone()),
            agent,
            TurnCancelSlot::new(signal.clone()),
        );
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            run_with(
                Startup::default(),
                rt,
                LoopChannels::minimal(signal),
                Source(trace.clone()),
                || {
                    (
                        ThemeKind::Dark,
                        vec![TerminalInput::Paste("input".into()); 256],
                    )
                },
                || 40,
                || {
                    let guard = coord.enter_raw_mode()?;
                    Ok(InlineTerminal::from_backend(
                        Fallible {
                            backend: TestBackend::new(40, 10),
                            remaining,
                            zero_after: None,
                        },
                        1,
                    )?
                    .with_raw_guard(guard))
                },
                &mut vec![],
                &mut vec![],
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap_err().to_string(), "synthetic draw failure");
        let log = trace.0.lock().unwrap();
        assert_eq!(log.last(), Some(&"restore"));
        assert!(log.contains(&"join"));
    }
}
#[test]
fn failed_attachment_preparation_restores_structured_path_and_rejects_repeated_results() {
    use arbitrate_tui::ports::Clipboard;
    let mut m = Model::new(Startup::default());
    let fx = m.update(CoreMsg::Paste(String::new()).into());
    let [Effect::Capture(id)] = fx.as_slice() else {
        panic!()
    };
    let path = std::path::PathBuf::from("含 空格.png");
    m.update(Msg::Captured(*id, Some(Clipboard::Image(path.clone()))));
    let fx = m.update(key(KeyCode::Enter));
    let [Effect::Prepare(id, original)] = fx.as_slice() else {
        panic!()
    };
    assert_eq!(original.images, vec![(0..original.text.len(), path)]);
    m.update(Msg::Prepared(*id, Err("unavailable".into())));
    assert!(
        m.update(Msg::Prepared(*id, Ok(Default::default())))
            .is_empty()
    );
    let fx = m.update(key(KeyCode::Enter));
    assert!(matches!(fx.as_slice(),[Effect::Prepare(_,s)] if s==original));
}

#[tokio::test]
async fn slow_prediction_write_allows_redraw_but_serializes_prompt_and_exit() {
    for quit in [false, true] {
        let (requests, mut rx) = mpsc::unbounded_channel();
        let (writes, mut write) = mpsc::unbounded_channel();
        let agent = Arc::new(Agent {
            requests,
            writes: Some(writes),
            log: Default::default(),
        });
        let mut opts = TuiOptions::new(agent.clone());
        opts.no_save = true;
        let (_, signal) = CancelSource::new();
        let mut runtime = Runtime::new(opts, agent.clone(), TurnCancelSlot::new(signal.clone()));
        let temp = test_dir::TestDir::new();
        let roots = ["home", "sessions", ".arbitrate"].map(|name| temp.0.join(name));
        if quit {
            for root in &roots {
                std::fs::create_dir(root).unwrap();
                std::fs::write(root.join("keep"), "original").unwrap();
            }
        }
        runtime.keylog = Some(roots[1].join("keylog"));
        runtime.protected_dirs = roots.to_vec();
        let mut channels = LoopChannels::minimal(signal);
        let (tx, inputs) = mpsc::channel(1);
        channels.terminal_rx = Some(inputs);
        let mut t = InlineTerminal::from_backend(TestBackend::new(80, 20), 1).unwrap();
        let screen = t.shared_backend().clone();
        let mut m = Model::new(Startup {
            session_id: "session".into(),
            suggestions: true,
            ..Default::default()
        });
        let enter = || TerminalInput::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let interact = async move {
            tx.send(TerminalInput::Paste("first".into())).await.unwrap();
            tx.send(enter()).await.unwrap();
            let (_, events, _) = rx.recv().await.unwrap();
            events
                .send(Event::MessageEnd {
                    message: Message {
                        role: "assistant".into(),
                        content: "ok".into(),
                        ..Default::default()
                    },
                })
                .await
                .unwrap();
            events
                .send(Event::AgentEnd {
                    turns: 1,
                    tool_calls: 0,
                    usage: Default::default(),
                })
                .await
                .unwrap();
            drop(events);
            let release = write.recv().await.unwrap();
            tx.send(TerminalInput::Paste("second".into()))
                .await
                .unwrap();
            while !screen.with(|b| {
                arbitrate_tui::test_driver::buffer_to_string(b.buffer()).contains("second")
            }) {
                tokio::task::yield_now().await;
            }
            if quit {
                drop(tx);
                tokio::task::yield_now().await;
                release.send(()).unwrap();
                return;
            }
            tx.send(enter()).await.unwrap();
            tx.send(TerminalInput::Key(KeyEvent::new(
                KeyCode::Left,
                KeyModifiers::NONE,
            )))
            .await
            .unwrap();
            assert!(rx.try_recv().is_err());
            release.send(()).unwrap();
            let (text, events, stop) = rx.recv().await.unwrap();
            assert_eq!(text, "second");
            drop(tx);
            stop.cancelled().await;
            drop(events);
        };
        let mut out = vec![];
        tokio::time::timeout(Duration::from_secs(3), async {
            let (result, ()) =
                tokio::join!(drive(&mut t, &mut m, runtime, channels, &mut out), interact);
            result.unwrap();
        })
        .await
        .unwrap();
        let expected = if quit {
            vec!["first", "idle", "attached"]
        } else {
            vec!["first", "idle", "attached", "second", "idle"]
        };
        assert_eq!(*agent.log.lock().unwrap(), expected);
        assert!(m.suggestion.is_none());
        for root in &roots {
            assert_eq!(root.exists(), quit);
            if quit {
                assert_eq!(std::fs::read_dir(root).unwrap().count(), 1);
                assert_eq!(
                    std::fs::read_to_string(root.join("keep")).unwrap(),
                    "original"
                );
            }
        }
    }
}

#[tokio::test]
async fn default_host_rejects_attachments_it_cannot_expand() {
    use arbitrate_tui::ports::Submission;
    let (_, signal) = CancelSource::new();
    let agent = Agent {
        requests: mpsc::unbounded_channel().0,
        log: Default::default(),
        writes: None,
    };
    let input = Submission {
        text: "@my image".into(),
        images: vec![(0..9, "my image".into())],
    };
    assert!(agent.expand_images(input, signal).await.is_err());
}

#[tokio::test]
async fn real_driver_expands_structured_images_before_files_then_dispatches_once() {
    use arbitrate_tui::ports::{Clipboard, Prepared, Submission};
    struct Attachments;
    impl Host for Attachments {
        fn expand_images(
            &self,
            input: Submission,
            _: CancelSignal,
        ) -> BoxFuture<'_, Result<Prepared, String>> {
            Box::pin(async move {
                assert_eq!(input.images, vec![(0..8, "a b.png".into())]);
                assert_eq!(input.text, "@a b.png @c.txt");
                Ok(Prepared {
                    text: "@c.txt".into(),
                    document_source: None,
                    images: vec![ImagePart {
                        asset: "a b.png".into(),
                        ..Default::default()
                    }],
                    files: vec![],
                })
            })
        }
        fn expand_files(
            &self,
            mut input: Prepared,
            _: CancelSignal,
        ) -> BoxFuture<'_, Result<Prepared, String>> {
            Box::pin(async move {
                assert_eq!(input.text, "@c.txt");
                assert_eq!(input.images.len(), 1);
                input.text = "expanded".into();
                input.files.push(FilePart {
                    asset: "c.txt".into(),
                    ..Default::default()
                });
                Ok(input)
            })
        }
    }
    let (requests, mut rx) = mpsc::unbounded_channel();
    let agent = Arc::new(Agent {
        requests,
        log: Default::default(),
        writes: None,
    });
    let (_, signal) = CancelSource::new();
    let mut channels = LoopChannels::minimal(signal.clone());
    let (tx, inputs) = mpsc::channel(1);
    channels.terminal_rx = Some(inputs);
    let rt = Runtime::new(
        TuiOptions::new(agent.clone()),
        Arc::new(Attachments),
        TurnCancelSlot::new(signal),
    );
    let mut t = InlineTerminal::from_backend(TestBackend::new(80, 20), 1).unwrap();
    let mut m = Model::new(Startup::default());
    let fx = m.update(CoreMsg::Paste(String::new()).into());
    let [Effect::Capture(id)] = fx.as_slice() else {
        panic!()
    };
    m.update(Msg::Captured(*id, Some(Clipboard::Image("a b.png".into()))));
    let submit = async move {
        tx.send(TerminalInput::Paste(" @c.txt".into()))
            .await
            .unwrap();
        tx.send(TerminalInput::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .await
        .unwrap();
        let (text, events, stop) = rx.recv().await.unwrap();
        assert_eq!(text, "expanded");
        drop(tx);
        stop.cancelled().await;
        drop(events);
    };
    let mut out = vec![];
    tokio::time::timeout(Duration::from_secs(3), async {
        let (result, ()) = tokio::join!(drive(&mut t, &mut m, rt, channels, &mut out), submit);
        result.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(
        *agent.log.lock().unwrap(),
        ["attachments", "expanded", "idle"]
    );
}

#[tokio::test]
async fn driver_retries_a_notice_once_after_zero_size_between_preflight_and_insert() {
    use arbitrate_tui::{msg::Intent, test_driver::buffer_to_string};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct ResizeOnHelp(Arc<AtomicUsize>);
    impl Host for ResizeOnHelp {
        fn intent(&self, intent: Intent) -> Option<Msg> {
            assert!(matches!(intent, Intent::Help));
            // The first query measures the block. The second checks the insert.
            self.0.store(2, Ordering::SeqCst);
            Some(CoreMsg::BackgroundNotice("notice-once".into()).into())
        }
    }
    let count = Arc::new(AtomicUsize::new(0));
    let mut t = InlineTerminal::from_backend(
        Fallible {
            backend: TestBackend::new(80, 24),
            remaining: usize::MAX,
            zero_after: Some(count.clone()),
        },
        1,
    )
    .unwrap();
    let agent = Arc::new(Agent {
        requests: mpsc::unbounded_channel().0,
        writes: None,
        log: Default::default(),
    });
    let (_, signal) = CancelSource::new();
    let rt = Runtime::new(
        TuiOptions::new(agent),
        Arc::new(ResizeOnHelp(count.clone())),
        TurnCancelSlot::new(signal.clone()),
    );
    let mut channels = LoopChannels::minimal(signal);
    let (tx, rx) = mpsc::channel(3);
    channels.terminal_rx = Some(rx);
    tx.send(TerminalInput::Key(KeyEvent::new(
        KeyCode::Char('?'),
        KeyModifiers::NONE,
    )))
    .await
    .unwrap();
    for _ in 0..2 {
        tx.send(TerminalInput::Resize {
            width: 80,
            height: 24,
        })
        .await
        .unwrap();
    }
    drop(tx);
    let mut m = Model::new(Startup::default());
    drive(&mut t, &mut m, rt, channels, &mut vec![])
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 0);
    t.shared_backend().with(|b| {
        let history = buffer_to_string(b.backend.scrollback());
        let visible = buffer_to_string(b.backend.buffer());
        assert_eq!(
            history.matches("notice-once").count() + visible.matches("notice-once").count(),
            1
        );
    });
}

#[test]
fn oversized_scrollback_preserves_the_batch_boundary_and_last_line() {
    use arbitrate_tui::test_driver::buffer_to_string;
    use ratatui::text::Line;
    let mut t = InlineTerminal::from_backend(TestBackend::new(80, 12), 1).unwrap();
    let lines: Vec<_> = (0..830)
        .map(|i| Line::from(format!("row-{i:04}")))
        .collect();
    assert!(t.try_commit(80, &lines).unwrap());
    t.shared_backend().with(|backend| {
        let text = format!(
            "{}\n{}",
            buffer_to_string(backend.scrollback()),
            buffer_to_string(backend.buffer())
        );
        let rows: Vec<_> = text
            .lines()
            .map(str::trim_end)
            .filter(|s| s.starts_with("row-"))
            .collect();
        assert_eq!(rows.len(), 830);
        assert_eq!(&rows[818..821], &["row-0818", "row-0819", "row-0820"]);
        assert_eq!(rows.last(), Some(&"row-0829"));
    });
}

#[test]
fn buffered_subcommand_distinguishes_output_diagnostics_and_error() {
    use arbitrate_tui::{ports::CapturedOutput, render::Block};
    let capture = CapturedOutput {
        stdout: "out\r\n".into(),
        stderr: "warning\n".into(),
        error: Some("failure".into()),
    };
    assert_eq!(
        capture.into_blocks(),
        vec![
            Block::Output("out".into()),
            Block::Notice("warning".into()),
            Block::Error("failure".into())
        ]
    );
    assert!(CapturedOutput::default().into_blocks().is_empty());
}

#[tokio::test]
async fn observations_deliver_notices_and_exit_cleanly_while_sender_and_modal_remain_live() {
    use arbitrate_agent::memory_hook::{ObserveOutcome, ObserveResult};
    use arbitrate_tools::callbacks::ApprovalRequest;
    use arbitrate_tui::{elm::PendingApproval, test_driver::buffer_to_string};

    let agent = Arc::new(Agent {
        requests: mpsc::unbounded_channel().0,
        log: Default::default(),
        writes: None,
    });
    let (_root, signal) = CancelSource::new();
    let (obs_tx, obs_rx) = mpsc::channel(8);
    let mut rt = Runtime::new(
        TuiOptions::new(agent.clone()),
        agent,
        TurnCancelSlot::new(signal.clone()),
    );
    rt.observations = Some(obs_rx);
    let mut channels = LoopChannels::minimal(signal);
    let (appr_tx, appr_rx) = mpsc::channel(4);
    channels.approval_rx = Some(appr_rx);
    let (term_tx, term_rx) = mpsc::channel(8);
    channels.terminal_rx = Some(term_rx);

    obs_tx
        .send(ObserveResult {
            name: "saved-note".into(),
            tagline: "saved tagline".into(),
            outcome: ObserveOutcome::Saved,
        })
        .await
        .unwrap();
    obs_tx
        .send(ObserveResult {
            name: "confirmed-note".into(),
            tagline: "confirmed tagline".into(),
            outcome: ObserveOutcome::Confirmed,
        })
        .await
        .unwrap();
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    appr_tx
        .send(PendingApproval {
            request: ApprovalRequest {
                kind: "bash".into(),
                path: None,
                command: None,
                diff: None,
                summary: "pending".into(),
            },
            reply: reply_tx,
        })
        .await
        .unwrap();
    // Keep obs_tx and appr_tx alive across drive() exit (simulating SessionRuntime::shutdown
    // running only after drive() returns), dropping term_tx only after drive() has consumed
    // both observations and queued the pending approval inside model.ui.modals.
    let close_term = {
        let obs_tx = obs_tx.clone();
        let appr_tx = appr_tx.clone();
        tokio::spawn(async move {
            for _ in 0..200 {
                if obs_tx.capacity() == obs_tx.max_capacity()
                    && appr_tx.capacity() == appr_tx.max_capacity()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(term_tx);
        })
    };

    let mut model = Model::new(Startup {
        interactive: true,
        ..Default::default()
    });
    let mut terminal = InlineTerminal::from_backend(TestBackend::new(80, 12), 1).unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        drive(&mut terminal, &mut model, rt, channels, &mut vec![]),
    )
    .await
    .expect("drive must not deadlock waiting on live observation sender or modal")
    .unwrap();
    close_term.await.unwrap();
    // Pending modal reply sender must have been dropped on shutdown so waiters wake.
    assert!(reply_rx.await.is_err());
    drop(obs_tx);
    drop(appr_tx);

    terminal.shared_backend().with(|backend| {
        let out = format!(
            "{}\n{}",
            buffer_to_string(backend.scrollback()),
            buffer_to_string(backend.buffer())
        );
        assert!(out.contains("saved tagline"), "{out}");
        assert!(out.contains("confirmed-note"), "{out}");
        assert!(out.contains("memory_remember"), "{out}");
    });
}
