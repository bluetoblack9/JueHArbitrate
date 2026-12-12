use std::fs;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use arbitrate_tools::cancel::ExecContext;
use arbitrate_tools::fsobserve::Store;
use arbitrate_tools::permission::{Policy, Preference, Workflow};
use arbitrate_tools::registry::Registry;
use arbitrate_tools::tools::{edit::EditFile, read::ReadFile, write::WriteFile};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-tool-writes-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(arbitrate_core::paths::canonical_project_root(&path).unwrap())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn full_read_enables_overwrite_and_success_updates_observation() {
    let dir = Fixture::new();
    let path = dir.0.join("file");
    fs::write(&path, "alpha\nbravo\ncharlie\n").unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(&dir.0, Preference::Deny).unwrap()));
    let store = Arc::new(Store::new());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(ReadFile::new(store.clone(), 10, 32_768)))
        .unwrap();
    registry
        .register(Arc::new(WriteFile::new(store, None)))
        .unwrap();
    registry
        .dispatch(&ctx, "read", r#"{"path":"file","offset":2}"#)
        .await
        .unwrap();
    let overwrite = r#"{"path":"file","content":"replacement"}"#;
    assert!(registry.dispatch(&ctx, "write", overwrite).await.is_err());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "alpha\nbravo\ncharlie\n"
    );
    registry
        .dispatch(&ctx, "read", r#"{"path":"file"}"#)
        .await
        .unwrap();
    registry.dispatch(&ctx, "write", overwrite).await.unwrap();
    registry
        .dispatch(&ctx, "write", r#"{"path":"file","content":""}"#)
        .await
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"");
}

#[tokio::test]
async fn edit_uses_exact_current_bytes_and_can_seed_write() {
    let dir = Fixture::new();
    let path = dir.0.join("file");
    fs::write(&path, "alpha\r\nbravo\r\ncharlie\r\n").unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(&dir.0, Preference::Deny).unwrap()));
    let store = Arc::new(Store::new());
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EditFile::new(store.clone(), None)))
        .unwrap();
    registry
        .register(Arc::new(WriteFile::new(store, None)))
        .unwrap();
    let result = registry
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"file","old_string":"alpha\nbravo","new_string":"A\nB"}"#,
        )
        .await
        .unwrap();
    assert!(result.contains("+A"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "A\r\nB\r\ncharlie\r\n");
    registry
        .dispatch(&ctx, "write", r#"{"path":"file","content":"new"}"#)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "new");
}

#[tokio::test]
async fn edit_nfc_and_diff_budget_follow_previewed_bytes() {
    let dir = Fixture::new();
    let ctx = ExecContext::new(Arc::new(Policy::new(&dir.0, Preference::Deny).unwrap()));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EditFile::new(Arc::new(Store::new()), None)))
        .unwrap();
    let nfc = dir.0.join("unicode");
    fs::write(&nfc, "Cafe\u{301}\n").unwrap();
    let reply = registry
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"unicode","old_string":"Café","new_string":"Thé"}"#,
        )
        .await
        .unwrap();
    assert!(reply.contains("rewritten in NFC"));
    assert_eq!(fs::read_to_string(nfc).unwrap(), "Thé\n");
    let large = dir.0.join("many-lines");
    let content = "initial\n".to_owned() + &"line\n".repeat(1000);
    fs::write(&large, &content).unwrap();
    let result = registry
        .dispatch(
            &ctx,
            "edit",
            r#"{"path":"many-lines","old_string":"initial","new_string":"changed"}"#,
        )
        .await
        .unwrap_err();
    assert!(result.to_string().contains("diff exceeds the edit budget"));
    assert_eq!(fs::read_to_string(large).unwrap(), content);
}

#[tokio::test]
async fn edit_does_not_expose_outside_preview_in_ask_mode() {
    let dir = Fixture::new();
    let outside = Fixture::new();
    let path = outside.0.join("data.txt");
    fs::write(&path, "private outside data").unwrap();
    let ctx = ExecContext::new(Arc::new(Policy::new(&dir.0, Preference::Ask).unwrap()));
    ctx.policy().set_workflow(Workflow::PlanExecute);
    ctx.policy().set_pre_approved(true);
    let raw = serde_json::json!({"path":path,"old_string":"private","new_string":"public"});
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EditFile::new(Arc::new(Store::new()), None)))
        .unwrap();
    let denied = registry
        .dispatch(&ctx, "edit", &raw.to_string())
        .await
        .unwrap_err();
    assert!(denied.is_denied());
    assert!(!denied.to_string().contains("private outside data"));
    assert_eq!(fs::read_to_string(path).unwrap(), "private outside data");
}
