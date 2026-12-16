#[path = "support/host.rs"]
mod host;
mod support;

use std::fs;

use arbitrate_core::paths::Paths;
use arbitrate_state::session::Store;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use support::{
    TempRoot,
    mock_http::{MockHttp, Recorded, Reply},
};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const DOC: &[u8] = concat!(
    "%PDF-1.4\n",
    "1 0 obj\n",
    "<< /Type /Catalog /Pages 2 0 R >>\n",
    "endobj\n",
    "2 0 obj\n",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>\n",
    "endobj\n",
    "3 0 obj\n",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 144 72] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\n",
    "endobj\n",
    "4 0 obj\n",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\n",
    "endobj\n",
    "5 0 obj\n",
    "<< /Length 47 >>\n",
    "stream\n",
    "BT /F1 12 Tf 12 30 Td (Saved attachment) Tj ET\n",
    "endstream\n",
    "endobj\n",
    "xref\n",
    "0 6\n",
    "0000000000 65535 f \n",
    "0000000009 00000 n \n",
    "0000000058 00000 n \n",
    "0000000115 00000 n \n",
    "0000000240 00000 n \n",
    "0000000310 00000 n \n",
    "trailer\n",
    "<< /Size 6 /Root 1 0 R >>\n",
    "startxref\n",
    "406\n",
    "%%EOF\n",
).as_bytes();
const PURPOSE: &str = "text_recognition";

fn chat() -> Reply {
    Reply::Sse {
        chunks: vec!["data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()],
        delay_ms: 0,
    }
}

fn upload(id: &str, name: &str, pages: u32) -> Reply {
    Reply::Json {
        status: 200,
        body: json!({
            "id": id,
            "object": "file",
            "bytes": DOC.len(),
            "filename": name,
            "purpose": PURPOSE,
            "expires_at": 0,
            "page_count": pages
        })
        .to_string(),
    }
}

fn run(root: &TempRoot, server: &MockHttp, prompt: &str, resume: Option<&str>) -> String {
    let mut args = vec![
        "-provider",
        "deepseek",
        "-p",
        prompt,
        "-json",
        "-no-suggest",
    ];
    if let Some(id) = resume {
        args.extend(["-resume", id]);
    }
    let output = host::command(root, server, &args)
        .env("DEEPSEEK_API_KEY", "fixture")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "agent_end")
        .expect("agent_end")["session_id"]
        .as_str()
        .expect("managed session ID")
        .to_owned()
}

fn expect_upload(request: &Recorded, filename: &str) {
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/files");
    let body = &request.body;
    let purpose = body.find("name=\"purpose\"").unwrap();
    let attachment = body.find(&format!("filename=\"{filename}\"")).unwrap();
    assert!(purpose < attachment);
    assert!(body[purpose..attachment].contains(PURPOSE));
    assert!(
        request
            .raw_body
            .windows(DOC.len())
            .any(|bytes| bytes == DOC)
    );
}

fn first_user_message(request: &Recorded) -> Value {
    assert_eq!(request.path, "/chat/completions");
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["model"], "deepseek-flash");
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap()["content"]
        .clone()
}

fn expect_multimodal(request: &Recorded, file_id: &str) {
    let content = first_user_message(request);
    let parts = content.as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert!(parts[0]["text"].as_str().unwrap().contains("1x1"));
    assert_eq!(
        parts[1],
        json!({"type":"image_url", "image_url":{"url":format!("data:image/png;base64,{PNG}")}})
    );
    assert_eq!(parts[2], json!({"type":"file", "file_id":file_id}));
}

#[test]
fn saved_attachments_rematerialize_after_restart_and_degrade_when_assets_are_missing() {
    let root = TempRoot::new("saved-assets");
    let cwd = root.project_canonical("cwd");
    let paths = Paths::from_root(root.path.join("home"));
    let store = Store::at(root.path.join("sessions")).unwrap();
    let image = STANDARD.decode(PNG).unwrap();
    fs::write(cwd.join("figure.png"), &image).unwrap();
    fs::write(cwd.join("notes.pdf"), DOC).unwrap();

    let first = MockHttp::start(vec![upload("file-initial", "notes.pdf", 3), chat()]);
    let id = run(&root, &first, "compare @figure.png and @notes.pdf", None);
    {
        let requests = first.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        expect_upload(&requests[0], "notes.pdf");
        expect_multimodal(&requests[1], "file-initial");
        assert!(requests[1].body.contains("3 pages"));
    }

    let mut writer = store.open_for_resume(&id).unwrap().writer;
    let session = writer.session();
    assert_eq!(session.turns, 1);
    assert_eq!(session.committed_message_count, 2);
    assert!((session.cumulative_cost_usd - 0.000_675).abs() < 1e-14);
    let saved_user = &session.messages[0];
    let image_name = saved_user.images[0].asset.clone();
    assert!(image_name.ends_with(".png"));
    assert!(saved_user.images[0].url.is_empty());
    let document_name = saved_user.files[0].asset.clone();
    assert!(document_name.ends_with(".pdf"));
    assert_eq!(saved_user.files[0].file_id, "file-initial");
    assert_eq!(saved_user.files[0].purpose, PURPOSE);
    let assets = paths.project_assets(&cwd);
    assert_eq!(fs::read(assets.join(&image_name)).unwrap(), image);
    assert_eq!(fs::read(assets.join(&document_name)).unwrap(), DOC);
    // Move expiry into the past without sleeping or changing the process clock.
    let mut history = session.messages.clone();
    history[0].files[0].expires_at = 1;
    writer.replace_committed_messages(history).unwrap();
    writer.save_atomic().unwrap();
    let ledger = writer.path().to_owned();
    drop(writer);
    assert!(!fs::read_to_string(ledger).unwrap().contains(PNG));
    fs::remove_file(cwd.join("figure.png")).unwrap();
    fs::remove_file(cwd.join("notes.pdf")).unwrap();

    let restart = MockHttp::start(vec![upload("file-renewed", &document_name, 3), chat()]);
    assert_eq!(run(&root, &restart, "look again", Some(&id)), id);
    {
        let requests = restart.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        expect_upload(&requests[0], &document_name);
        expect_multimodal(&requests[1], "file-renewed");
    }
    let resumed = store.load(&id).unwrap().session;
    assert_eq!(resumed.turns, 2);
    assert_eq!(resumed.messages[0].files[0].file_id, "file-initial");
    assert_eq!(resumed.messages[0].files[0].expires_at, 1);

    fs::remove_file(assets.join(&image_name)).unwrap();
    fs::remove_file(assets.join(&document_name)).unwrap();
    let missing = MockHttp::start(vec![chat()]);
    assert_eq!(run(&root, &missing, "check once more", Some(&id)), id);
    let requests = missing.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let message = first_user_message(&requests[0]);
    let text = message
        .as_str()
        .expect("missing attachments must downgrade to text");
    assert!(text.contains(&format!("[image: {image_name} — 本地资产缺失")));
    assert!(text.contains(&format!("[file: {document_name} — 附件不可用")));
    let final_session = store.load(&id).unwrap().session;
    assert_eq!(final_session.turns, 3);
    assert_eq!(final_session.messages[0].images[0].asset, image_name);
    assert_eq!(final_session.messages[0].files[0].asset, document_name);
}
