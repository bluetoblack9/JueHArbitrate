use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

use arbitrate_core::paths::{Paths, project_mcp_json};
use arbitrate_tools::mcpconfig::{self, Authorization, Stage};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "arbitrate-mcpconfig-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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

#[test]
fn user_file_keys_defaults_and_errors() {
    let root = Fixture::new();
    let paths = Paths::from_root(&root.0);
    let missing = mcpconfig::load_user(&paths);
    assert!(missing.diagnostics().is_empty());
    assert!(missing.config().is_none());

    fs::write(paths.mcp_config(), r#"{"mcpServers":{}}"#).unwrap();
    let empty = mcpconfig::load_user(&paths);
    assert!(empty.config().unwrap().prompt_enabled());

    for prompt in [true, false] {
        fs::write(paths.mcp_config(), format!(r#"{{"mcpServers":{{"a":{{"command":"hello","extra":1}},"b":{{"command":"here","prefix":false,"hint":"a hint"}},"missing":{{}},"blank":{{"command":"  "}}}},"mcp_prompt":{prompt}}}"#)).unwrap();
        let result = mcpconfig::load_user(&paths);
        let config = result.config().unwrap();
        assert_eq!(config.mcp_prompt, Some(prompt));
        assert_eq!(config.prompt_enabled(), prompt);
        assert_eq!(config.servers.keys().collect::<Vec<_>>(), ["a", "b"]);
        assert!(config.servers["a"].use_prefix());
        assert!(config.servers["a"].args.is_empty());
        assert!(config.servers["a"].env.is_empty());
        assert!(!config.servers["b"].use_prefix());
        assert_eq!(config.servers["b"].hint, "a hint");
        assert_eq!(result.diagnostics().len(), 2);
    }
    for bad in [
        "{",
        "[]",
        r#"{"mcpServers":false}"#,
        r#"{"mcpServers":{"bad":[]}}"#,
    ] {
        fs::write(paths.mcp_config(), bad).unwrap();
        let result = mcpconfig::load_user(&paths);
        assert!(result.config().is_none());
        assert_eq!(result.diagnostics()[0].stage, Stage::Parse);
    }
    fs::write(
        paths.mcp_config(),
        vec![b' '; mcpconfig::MAX_CONFIG_BYTES + 1],
    )
    .unwrap();
    assert_eq!(
        mcpconfig::load_user(&paths).diagnostics()[0].stage,
        Stage::Size
    );
    fs::remove_file(paths.mcp_config()).unwrap();
    fs::create_dir(paths.mcp_config()).unwrap();
    assert_eq!(
        mcpconfig::load_user(&paths).diagnostics()[0].stage,
        Stage::Read
    );
}

#[test]
fn approved_configs_merge_without_replacing_user_servers() {
    let user = Fixture::new();
    let paths = Paths::from_root(&user.0);
    let project = Fixture::new();
    let project_config = project_mcp_json(&project.0);
    fs::create_dir(project_config.parent().unwrap()).unwrap();
    fs::write(&project_config, r#"{"mcpServers":{"both":{"command":"project","hint":"drop"},"project":{"command":"other"}},"mcp_prompt":false}"#).unwrap();
    fs::write(
        paths.mcp_config(),
        r#"{"mcpServers":{"both":{"command":"user"}},"mcp_prompt":true}"#,
    )
    .unwrap();

    let assembly = mcpconfig::assemble(
        mcpconfig::load_user(&paths),
        mcpconfig::load_project(&project.0, |scope, file, hash| {
            assert_eq!(scope, project.0);
            assert_eq!(file, project_config);
            assert_eq!(hash.len(), 64);
            Authorization::Approved
        }),
    );
    assert!(assembly.prompt_enabled());
    assert_eq!(assembly.servers()["both"].entry.command, "user");
    assert!(assembly.servers()["both"].entry.hint.is_empty());
    assert_eq!(
        assembly.servers()["project"].project_cwd(),
        Some(project.0.as_path())
    );
    assert_eq!(assembly.diagnostics()[0].stage, Stage::Merge);
}

#[test]
fn project_authorizes_buffer_before_parsing_and_rechecks_changed_bytes() {
    let project = Fixture::new();
    let path = project_mcp_json(&project.0);
    fs::create_dir(path.parent().unwrap()).unwrap();
    fs::write(&path, r#"{"mcpServers":{"approved":{"command":"a"}}}"#).unwrap();
    let mut first = String::new();
    let loaded = mcpconfig::load_project(&project.0, |_, _, digest| {
        first = digest.into();
        fs::write(&path, "{").unwrap();
        Authorization::Approved
    });
    assert!(loaded.config().unwrap().servers.contains_key("approved"));
    let denied = mcpconfig::load_project(&project.0, |_, _, digest| {
        assert_ne!(first, digest);
        Authorization::Skip("digest mismatch".into())
    });
    assert!(denied.config().is_none());
    assert_eq!(denied.diagnostics().len(), 1);
    assert_eq!(denied.diagnostics()[0].stage, Stage::Authorize);
}

#[cfg(unix)]
#[test]
fn fifo_is_diagnosed_without_waiting_for_a_writer() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let root = Fixture::new();
    let paths = Paths::from_root(&root.0);
    let path = CString::new(paths.mcp_config().as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is valid and NUL terminated, and the file lives in the
    // temporary directory owned by this test.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || tx.send(mcpconfig::load_user(&paths)).unwrap());
    let loaded = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert_eq!(loaded.diagnostics()[0].stage, Stage::Read);
    worker.join().unwrap();
}

#[test]
fn invalid_user_server_keeps_its_name_reserved_against_the_project() {
    let user = Fixture::new();
    let project = Fixture::new();
    let paths = Paths::from_root(&user.0);
    fs::write(paths.mcp_config(), r#"{"mcpServers":{"blocked":{}}}"#).unwrap();
    let project_path = project_mcp_json(&project.0);
    fs::create_dir(project_path.parent().unwrap()).unwrap();
    fs::write(
        &project_path,
        r#"{"mcpServers":{"blocked":{"command":"project"},"other":{"command":"other"}}}"#,
    )
    .unwrap();
    let assembly = mcpconfig::assemble(
        mcpconfig::load_user(&paths),
        mcpconfig::load_project(&project.0, |_, _, _| Authorization::Approved),
    );
    assert_eq!(assembly.servers().keys().collect::<Vec<_>>(), ["other"]);
    assert_eq!(assembly.diagnostics()[0].stage, Stage::Validate);
    assert_eq!(assembly.diagnostics()[1].stage, Stage::Merge);
}
