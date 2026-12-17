#[cfg(not(windows))]
#[test]
fn install_reports_windows_requirement_before_theme_or_provider_resolution() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_arbitrate"))
        .args(["-install", "-theme=invalid"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr).unwrap(),
        "arbitrate: install: adding arbitrate to PATH is only supported on Windows\n"
    );
}

use arbitrate::cli::install::run_install_with;
use arbitrate_core::pathop::{self, PathopError, ValueKind, WindowsBackend};
use std::ffi::OsString;

const DIR: &str = r"C:\Tools\Arbitrate";

#[derive(Default)]
struct Backend {
    user: Option<(String, ValueKind)>,
    process: Option<OsString>,
    env: Vec<(String, String)>,
    fail_read: bool,
    fail_set: bool,
    writes: usize,
    broadcasts: usize,
}

impl WindowsBackend for Backend {
    fn abs(&self, dir: &str) -> Result<String, PathopError> {
        Ok(pathop::clean_windows(dir))
    }

    fn read_user_path(&self) -> Result<Option<(String, ValueKind)>, PathopError> {
        if self.fail_read {
            return Err(PathopError::Backend("access denied".into()));
        }
        Ok(self.user.clone())
    }

    fn write_user_path(&mut self, value: &str, kind: ValueKind) -> Result<(), PathopError> {
        self.writes += 1;
        self.user = Some((value.into(), kind));
        Ok(())
    }

    fn process_path(&self) -> Option<OsString> {
        self.process.clone()
    }

    fn set_process_path(&mut self, value: &str) -> std::io::Result<()> {
        if self.fail_set {
            return Err(std::io::Error::other("process update blocked"));
        }
        self.process = Some(value.into());
        Ok(())
    }

    fn env(&self, name: &str) -> Option<String> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn broadcast(&mut self) {
        self.broadcasts += 1;
    }
}

#[test]
fn existing_windows_paths_are_reported_without_writing() {
    let mut backend = Backend {
        process: Some(r"D:\Bin; c:/tools/ARBITRATE/. ; E:\Bin".into()),
        ..Backend::default()
    };
    assert_eq!(
        run_install_with(DIR, &mut backend).unwrap(),
        "arbitrate is already in PATH"
    );
    backend.process = None;
    backend.user = Some((DIR.into(), ValueKind::Sz));
    assert_eq!(
        run_install_with(DIR, &mut backend).unwrap(),
        "arbitrate is already in your user PATH. Restart your terminal for the change to take effect."
    );
    assert_eq!((backend.writes, backend.broadcasts), (0, 0));
    assert_eq!(backend.process, None);
}

#[test]
fn missing_windows_path_is_added_and_broadcast_once() {
    let mut backend = Backend::default();
    assert_eq!(
        run_install_with(DIR, &mut backend).unwrap(),
        "arbitrate added to PATH. Restart your terminal for the change to take effect."
    );
    assert_eq!(backend.user, Some((DIR.into(), ValueKind::ExpandSz)));
    assert_eq!(backend.process, Some(DIR.into()));
    assert_eq!(
        run_install_with(DIR, &mut backend).unwrap(),
        "arbitrate is already in PATH"
    );
    assert_eq!((backend.writes, backend.broadcasts), (1, 1));
}

#[test]
fn process_update_failure_reports_persisted_path_and_retries_without_rewriting_it() {
    let mut backend = Backend {
        fail_set: true,
        ..Backend::default()
    };
    let err = run_install_with(DIR, &mut backend).unwrap_err();
    assert!(
        err.contains("failed to update process PATH") && err.contains("user PATH was updated"),
        "{err}"
    );
    assert_eq!(backend.user, Some((DIR.into(), ValueKind::ExpandSz)));
    assert_eq!(backend.process, None);
    assert_eq!((backend.writes, backend.broadcasts), (1, 1));
    backend.fail_set = false;
    assert!(
        run_install_with(DIR, &mut backend)
            .unwrap()
            .contains("Restart your terminal")
    );
    assert_eq!(backend.process, None);
    assert!(!pathop::ensure_in_path_windows(DIR, true, &mut backend).unwrap());
    assert_eq!(backend.process, Some(DIR.into()));
    assert_eq!((backend.writes, backend.broadcasts), (1, 1));
}

#[test]
fn read_failure_takes_precedence_over_process_presence() {
    let mut backend = Backend {
        fail_read: true,
        process: Some(DIR.into()),
        ..Backend::default()
    };
    assert_eq!(
        run_install_with(DIR, &mut backend).unwrap_err(),
        "install: read user PATH: pathop: access denied"
    );
    assert_eq!((backend.writes, backend.broadcasts), (0, 0));
}

#[test]
fn unicode_simple_fold_matching_in_process_and_user_path() {
    for (existing, query) in [
        (r"C:\Tools\Ä", r"C:\Tools\ä"),
        (r"C:\Tools\Σ", r"C:\Tools\ς"),
        (r"C:\Tools\K", r"C:\Tools\k"),
    ] {
        // Process PATH match
        let mut backend = Backend {
            process: Some(format!(r"D:\Bin;{existing}").into()),
            ..Backend::default()
        };
        assert_eq!(
            run_install_with(query, &mut backend).unwrap(),
            "arbitrate is already in PATH"
        );
        assert_eq!((backend.writes, backend.broadcasts), (0, 0));

        // User PATH literal match
        let mut backend = Backend {
            user: Some((existing.into(), ValueKind::Sz)),
            ..Backend::default()
        };
        assert_eq!(
            run_install_with(query, &mut backend).unwrap(),
            "arbitrate is already in your user PATH. Restart your terminal for the change to take effect."
        );
        assert_eq!((backend.writes, backend.broadcasts), (0, 0));
    }

    // User PATH $VAR expanded match
    let mut backend = Backend {
        user: Some((r"$TOOLS_DIR\Σ;D:\Other".into(), ValueKind::ExpandSz)),
        env: vec![("TOOLS_DIR".into(), r"C:\Tools".into())],
        ..Backend::default()
    };
    assert_eq!(
        run_install_with(r"C:\Tools\ς", &mut backend).unwrap(),
        "arbitrate is already in your user PATH. Restart your terminal for the change to take effect."
    );
    assert_eq!((backend.writes, backend.broadcasts), (0, 0));

    // Full case expansion (ß vs ss) must NOT match as already present
    let mut backend = Backend {
        process: Some(r"C:\Tools\ß".into()),
        user: Some((r"C:\Tools\ß".into(), ValueKind::Sz)),
        ..Backend::default()
    };
    assert_eq!(
        run_install_with(r"C:\Tools\ss", &mut backend).unwrap(),
        "arbitrate added to PATH. Restart your terminal for the change to take effect."
    );
    assert_eq!((backend.writes, backend.broadcasts), (1, 1));
    assert_eq!(
        backend.user,
        Some((r"C:\Tools\ß;C:\Tools\ss".into(), ValueKind::Sz))
    );
    assert_eq!(backend.process, Some(r"C:\Tools\ß;C:\Tools\ss".into()));
}
