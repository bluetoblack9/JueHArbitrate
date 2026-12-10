use std::env;
use std::fs;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::net::TcpListener;
use std::net::TcpStream;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Command;
use std::process::ExitCode;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use arbitrate_tools::sandbox::{
    Capabilities, Options, SandboxError, TRAMPOLINE_ARG, TRAMPOLINE_FAIL_EXIT_CODE, argv,
    available, capabilities, decode_options, encode_options, run_trampoline_if_requested,
};

const PROBE_ARG: &str = "__arbitrate_sandbox_test_probe";

#[cfg(any(target_os = "macos", target_os = "linux"))]
struct TestDir {
    path: PathBuf,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl TestDir {
    fn new(tag: &str) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        // Placed under CARGO_TARGET_TMPDIR, which is outside system temp_dir() and /private/tmp.
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let path = base.join(format!(
            "sb-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create sandbox test dir under CARGO_TARGET_TMPDIR");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn maybe_run_probe() -> Option<ExitCode> {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) != Some(PROBE_ARG) {
        return None;
    }
    let mode = args.get(2).map(String::as_str).unwrap_or("");
    let target = args.get(3).map(String::as_str).unwrap_or("");
    match mode {
        "write" => match fs::write(target, b"probe-ok") {
            Ok(()) => Some(ExitCode::SUCCESS),
            Err(err) => {
                eprintln!("probe write failed: {err}");
                Some(ExitCode::from(11))
            }
        },
        "truncate" => match fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(target)
        {
            Ok(_) => Some(ExitCode::SUCCESS),
            Err(err) => {
                eprintln!("probe truncate failed: {err}");
                Some(ExitCode::from(12))
            }
        },
        "connect" => match target.parse() {
            Ok(addr) => match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
                Ok(_) => Some(ExitCode::SUCCESS),
                Err(err) => {
                    eprintln!("probe connect failed: {err}");
                    Some(ExitCode::from(13))
                }
            },
            Err(err) => {
                eprintln!("invalid addr {target}: {err}");
                Some(ExitCode::from(14))
            }
        },
        _ => {
            eprintln!("unknown probe mode: {mode}");
            Some(ExitCode::from(15))
        }
    }
}

fn test_options_roundtrip_and_validation() {
    assert!(!TRAMPOLINE_ARG.is_empty());
    assert_eq!(TRAMPOLINE_FAIL_EXIT_CODE, 127);
    let opts = Options {
        writable_dirs: vec!["/a/b".into(), "/c d/e".into()],
        allow_network: true,
    };
    let encoded = encode_options(&opts).expect("encode options");
    let decoded = decode_options(&encoded).expect("decode options");
    assert_eq!(decoded, opts);
    assert!(decode_options("!!!invalid-base64!!!").is_err());

    // Empty writable_dirs entry rejected on every platform
    let bad = Options {
        writable_dirs: vec![String::new()],
        allow_network: true,
    };
    assert!(matches!(
        argv(&bad, "echo", &["hi"]),
        Err(SandboxError::InvalidOption(_))
    ));
    assert!(matches!(
        argv(&Options::default(), "", &["hi"]),
        Err(SandboxError::InvalidOption(_))
    ));
}

#[cfg(target_os = "macos")]
fn test_platform_confinement() {
    let caps = capabilities();
    assert_eq!(
        caps,
        Capabilities {
            fs_write: true,
            network_deny: true
        }
    );
    assert!(available());

    let root = TestDir::new("macos");
    let allowed = root.path().join("allowed");
    let denied = root.path().join("denied");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&denied).unwrap();

    let self_exe = env::current_exe().unwrap();
    let self_str = self_exe.to_str().unwrap();

    // 1. Allowed write succeeds, denied write fails
    let opt = Options {
        writable_dirs: vec![allowed.to_string_lossy().into_owned()],
        allow_network: false,
    };
    let allowed_file = allowed.join("ok.txt");
    let (prog, prog_args) = argv(
        &opt,
        self_str,
        &[PROBE_ARG, "write", allowed_file.to_str().unwrap()],
    )
    .expect("macos argv");
    assert_eq!(prog, "/usr/bin/sandbox-exec");
    assert!(prog_args.iter().any(|a| a == "--"));
    let out = Command::new(&prog).args(&prog_args).output().unwrap();
    assert!(
        out.status.success(),
        "allowed write must succeed under sandbox-exec: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&allowed_file).unwrap(), b"probe-ok");

    let denied_file = denied.join("blocked.txt");
    let (prog2, prog_args2) = argv(
        &opt,
        self_str,
        &[PROBE_ARG, "write", denied_file.to_str().unwrap()],
    )
    .unwrap();
    let out2 = Command::new(&prog2).args(&prog_args2).output().unwrap();
    assert!(
        !out2.status.success(),
        "write outside writable_dirs must fail under sandbox-exec"
    );
    assert!(!denied_file.exists());

    // 2. Live loopback listener contrast: allow_network=true succeeds vs allow_network=false fails
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().unwrap().to_string();
    let accept_thread = std::thread::spawn(move || {
        let _ = listener.accept();
    });

    let opt_net_allow = Options {
        writable_dirs: vec![allowed.to_string_lossy().into_owned()],
        allow_network: true,
    };
    let (p_allow, a_allow) =
        argv(&opt_net_allow, self_str, &[PROBE_ARG, "connect", &addr]).unwrap();
    let out_allow = Command::new(&p_allow).args(&a_allow).output().unwrap();
    assert!(
        out_allow.status.success(),
        "allow_network=true must connect to loopback listener: {}",
        String::from_utf8_lossy(&out_allow.stderr)
    );
    let _ = accept_thread.join();

    // Fresh listener for deny check so listener is genuinely alive and accepting
    let listener2 = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener 2");
    let addr2 = listener2.local_addr().unwrap().to_string();
    let (p_deny, a_deny) = argv(&opt, self_str, &[PROBE_ARG, "connect", &addr2]).unwrap();
    let out_deny = Command::new(&p_deny).args(&a_deny).output().unwrap();
    assert!(
        !out_deny.status.success(),
        "allow_network=false must block loopback connection to live listener"
    );
    drop(listener2);
}

#[cfg(target_os = "linux")]
fn test_platform_confinement() {
    let caps = capabilities();
    assert!(!caps.network_deny, "Linux Landlock cannot deny network");

    let root = TestDir::new("linux");
    let allowed = root.path().join("allowed");
    let denied = root.path().join("denied");
    fs::create_dir_all(&allowed).unwrap();
    fs::create_dir_all(&denied).unwrap();
    let pre_existing = denied.join("keep.txt");
    fs::write(&pre_existing, b"original-content").unwrap();

    let self_exe = env::current_exe().unwrap();
    let self_str = self_exe.to_str().unwrap();

    // Layer 1 fail-closed: argv rejects allow_network = false
    let deny_net = Options {
        writable_dirs: vec![allowed.to_string_lossy().into_owned()],
        allow_network: false,
    };
    assert_eq!(
        argv(&deny_net, self_str, &[PROBE_ARG, "write", "x"]),
        Err(SandboxError::NetworkConfinementUnsupported)
    );

    // Layer 2 fail-closed: direct trampoline invocation with allow_network = false exits 127
    let encoded_deny = encode_options(&deny_net).unwrap();
    let out_deny = Command::new(&self_exe)
        .args([
            TRAMPOLINE_ARG,
            &encoded_deny,
            "--",
            self_str,
            PROBE_ARG,
            "write",
            allowed.join("never.txt").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_deny.status.code(), Some(TRAMPOLINE_FAIL_EXIT_CODE));
    assert!(!allowed.join("never.txt").exists());

    if !available() {
        return;
    }

    let opt = Options {
        writable_dirs: vec![allowed.to_string_lossy().into_owned()],
        allow_network: true,
    };

    // Allowed write succeeds
    let allowed_file = allowed.join("ok.txt");
    let (prog, prog_args) = argv(
        &opt,
        self_str,
        &[PROBE_ARG, "write", allowed_file.to_str().unwrap()],
    )
    .unwrap();
    let out = Command::new(&prog).args(&prog_args).output().unwrap();
    assert!(
        out.status.success(),
        "allowed write must succeed under Landlock: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(&allowed_file).unwrap(), b"probe-ok");

    // Denied creation blocked
    let denied_file = denied.join("blocked.txt");
    let (p2, a2) = argv(
        &opt,
        self_str,
        &[PROBE_ARG, "write", denied_file.to_str().unwrap()],
    )
    .unwrap();
    let out2 = Command::new(&p2).args(&a2).output().unwrap();
    assert!(!out2.status.success());
    assert!(!denied_file.exists());

    // Denied truncate on pre-existing file blocked (ABI V3 Truncate right)
    let (p3, a3) = argv(
        &opt,
        self_str,
        &[PROBE_ARG, "truncate", pre_existing.to_str().unwrap()],
    )
    .unwrap();
    let out3 = Command::new(&p3).args(&a3).output().unwrap();
    assert!(!out3.status.success());
    assert_eq!(fs::read(&pre_existing).unwrap(), b"original-content");
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn test_platform_confinement() {
    assert_eq!(
        capabilities(),
        Capabilities {
            fs_write: false,
            network_deny: false
        }
    );
    assert!(!available());
    let opt = Options {
        writable_dirs: vec![".".into()],
        allow_network: true,
    };
    let (prog, args) = argv(&opt, "cmd", &["/c", "echo"]).unwrap();
    assert_eq!(prog, "cmd");
    assert_eq!(args, vec!["/c", "echo"]);
}

fn main() -> ExitCode {
    run_trampoline_if_requested();
    if let Some(code) = maybe_run_probe() {
        return code;
    }

    let raw_args: Vec<String> = env::args().skip(1).collect();
    let mut list_only = false;
    let mut ignored_only = false;
    let mut quiet = false;
    let mut filters: Vec<String> = Vec::new();
    let mut skip_next = false;
    for arg in &raw_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        match arg.as_str() {
            "--list" => list_only = true,
            "--ignored" => ignored_only = true,
            "-q" | "--quiet" => quiet = true,
            "--nocapture" | "--exact" | "--show-output" | "--include-ignored" => {}
            "--test-threads" | "--format" | "--color" | "--logfile" | "--skip" => {
                skip_next = true;
            }
            s if s.starts_with("--") => {}
            other => filters.push(other.to_string()),
        }
    }

    let tests: &[(&str, fn())] = &[
        (
            "sandbox_trampoline::options_roundtrip_and_validation",
            test_options_roundtrip_and_validation,
        ),
        (
            "sandbox_trampoline::platform_confinement",
            test_platform_confinement,
        ),
    ];

    if list_only {
        if !ignored_only {
            for (name, _) in tests {
                if filters.is_empty() || filters.iter().any(|f| name.contains(f.as_str())) {
                    println!("{name}: test");
                }
            }
        }
        return ExitCode::SUCCESS;
    }

    if ignored_only {
        if !quiet {
            println!("running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored;");
        }
        return ExitCode::SUCCESS;
    }

    let mut passed = 0usize;
    for (name, func) in tests {
        if !filters.is_empty() && !filters.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        func();
        passed += 1;
        if !quiet {
            println!("test {name} ... ok");
        }
    }
    if !quiet {
        println!("test result: ok. {passed} passed; 0 failed; 0 ignored;");
    }
    ExitCode::SUCCESS
}
