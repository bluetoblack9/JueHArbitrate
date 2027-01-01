//! Project-scoped SSE fanout over the committed lifecycle index.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, Weak},
    time::Duration,
};

use arbitrate_state::subagents::Follower;
use serde::Serialize;
use tokio::{
    sync::{broadcast, oneshot, watch},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval_at},
};

use super::web_subagents::PanelRow;

const QUEUE_CAPACITY: usize = 256;
const POLL_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Topics {
    state: Arc<Mutex<State>>,
    shutdown: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    groups: HashMap<PathBuf, Group>,
    tasks: JoinSet<()>,
    closed: bool,
    next_id: u64,
}

struct Group {
    sender: broadcast::Sender<String>,
    ready: watch::Receiver<bool>,
    subscribers: HashSet<u64>,
    // Dropping the group wakes its worker, even if it has not entered the poll loop.
    _stop: oneshot::Sender<()>,
}

impl Topics {
    #[cfg(test)]
    pub(super) fn group_and_worker_counts(&self) -> (usize, usize) {
        let mut state = self.state();
        while let Some(result) = state.tasks.try_join_next() {
            result.unwrap();
        }
        (state.groups.len(), state.tasks.len())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) async fn subscribe(&self, index: PathBuf) -> Subscription {
        let Some((subscription, mut ready)) = self.register(index) else {
            return Subscription {
                state: Weak::new(),
                receiver: None,
            };
        };
        // The subscription already owns its cleanup here, including if this future is dropped
        // before the initial fold finishes.
        let _ = ready.wait_for(|ready| *ready).await;
        subscription
    }

    fn register(&self, index: PathBuf) -> Option<(Subscription, watch::Receiver<bool>)> {
        let mut state = self.state();
        if state.closed {
            return None;
        }
        while state.tasks.try_join_next().is_some() {}
        let id = state.next_id;
        state.next_id += 1;
        let State { groups, tasks, .. } = &mut *state;
        let group = groups.entry(index.clone()).or_insert_with(|| {
            let (sender, _) = broadcast::channel(QUEUE_CAPACITY);
            let (ready_tx, ready) = watch::channel(false);
            let (stop, stopped) = oneshot::channel();
            tasks.spawn(follow(index.clone(), sender.clone(), ready_tx, stopped));
            Group {
                sender,
                ready,
                subscribers: HashSet::new(),
                _stop: stop,
            }
        });
        group.subscribers.insert(id);
        Some((
            Subscription {
                state: Arc::downgrade(&self.state),
                receiver: Some((index, id, group.sender.subscribe())),
            },
            group.ready.clone(),
        ))
    }

    pub(super) async fn shutdown(&self) {
        let _shutdown = self.shutdown.lock().await;
        let mut tasks = {
            let mut state = self.state();
            state.closed = true;
            state.groups.clear();
            std::mem::take(&mut state.tasks)
        };
        while tasks.join_next().await.is_some() {}
    }
}

pub(super) struct Subscription {
    state: Weak<Mutex<State>>,
    receiver: Option<(PathBuf, u64, broadcast::Receiver<String>)>,
}

impl Subscription {
    pub(super) async fn recv(&mut self) -> Option<String> {
        let (_, _, receiver) = self.receiver.as_mut()?;
        loop {
            match receiver.recv().await {
                Ok(message) => return Some(message),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let (Some(state), Some((index, id, _))) = (self.state.upgrade(), self.receiver.as_ref())
        else {
            return;
        };
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(group) = state.groups.get_mut(index) {
            group.subscribers.remove(id);
            if group.subscribers.is_empty() {
                state.groups.remove(index);
            }
        }
    }
}

#[derive(Serialize)]
struct Push<'a> {
    topic: &'static str,
    event: &'a str,
    sub: PanelRow<'a>,
}

async fn follow(
    index: PathBuf,
    sender: broadcast::Sender<String>,
    ready: watch::Sender<bool>,
    mut stopped: oneshot::Receiver<()>,
) {
    let Ok(mut follower) = tokio::task::spawn_blocking(move || Follower::new(index)).await else {
        return;
    };
    let mut ticks = interval_at(Instant::now() + POLL_INTERVAL, POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ready.send_replace(true);
    loop {
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            _ = ticks.tick() => {}
        }

        // Finish any in-flight filesystem read before dropping the worker.
        let Ok((next_follower, pushes)) = tokio::task::spawn_blocking(move || {
            let pushes = follower.poll();
            (follower, pushes)
        })
        .await
        else {
            break;
        };
        follower = next_follower;
        for push in pushes {
            if let Ok(sub) = PanelRow::from_row(&push.subagent)
                && let Ok(json) = serde_json::to_string(&Push {
                    topic: "subagents",
                    event: &push.event,
                    sub,
                })
            {
                let _ = sender.send(json);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    struct IndexDir(PathBuf);

    impl IndexDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-web-topic-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn index(&self) -> PathBuf {
            self.0.join("subagents.jsonl")
        }

        fn append(&self, bytes: impl AsRef<[u8]>) {
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(self.index())
                .unwrap()
                .write_all(bytes.as_ref())
                .unwrap();
        }
    }

    impl Drop for IndexDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn child(id: usize) -> String {
        format!("20270101-010101-{id:016x}")
    }
    fn started_line(id: usize) -> String {
        serde_json::to_string(&arbitrate_state::subagents::Event::started(
            child(id),
            0,
            child(999),
            0,
            "explore".into(),
            "test".into(),
            None,
        ))
        .unwrap()
    }

    async fn next_id(sub: &mut Subscription) -> String {
        let body = tokio::time::timeout(Duration::from_secs(8), sub.recv())
            .await
            .unwrap()
            .unwrap();
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["event"], "started");
        json["sub"]["sub_sid"].as_str().unwrap().to_owned()
    }

    #[tokio::test]
    async fn oldest_frame_is_evicted_for_the_slow_subscriber() {
        let dir = IndexDir::new();
        let topics = Topics::default();
        let (mut slow, mut active) =
            tokio::join!(topics.subscribe(dir.index()), topics.subscribe(dir.index()));
        assert_eq!(topics.state().tasks.len(), 1);
        let mut lines = String::new();
        for id in 0..256 {
            lines.push_str(&started_line(id));
            lines.push('\n');
        }
        dir.append(lines);
        for id in 0..256 {
            assert_eq!(next_id(&mut active).await, child(id));
        }
        dir.append(format!("{}\n", started_line(256)));
        assert_eq!(next_id(&mut active).await, child(256));
        for id in 1..=256 {
            assert_eq!(next_id(&mut slow).await, child(id));
        }
        drop((slow, active));
        assert!(topics.state().groups.is_empty());
        topics.shutdown().await;
        assert!(topics.state().tasks.is_empty());
    }

    #[tokio::test]
    async fn last_disconnect_reanchors_and_shutdown_closes_the_new_subscription() {
        let dir = IndexDir::new();
        dir.append(format!("{}\n", started_line(0)));
        let topics = Topics::default();
        let first = topics.subscribe(dir.index()).await;
        let mut second = topics.subscribe(dir.index()).await;
        drop(first);
        dir.append(format!("{}\n", started_line(1)));
        assert_eq!(next_id(&mut second).await, child(1));
        drop(second);

        dir.append(format!("bad line\n{}", started_line(2)));
        let mut fresh = topics.subscribe(dir.index()).await;
        dir.append(b"\n");
        assert_eq!(next_id(&mut fresh).await, child(2));
        topics.shutdown().await;
        assert!(fresh.recv().await.is_none());
        assert!(topics.state().groups.is_empty());
        assert!(topics.state().tasks.is_empty());

        let mut closed = topics.subscribe(dir.index()).await;
        assert!(closed.recv().await.is_none());
    }
}
