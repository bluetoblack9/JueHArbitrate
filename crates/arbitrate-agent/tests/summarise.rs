#[path = "support/http.rs"]
mod http;
mod support;
use arbitrate_agent::Agent;
use arbitrate_core::types::{FilePart, ImagePart};
use arbitrate_tools::cancel::CancelSource;
use http::*;
use std::sync::{Arc, Mutex};
use support::*;
#[tokio::test]
async fn text_only_summary_preserves_history() {
    let server=MockHttp::start(vec![Reply::Json{status:200,body:r#"{"choices":[{"message":{"role":"assistant","content":"brief"}}],"usage":{"total_tokens":22}}"#.into()},Reply::Json{status:200,body:r#"{"choices":[],"usage":{"total_tokens":31}}"#.into()}]);
    let mut input = msg("user", "data");
    input.images.push(ImagePart::default());
    input.files.push(FilePart::default());
    let mut cfg = deep(&server);
    cfg.effort = "max".into();
    let a = Agent::new(cfg, vec![input.clone()]);
    let (_, cancel) = CancelSource::new();
    let (text, u) = a.summarise(&cancel).await.unwrap();
    assert_eq!(text, "brief");
    assert_eq!(u.total_tokens, 22);
    let req = body(&server, 0);
    assert_eq!(req["max_tokens"], 65536);
    assert!(req.get("tools").is_none());
    assert_eq!(req["messages"][0]["content"], "data");
    assert!(
        req["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("400 words")
    );
    let e = a.summarise(&cancel).await.unwrap_err();
    assert_eq!(e.usage.total_tokens, 31);
    assert_eq!(a.messages(), [input]);
}
#[tokio::test]
async fn generic_summary_reads_current_session_and_cap() {
    let script = Script::new(vec![answer("first"), answer("summary")]);
    let id = Arc::new(Mutex::new("original".to_string()));
    let read = id.clone();
    let mut cfg = script.config();
    cfg.session_id = Some(Arc::new(move || read.lock().unwrap().clone()));
    cfg.effort = "max".into();
    let a = Agent::new(cfg, vec![]);
    run(&a, "start").await;
    *id.lock().unwrap() = "current".into();
    let (source, cancel) = CancelSource::new();
    let (t, u) = a.summarise(&cancel).await.unwrap();
    assert_eq!(t, "summary");
    assert_eq!(u.prompt_cache_hit_tokens, 5);
    source.cancel();
    assert!(a.summarise(&cancel).await.is_err());
    let req = script.requests.lock().unwrap();
    assert_eq!(req.len(), 2);
    assert_eq!(req[0].session_id, "original");
    assert_eq!(req[1].session_id, "current");
    assert_eq!(req[1].max_tokens, 16384);
    assert!(req[1].tools.is_empty());
}
