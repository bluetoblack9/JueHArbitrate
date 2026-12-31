use arbitrate_agent::dream::{DreamInput, DreamSession, Dreamer, load_projects, maintain_soul};
use arbitrate_core::paths::Paths;
use arbitrate_state::{atomic::unix_now_secs, session::Store, soul::format_l_candidates_markdown};
use arbitrate_tools::cancel::CancelSignal;
use std::sync::Arc;

fn recent_sessions() -> Vec<DreamSession> {
    let Ok(store) = Store::resolve() else {
        return vec![];
    };
    let Ok((heads, _)) = store.list() else {
        return vec![];
    };
    heads
        .into_iter()
        .take(30)
        .filter_map(|head| {
            let mut s = store.load(&head.id).ok()?.session;
            let tail = s.messages.split_off(s.messages.len().saturating_sub(10));
            Some(DreamSession {
                id: s.id,
                messages: tail,
            })
        })
        .collect()
}

pub(super) async fn run(
    paths: &Paths,
    client: Arc<arbitrate_deepseek::Client>,
    write: bool,
    cancel: &CancelSignal,
) -> Result<(), String> {
    let mut projects = load_projects(paths).map_err(|e| format!("dream: list projects: {e}"))?;
    if projects.is_empty() {
        eprintln!(
            "dream: no project memory found in {}",
            paths.projects().display()
        );
        return Ok(());
    }
    let sessions = recent_sessions();
    projects.retain(|p| !p.entries.is_empty());
    if projects.is_empty() {
        eprintln!("dream: all projects are empty — distill some entries first via /distill");
        return Ok(());
    }
    eprintln!(
        "dream: scanning {} project(s), {} recent session(s) → calling V4.1-Flash thinking …",
        projects.len(),
        sessions.len()
    );
    let candidates = Dreamer::new(client)
        .dream(&DreamInput { projects, sessions }, cancel)
        .await
        .map_err(|e| format!("dream: {e}"))?;
    if candidates.is_empty() {
        println!("dream: no cross-project user traits met the ≥2-source threshold");
        return Ok(());
    }
    println!(
        "\ndream: {} L-pending candidate(s):\n\n{}",
        candidates.len(),
        format_l_candidates_markdown(&candidates)
    );
    if !write {
        println!("\nPreview only. Run arbitrate -dream -dream-write to save.");
    } else if let Some(saved) = maintain_soul(paths, &candidates, unix_now_secs(), cancel)
        .map_err(|e| format!("dream: {e}"))?
    {
        println!(
            "dream: wrote {} candidate(s) to {}",
            candidates.len(),
            saved.path.display()
        );
        if saved.promoted > 0 {
            println!("dream: promoted {} to Stable", saved.promoted);
        }
    }
    Ok(())
}
