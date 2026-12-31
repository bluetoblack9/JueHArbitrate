use arbitrate_surfaces::controlplane::{
    BINDINGS_SCHEMA_VERSION, Binding, BindingStore, BindingStoreError, ConvID,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("cp-bindings-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn binding(conv: &str, project: &str) -> Binding {
    Binding {
        conv_id: ConvID::parse(conv).unwrap(),
        project_path: project.to_owned(),
        session_id: String::new(),
        yolo: false,
        updated_at: 0,
    }
}

// Mirrors upstream TestBindingStore_MissingFileIsEmpty & TestBindingStore_ServeDirCreatedLazily.
#[test]
fn missing_file_is_empty_and_dir_created_lazily() {
    let dir = TempDir::new("missing");
    let serve_dir = dir.path().join("nested").join("serve");
    let store_path = serve_dir.join("bindings.json");
    let store = BindingStore::open_at(&store_path);
    assert_eq!(store.path(), store_path.as_path());

    assert!(store.list().unwrap().is_empty());
    let c = ConvID::new("feishu", "c1").unwrap();
    assert!(matches!(store.get(&c), Err(BindingStoreError::NotFound(_))));
    assert!(
        !serve_dir.exists(),
        "reads on missing store must not create serve directory"
    );

    store.put(binding("feishu:c1", "/proj/a")).unwrap();
    assert!(serve_dir.is_dir());
    assert!(store_path.is_file());
}

// Mirrors upstream TestBindingStore_RoundTrip.
#[test]
fn round_trip_sorted_and_reopen_with_yolo_and_session() {
    let dir = TempDir::new("roundtrip");
    let path = dir.path().join("bindings.json");
    let store = BindingStore::open_at(&path).with_clock(Arc::new(|| 1_750_000_000));

    let mut b_yolo = binding("web:z", "/proj/z");
    b_yolo.yolo = true;
    b_yolo.session_id = "sess-z".into();
    store.put(b_yolo).unwrap();

    let b_plain = binding("feishu:a", "/proj/a");
    store.put(b_plain).unwrap();

    // Verify raw JSON conforms strictly to docs/m2-state-schema.md §13.
    let raw = fs::read_to_string(&path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        v["schema_version"],
        serde_json::json!(BINDINGS_SCHEMA_VERSION)
    );
    let arr = v["bindings"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    // Lexicographical sort by conv_id: feishu:a before web:z.
    assert_eq!(arr[0]["conv_id"], "feishu:a");
    assert_eq!(arr[0]["project_abs_path"], "/proj/a");
    assert_eq!(arr[0]["updated_at"], 1_750_000_000);
    assert!(
        arr[0].get("session_id").is_none(),
        "empty session_id omitted"
    );
    assert!(arr[0].get("yolo").is_none(), "false yolo omitted");

    assert_eq!(arr[1]["conv_id"], "web:z");
    assert_eq!(arr[1]["session_id"], "sess-z");
    assert_eq!(arr[1]["yolo"], true);

    // Reopen fresh store instance and verify persistence.
    let reopened = BindingStore::open_at(&path);
    let listed = reopened.list().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].conv_id.as_str(), "feishu:a");
    assert!(!listed[0].yolo);
    assert_eq!(listed[1].conv_id.as_str(), "web:z");
    assert!(listed[1].yolo);
    assert_eq!(listed[1].session_id, "sess-z");
    assert_eq!(reopened.get(&listed[1].conv_id).unwrap(), listed[1]);
}

// Mirrors upstream TestBindingStore_PutUpsertsAndStamps.
#[test]
fn put_upserts_clears_session_and_stamps_clock() {
    let dir = TempDir::new("upsert");
    let now = Arc::new(AtomicI64::new(1_700_000_010));
    let clock_now = Arc::clone(&now);
    let store = BindingStore::open_at(dir.path().join("bindings.json"))
        .with_clock(Arc::new(move || clock_now.load(Ordering::SeqCst)));

    let mut first = binding("feishu:c1", "/proj/a");
    first.session_id = "S1".into();
    first.yolo = true;
    store.put(first).unwrap();

    now.store(1_700_000_099, Ordering::SeqCst);
    let second = binding("feishu:c1", "/proj/b");
    store.put(second).unwrap();

    let got = store.get(&ConvID::new("feishu", "c1").unwrap()).unwrap();
    assert_eq!(got.project_path, "/proj/b");
    assert_eq!(got.session_id, "");
    assert!(!got.yolo);
    assert_eq!(got.updated_at, 1_700_000_099);
    assert_eq!(store.list().unwrap().len(), 1);
}

// Mirrors upstream TestBindingStore_PutValidation.
#[test]
fn put_rejects_empty_project_path() {
    let dir = TempDir::new("validate");
    let path = dir.path().join("bindings.json");
    let store = BindingStore::open_at(&path);
    let err = store.put(binding("feishu:c1", "")).unwrap_err();
    assert!(matches!(err, BindingStoreError::InvalidInput(_)));
    assert!(!path.exists(), "invalid put must not touch disk");
}

// Mirrors upstream TestBindingStore_Delete.
#[test]
fn delete_existing_and_missing() {
    let dir = TempDir::new("delete");
    let path = dir.path().join("bindings.json");
    let store = BindingStore::open_at(&path);
    let c1 = ConvID::new("feishu", "c1").unwrap();
    let c2 = ConvID::new("feishu", "c2").unwrap();

    // Missing file → NotFound without writing disk.
    assert!(matches!(
        store.delete(&c1),
        Err(BindingStoreError::NotFound(_))
    ));
    assert!(!path.exists());

    store.put(binding("feishu:c1", "/proj/1")).unwrap();
    store.put(binding("feishu:c2", "/proj/2")).unwrap();

    store.delete(&c1).unwrap();
    assert!(matches!(
        store.get(&c1),
        Err(BindingStoreError::NotFound(_))
    ));
    assert_eq!(store.list().unwrap().len(), 1);

    // Deleting missing key on existing file → NotFound.
    assert!(matches!(
        store.delete(&c1),
        Err(BindingStoreError::NotFound(_))
    ));

    // Deleting last entry writes a valid empty §13 envelope.
    store.delete(&c2).unwrap();
    assert!(store.list().unwrap().is_empty());
    let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["bindings"], serde_json::json!([]));
}

// Mirrors upstream TestBindingStore_ConcurrentPuts.
#[test]
fn concurrent_puts_preserve_all_entries_atomically() {
    let dir = TempDir::new("concurrent");
    let path = dir.path().join("bindings.json");
    let store = Arc::new(BindingStore::open_at(&path));

    let mut handles = Vec::new();
    for i in 0..12 {
        let s = Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            let conv = format!("feishu:c{i:02}");
            let proj = format!("/proj/{i}");
            s.put(binding(&conv, &proj)).unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let list = store.list().unwrap();
    assert_eq!(list.len(), 12);
    for (idx, item) in list.iter().enumerate() {
        assert_eq!(item.conv_id.as_str(), format!("feishu:c{idx:02}"));
    }

    // No lingering .tmp files.
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");
}

// Mirrors upstream TestBindingStore_FilePermissionsAndNoTmp.
#[test]
fn file_permissions_and_no_tmp_leftovers() {
    let dir = TempDir::new("perms");
    let serve_dir = dir.path().join("serve");
    let path = serve_dir.join("bindings.json");
    let store = BindingStore::open_at(&path);
    store.put(binding("feishu:c1", "/proj/a")).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(&serve_dir).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "serve dir mode = {dir_mode:#o}");
        assert_eq!(file_mode, 0o600, "bindings.json mode = {file_mode:#o}");
    }

    let entries: Vec<String> = fs::read_dir(&serve_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["bindings.json"]);
}

// Mirrors upstream corruption anchors under Rust §13 / D09 hard-error contract:
// - TestBindingStore_CorruptFileRebuilds -> hard error, never overwrites
// - TestBindingStore_EmptyFileTolerated -> hard error, never overwrites
// - TestBindingStore_MalformedEntrySkipped -> hard error, never overwrites
// - TestBindingStore_DuplicateLastWins -> hard error, never overwrites
// Plus schema_version missing / 0 / 2 and empty project_abs_path.
#[test]
fn corrupt_and_unsupported_schema_files_fail_loud_without_overwriting() {
    let cases: &[(&str, &str)] = &[
        ("corrupt_json", "{not valid json"),
        ("empty_file", ""),
        (
            "bare_legacy_array",
            r#"[{"conv_id":"feishu:c1","project_abs_path":"/proj/a","updated_at":1700000000}]"#,
        ),
        (
            "missing_schema_version",
            r#"{"bindings":[{"conv_id":"feishu:c1","project_abs_path":"/proj/a","updated_at":1700000000}]}"#,
        ),
        (
            "schema_version_zero",
            r#"{"schema_version":0,"bindings":[]}"#,
        ),
        (
            "schema_version_two",
            r#"{"schema_version":2,"bindings":[]}"#,
        ),
        (
            "malformed_entry_bad_conv_id",
            r#"{"schema_version":1,"bindings":[{"conv_id":"no-colon","project_abs_path":"/proj/a","updated_at":1700000000}]}"#,
        ),
        (
            "malformed_entry_rfc3339_timestamp",
            r#"{"schema_version":1,"bindings":[{"conv_id":"feishu:c1","project_abs_path":"/proj/a","updated_at":"2026-01-01T00:00:00Z"}]}"#,
        ),
        (
            "empty_project_abs_path",
            r#"{"schema_version":1,"bindings":[{"conv_id":"feishu:c1","project_abs_path":"","updated_at":1700000000}]}"#,
        ),
        (
            "duplicate_conv_id",
            r#"{"schema_version":1,"bindings":[{"conv_id":"feishu:c1","project_abs_path":"/proj/a","updated_at":1},{"conv_id":"feishu:c1","project_abs_path":"/proj/b","updated_at":2}]}"#,
        ),
    ];

    let c1 = ConvID::new("feishu", "c1").unwrap();
    for (name, payload) in cases {
        let dir = TempDir::new(name);
        let path = dir.path().join("bindings.json");
        fs::write(&path, payload).unwrap();
        let store = BindingStore::open_at(&path);

        assert!(
            matches!(store.get(&c1), Err(BindingStoreError::Corrupt { .. })),
            "{name}: get should return Corrupt"
        );
        assert!(
            matches!(store.list(), Err(BindingStoreError::Corrupt { .. })),
            "{name}: list should return Corrupt"
        );
        assert!(
            matches!(
                store.put(binding("feishu:c2", "/proj/new")),
                Err(BindingStoreError::Corrupt { .. })
            ),
            "{name}: put should return Corrupt"
        );
        assert!(
            matches!(store.delete(&c1), Err(BindingStoreError::Corrupt { .. })),
            "{name}: delete should return Corrupt"
        );

        // D09: original disk bytes must remain untouched.
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            *payload,
            "{name}: corrupt file must never be overwritten"
        );
    }
}

// Mirrors upstream TestOpenBindingStore_ResolvesUnderServeDir (zero unsafe set_var).
#[test]
fn open_resolves_seek_home_and_ignores_legacy_seek_dir() {
    if std::env::var_os("CP_BINDINGS_OPEN_CHILD").is_some() {
        let mode = std::env::var("CP_BINDINGS_OPEN_CHILD").unwrap();
        let store = BindingStore::open().expect("open default binding store");
        let expected = PathBuf::from(std::env::var("CP_BINDINGS_EXPECT_PATH").unwrap());
        assert_eq!(store.path(), expected.as_path());
        assert!(
            !expected.parent().unwrap().exists(),
            "open() must stay lazy before writes"
        );
        if mode == "default_home" {
            // Seeded legacy ~/.seek/serve/bindings.json must be completely ignored.
            assert!(store.list().unwrap().is_empty());
        }
        store.put(binding("feishu:open", "/proj/open")).unwrap();
        assert!(expected.is_file());
        return;
    }

    let exe = std::env::current_exe().unwrap();

    // Case 1: explicit SEEK_HOME override.
    let seek_home = TempDir::new("seek-home");
    let expect_override = seek_home.path().join("serve").join("bindings.json");
    let out1 = Command::new(&exe)
        .args([
            "--exact",
            "open_resolves_seek_home_and_ignores_legacy_seek_dir",
            "--nocapture",
        ])
        .env("CP_BINDINGS_OPEN_CHILD", "seek_home")
        .env("CP_BINDINGS_EXPECT_PATH", &expect_override)
        .env("SEEK_HOME", seek_home.path())
        .output()
        .unwrap();
    assert!(
        out1.status.success(),
        "SEEK_HOME child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
    assert!(expect_override.is_file());

    // Case 2: unset SEEK_HOME uses ~/.arbitrate/serve/bindings.json and never reads ~/.seek.
    let fake_home = TempDir::new("default-home");
    let legacy_dir = fake_home.path().join(".seek").join("serve");
    fs::create_dir_all(&legacy_dir).unwrap();
    let legacy_file = legacy_dir.join("bindings.json");
    let legacy_bytes = r#"{"schema_version":1,"bindings":[{"conv_id":"feishu:legacy","project_abs_path":"/legacy","updated_at":1}]}"#;
    fs::write(&legacy_file, legacy_bytes).unwrap();

    let expect_default = fake_home
        .path()
        .join(".arbitrate")
        .join("serve")
        .join("bindings.json");
    let out2 = Command::new(&exe)
        .args([
            "--exact",
            "open_resolves_seek_home_and_ignores_legacy_seek_dir",
            "--nocapture",
        ])
        .env_remove("SEEK_HOME")
        .env("HOME", fake_home.path())
        .env("USERPROFILE", fake_home.path())
        .env("CP_BINDINGS_OPEN_CHILD", "default_home")
        .env("CP_BINDINGS_EXPECT_PATH", &expect_default)
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "default home child failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    assert!(expect_default.is_file());
    assert_eq!(fs::read_to_string(&legacy_file).unwrap(), legacy_bytes);
}
