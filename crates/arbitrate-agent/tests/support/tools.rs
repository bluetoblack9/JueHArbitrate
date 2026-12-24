#![allow(dead_code)]
use arbitrate_agent::{agent::ToolSession, plan_bridge::PlanBridge};
use arbitrate_tools::{
    askuser, bgjob,
    callbacks::*,
    cancel::CancelSource,
    lspclient,
    permission::{Policy, Preference},
    registry::Registry,
    tools::*,
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Dir(pub PathBuf);
impl Dir {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "agent-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub struct Picker(pub Mutex<VecDeque<&'static str>>);
impl AskUserCallback for Picker {
    fn ask<'a>(&'a self, _: &'a [AskQuestion]) -> AskUserFuture<'a> {
        Box::pin(async move {
            let id = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected question");
            Ok(vec![AskAnswer {
                chosen_ids: if matches!(id, "esc" | "feedback") {
                    vec![]
                } else {
                    vec![id.into()]
                },
                cancelled: id == "esc",
                free_text: if id == "feedback" {
                    "try again".into()
                } else {
                    String::new()
                },
            }])
        })
    }
}
pub struct Fixture {
    pub dir: Dir,
    pub bridge: Arc<PlanBridge>,
    pub deps: BuiltinDependencies,
    pub registry: Registry,
}
impl Fixture {
    pub fn new(answers: &[&'static str]) -> Self {
        let dir = Dir::new();
        let policy = Arc::new(Policy::new(&dir.0, Preference::Ask).unwrap());
        let bridge = PlanBridge::new(policy);
        let ask = Arc::new(askuser::Policy::new(askuser::Mode::Ask));
        ask.set_batch_callback(Some(Arc::new(Picker(Mutex::new(answers.to_vec().into())))));
        let deps = BuiltinDependencies {
            worktrees: None,
            ask_user: ask,
            proposal_sink: bridge.clone(),
            proposal: propose::Options {
                duplicate_checker: Some(bridge.clone()),
                progress_reporter: Some(bridge.clone()),
                ..Default::default()
            },
            plan: bridge.plan.clone(),
            jobs: Arc::new(bgjob::Manager::new()),
            lsp: Arc::new(lspclient::Manager::new(&dir.0)),
            bash: Default::default(),
            skills: Arc::new(arbitrate_state::skill::SkillSet::new()),
            skill_stats: None,
            skill_install: skillinstall::SkillInstallOptions {
                cwd: dir.0.clone(),
                user_skills_dir: dir.0.join("skills"),
                tarball_fetcher: None,
                git_fetcher: None,
            },
            memory: MemoryDependencies {
                project: None,
                clock: Arc::new(|| 0),
                enqueue: None,
            },
            deepseek: None,
        };
        Self {
            dir,
            bridge,
            deps,
            registry: Registry::new(),
        }
    }
    pub async fn build(self) -> (Dir, ToolSession) {
        let (_s, c) = CancelSource::new();
        let tools = assemble_session(
            self.registry,
            self.deps,
            SessionOptions::default(),
            None,
            &c,
        )
        .await
        .unwrap();
        arbitrate_tools::registry::assert_no_tool_streams_and_is_read_only(tools.registry())
            .unwrap();
        (
            self.dir,
            ToolSession {
                tools: Arc::new(tools),
                bridge: self.bridge,
            },
        )
    }
}
pub const PROPOSAL: &str = r#"{"problem":"task","steps":["one","two"]}"#;
pub const START: &str = r#"{"action":"start","index":1}"#;
