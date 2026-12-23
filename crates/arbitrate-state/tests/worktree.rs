use arbitrate_state::worktree::{Lease, Record};
use std::fs;

#[test]
fn worktree_record_requires_lease_and_supported_version() {
    let root = std::env::temp_dir().join(format!("wt-record-{}", std::process::id()));
    let id = "20261222-010203-fefe00";
    assert!(Lease::acquire(&root, "../outside", false).is_err());
    let guard = Lease::acquire(&root, id, true).unwrap().unwrap();
    assert!(Lease::acquire(&root, id, false).unwrap().is_none());
    let record = Record {
        schema_version: 1,
        id: id.to_owned(),
        project: root.clone(),
        common: root.join(".git"),
        branch: "custom".into(),
        automatic: false,
        base: "a".repeat(40),
        pinned: true,
        exiting: false,
    };
    guard.save(&record).unwrap();
    assert_eq!(guard.load().unwrap(), record);
    drop(guard);
    let guard = Lease::acquire(&root, id, false).unwrap().unwrap();
    let path = root.join(format!("{id}.json"));
    let mut json = serde_json::to_value(record).unwrap();
    json["schema_version"] = 2.into();
    fs::write(&path, json.to_string()).unwrap();
    assert!(guard.load().is_err());
    fs::write(&path, "{").unwrap();
    assert!(guard.load().is_err());
    guard.remove().unwrap();
    drop(guard);
    assert!(root.join(format!("{id}.lock")).is_file());
    assert!(!path.exists());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn shared_rescue_locks_exclude_gc() {
    let root = std::env::temp_dir().join(format!("wt-lock-{}", std::process::id()));
    let shared = Lease::rescue(&root, "aaaa", true).unwrap().unwrap();
    let shared2 = Lease::rescue(&root, "aaaa", true).unwrap().unwrap();
    assert!(Lease::rescue(&root, "aaaa", false).unwrap().is_none());
    drop((shared, shared2));
    assert!(Lease::rescue(&root, "aaaa", false).unwrap().is_some());
    fs::remove_dir_all(root).unwrap();
}
