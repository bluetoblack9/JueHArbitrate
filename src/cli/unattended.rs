//! Unattended entry points share provider selection, the session ledger and shutdown.
use super::{args::Flags, headless::Notifier};
use arbitrate_agent::{Lane, Notification, autopilot, goal, session::SessionRuntime};
use arbitrate_deepseek::Client;
use arbitrate_tools::{cancel::CancelSignal, worktree::is_git_worktree};
use std::{sync::Arc, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(30 * 60);
const NEED_REPO: &str = "autopilot requires a saved session in a git repo (unavailable with --no-save or outside a git project)";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Goal,
    Autopilot,
}

impl Command {
    pub fn from_flags(flags: &Flags) -> Option<Self> {
        match flags.positional.first()?.as_str() {
            "goal" => Some(Self::Goal),
            "autopilot" => Some(Self::Autopilot),
            _ => None,
        }
    }
}

pub(super) struct Request {
    pub command: Command,
    client: Arc<Client>,
    condition: String,
}

impl Request {
    pub async fn validate(
        flags: &Flags,
        lane: &Lane,
        cancel: &CancelSignal,
    ) -> Result<Option<Self>, String> {
        let Some(command) = Command::from_flags(flags) else {
            return Ok(None);
        };
        let condition = match flags.positional.as_slice() {
            [_, verb, tail @ ..] if verb == "run" => tail.join(" ").trim().to_owned(),
            _ => String::new(),
        };
        if condition.is_empty() {
            return Err(match command {
                Command::Goal => r#"usage: arbitrate goal run "<condition>""#,
                Command::Autopilot => r#"usage: arbitrate autopilot run "<goal>""#,
            }
            .into());
        }
        let Lane::DeepSeek(client) = lane else {
            return Err(match command {
                Command::Goal => {
                    "goal requires a DeepSeek provider — set an API key (arbitrate setup)"
                }
                Command::Autopilot => {
                    "autopilot requires a model provider — set an API key (arbitrate setup)"
                }
            }
            .into());
        };
        if command == Command::Autopilot
            && (flags.no_save
                || !is_git_worktree(&std::env::current_dir().map_err(|e| e.to_string())?, cancel)
                    .await)
        {
            return Err(NEED_REPO.into());
        }
        Ok(Some(Self {
            command,
            condition,
            client: client.clone(),
        }))
    }

    pub async fn run(
        self,
        runtime: &SessionRuntime,
        cancel: &CancelSignal,
        notify: Option<Notifier>,
    ) -> Result<(), String> {
        let model = runtime.agent.model().to_owned();
        let condition = self.condition;
        let notification = match self.command {
            Command::Goal => {
                let driver = goal::Driver::new(
                    goal::AgentWorker::new(&runtime.agent),
                    goal::DeepSeekJudge::new(self.client, model),
                    goal::Caps {
                        timeout: TIMEOUT,
                        ..Default::default()
                    },
                );
                eprintln!("goal: working toward {condition:?} …");
                let report = driver
                    .run(&condition, cancel, |log| {
                        let mark = if log.met { "✓" } else { "…" };
                        eprintln!(
                            "goal: turn {} (tools {}) {mark} {}",
                            log.turn, log.tool_calls, log.reason
                        );
                    })
                    .await;
                let (status, event) = if report.met {
                    ("met", "goal.completed")
                } else {
                    ("stopped", "goal.stopped")
                };
                println!(
                    "goal {status} ({}) — {} turn(s), {} tok",
                    report.stop, report.turns, report.tokens
                );
                if !report.reason.is_empty() {
                    println!("  {}", report.reason);
                }
                Notification {
                    event: event.into(),
                    title: format!("arbitrate goal {status} — {condition}"),
                    body: format!(
                        "{status} ({}) after {} turn(s), {} tok\n{}",
                        report.stop, report.turns, report.tokens, report.reason
                    ),
                }
            }
            Command::Autopilot => {
                let Some(manager) = runtime
                    .subagents
                    .clone()
                    .filter(|_| runtime.is_saving() && runtime.worktrees.is_some())
                else {
                    return Err(NEED_REPO.into());
                };
                let driver = autopilot::Driver::new(
                    autopilot::DeepSeekDecomposer::new(self.client, model.clone()),
                    autopilot::fleet::ManagerFleet::new(manager, model),
                    autopilot::Caps {
                        timeout: TIMEOUT,
                        ..Default::default()
                    },
                );
                #[cfg(windows)]
                eprintln!("autopilot: shell filesystem and network sandbox unavailable on Windows");
                eprintln!("autopilot: planning + fanning out for {condition:?} …");
                let report = driver
                    .run(&condition, cancel)
                    .await
                    .map_err(|e| format!("autopilot: {e}"))?;
                let body = report.body();
                println!("{body}");
                Notification {
                    event: report.event().into(),
                    title: report.title(),
                    body,
                }
            }
        };
        if let Some(notify) = notify {
            let _ = notify(notification).await;
        }
        Ok(())
    }
}
