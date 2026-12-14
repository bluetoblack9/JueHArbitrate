mod support;
use arbitrate_agent::Agent;
use arbitrate_core::types::{FilePart, ImagePart};
use support::*;
#[tokio::test]
async fn generic_translation_keeps_attachments_in_history() {
    let s = Script::new(vec![answer("yes")]);
    let mut user = msg("user", "资料");
    user.files.push(FilePart::default());
    user.images = vec![ImagePart::default(); 2];
    let a = Agent::new(s.config(), vec![user.clone()]);
    run(&a, "read").await;
    let requests = s.requests.lock().unwrap();
    assert_eq!(
        requests[0].messages[0].content,
        "资料\n\n[image: 2 张图片未透传 — 当前 provider 不支持图片输入]\n\n[file: 1 个文档未透传 — 当前 provider 不支持文件输入]"
    );
    assert_eq!(a.messages()[0], user);
    assert_eq!(requests[0].max_tokens, 16384);
}
