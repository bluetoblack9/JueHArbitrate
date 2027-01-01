//! Shared cross-platform pure-Rust self-reexec stub subprocess & libtest-compatible
//! harness for `controlplane_executor` and `controlplane_router` integration tests.
//!
//! Zero Go, zero `unsafe`, zero external shell/python dependency.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pure-`std` RAII temporary directory under `CARGO_TARGET_TMPDIR`.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("cp-test-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Recorded stub invocation written to `<CP_STUB_DIR>/invocations.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invocation {
    pub n: u64,
    pub cwd: String,
    pub argv: Vec<String>,
}

/// Reads all recorded stub invocations from `stub_dir/invocations.jsonl`.
pub fn read_invocations(stub_dir: &Path) -> Vec<Invocation> {
    let path = stub_dir.join("invocations.jsonl");
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<Invocation>(l).expect("parse invocation"))
        .collect()
}

/// Returns true if `inv.argv` contains `flag` (and if `val` is non-empty, followed by `val`).
pub fn argv_has(inv: &Invocation, flag: &str, val: &str) -> bool {
    for (i, arg) in inv.argv.iter().enumerate() {
        if arg == flag {
            if val.is_empty() {
                return true;
            }
            if inv.argv.get(i + 1).is_some_and(|next| next == val) {
                return true;
            }
        }
    }
    false
}

/// Entrypoint called at the very top of `main()` in `harness = false` test binaries.
/// Intercepts `args[1] == "-p"` (fake `arbitrate`) and `args[1] == "--cp-stub-grandchild"`.
pub fn maybe_run_stub() {
    let args: Vec<String> = env::args().collect();
    let Some(first) = args.get(1).map(String::as_str) else {
        return;
    };
    if first == "--cp-stub-grandchild" {
        run_grandchild();
        std::process::exit(0);
    }
    if first == "-p" {
        let code = run_stub(&args);
        std::process::exit(code);
    }
}

fn hold_lock_sentinel(dir: &Path, name: &str) {
    let lock_path = dir.join(format!("{name}.lock"));
    let ready_path = dir.join(format!("{name}.ready"));
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open sentinel lock file");
    file.lock().expect("acquire sentinel exclusive lock");
    fs::write(&ready_path, "1").expect("write sentinel ready marker");
    // Hold `file` (and its OS kernel exclusive lock) open until killed.
    thread::sleep(Duration::from_secs(60));
    drop(file);
}

fn run_grandchild() {
    if let Ok(dir_str) = env::var("CP_STUB_DIR")
        && !dir_str.is_empty()
    {
        hold_lock_sentinel(Path::new(&dir_str), "grandchild");
        return;
    }
    thread::sleep(Duration::from_secs(60));
}

fn parse_stub_args(args: &[String]) -> (String, String) {
    let mut msg = String::new();
    let mut sid = String::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-p" if i + 1 < args.len() => {
                msg = args[i + 1].clone();
                i += 2;
            }
            "-resume" if i + 1 < args.len() => {
                sid = args[i + 1].clone();
                i += 2;
            }
            _ => i += 1,
        }
    }
    (msg, sid)
}

/// Cross-platform atomic invocation counter using exclusive lock-file creation retry.
fn next_invocation_n(dir: &Path) -> u64 {
    let counter_path = dir.join("counter");
    let lock_path = dir.join("counter.lock");
    for _ in 0..500 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(lock_file) => {
                let prev = fs::read_to_string(&counter_path)
                    .ok()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0);
                let next = prev + 1;
                let _ = fs::write(&counter_path, next.to_string());
                drop(lock_file);
                let _ = fs::remove_file(&lock_path);
                return next;
            }
            Err(_) => thread::sleep(Duration::from_millis(2)),
        }
    }
    1
}

fn append_line(path: &Path, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        let _ = f.write_all(buf.as_bytes());
        let _ = f.flush();
    }
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn emit_json(val: &serde_json::Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{val}");
    let _ = out.flush();
}

// Tests take the exclusive lock before submitting a gated prompt and keep it
// until they see the first delta or cancel the process.
fn wait_for_web_gate(dir: &Path) {
    fs::File::open(dir.join("web.gate"))
        .expect("open web gate")
        .lock_shared()
        .expect("wait for web gate");
}

fn run_stub(args: &[String]) -> i32 {
    let Ok(dir_str) = env::var("CP_STUB_DIR") else {
        return 3;
    };
    let dir = PathBuf::from(&dir_str);
    let (msg, sid) = parse_stub_args(args);
    let n = next_invocation_n(&dir);

    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let inv = Invocation {
        n,
        cwd,
        argv: args[1..].to_vec(),
    };
    if let Ok(line) = serde_json::to_string(&inv) {
        append_line(&dir.join("invocations.jsonl"), &line);
    }

    let sleep_ms = env::var("CP_STUB_SLEEP_MS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let conv_tag = env::var("CP_STUB_TAG").unwrap_or_else(|_| msg.clone());

    append_line(
        &dir.join("timeline.log"),
        &format!("start n={n} ts={} msg={conv_tag}", now_nanos()),
    );
    if sleep_ms > 0 {
        thread::sleep(Duration::from_millis(sleep_ms));
    }

    let mut mode = env::var("CP_STUB_MODE").unwrap_or_else(|_| "happy".into());
    if let Ok(ff) = env::var("CP_STUB_FAIL_FIRST")
        && !ff.is_empty()
        && n == 1
    {
        mode = ff;
    }

    let exit_code = match mode.as_str() {
        "web_cancel" if msg == "hold" => {
            emit_json(&serde_json::json!({"type":"agent_start","model":"test-model"}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":"holding"}));
            wait_for_web_gate(&dir);
            emit_json(&serde_json::json!({"type":"text_delta","delta":"released"}));
            emit_json(&serde_json::json!({"type":"agent_end","session_id":"not-cancelled"}));
            0
        }
        "happy" | "" | "web_cancel" => {
            let reply_sid = if sid.is_empty() {
                format!("S{n}")
            } else {
                sid.clone()
            };
            emit_json(&serde_json::json!({"type":"agent_start","model":"test-model"}));
            emit_json(&serde_json::json!({"type":"turn_start","index":1}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":"Hello "}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":msg}));
            emit_json(
                &serde_json::json!({"type":"turn_end","index":1,"prompt_tokens":10,"completion_tokens":5}),
            );
            emit_json(&serde_json::json!({"type":"agent_end","turns":1,"session_id":reply_sid}));
            0
        }
        "badid" => {
            eprintln!("resume {sid}: session not found");
            1
        }
        "first_turn_boot_fail" => {
            eprintln!("no API key configured");
            1
        }
        "miderr" => {
            emit_json(&serde_json::json!({"type":"agent_start","model":"test-model"}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":"halfway "}));
            emit_json(&serde_json::json!({"type":"error","error":"api auth failed"}));
            1
        }
        "partial_exit0" => {
            emit_json(&serde_json::json!({"type":"agent_start","model":"test-model"}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":"truncated"}));
            0
        }
        "nonzero_agent_end" => {
            emit_json(&serde_json::json!({"type":"text_delta","delta":"salvaged"}));
            emit_json(
                &serde_json::json!({"type":"agent_end","turns":1,"session_id":format!("S{n}")}),
            );
            2
        }
        "bare_end" => {
            emit_json(&serde_json::json!({"type":"agent_end","turns":0}));
            0
        }
        "stream_batches" | "web_multiturn" => {
            emit_json(&serde_json::json!({"type":"agent_start","model":"deepseek-chat"}));
            emit_json(&serde_json::json!({"type":"turn_start","index":1}));
            emit_json(&serde_json::json!({"type":"text_delta","delta":"Hello"}));
            {
                let mut out = io::stdout().lock();
                let _ = writeln!(out, "not json at all");
                let _ = out.flush();
            }
            emit_json(
                &serde_json::json!({"type":"reasoning_delta","delta":"thinking","reasoning":true}),
            );
            emit_json(&serde_json::json!({"type":"text_delta","delta":" "}));
            if mode == "web_multiturn" {
                wait_for_web_gate(&dir);
            } else {
                thread::sleep(Duration::from_millis(400));
            }
            emit_json(&serde_json::json!({"type":"text_delta","delta":"world"}));
            emit_json(
                &serde_json::json!({"type":"tool_start","id":"t1","name":"read","args":"{}"}),
            );
            emit_json(
                &serde_json::json!({"type":"tool_end","id":"t1","name":"read","result":"ok","bytes":2}),
            );
            emit_json(
                &serde_json::json!({"type":"turn_end","index":1,"prompt_tokens":100,"completion_tokens":20,"cache_hit_tokens":50,"tool_calls":1}),
            );
            if mode == "web_multiturn" {
                emit_json(&serde_json::json!({"type":"turn_start","index":2}));
                emit_json(
                    &serde_json::json!({"type":"text_delta","delta":"secret reasoning","reasoning":true}),
                );
                emit_json(
                    &serde_json::json!({"type":"tool_start","id":"t2","name":"write","args":"secret args"}),
                );
                emit_json(
                    &serde_json::json!({"type":"tool_end","id":"t2","name":"write","result":"secret result","error":"secret error"}),
                );
                emit_json(&serde_json::json!({"type":"text_delta","delta":" again"}));
                emit_json(
                    &serde_json::json!({"type":"turn_end","index":2,"prompt_tokens":20,"completion_tokens":3,"cache_hit_tokens":25,"tool_calls":1}),
                );
                emit_json(
                    &serde_json::json!({"type":"agent_end","turns":2,"tool_calls":2,"session_id":"SB"}),
                );
            } else {
                emit_json(
                    &serde_json::json!({"type":"agent_end","turns":1,"tool_calls":1,"session_id":"SB"}),
                );
            }
            0
        }
        "stream_longline" => {
            let big = "x".repeat(220 * 1024);
            emit_json(&serde_json::json!({"type":"agent_start","model":"deepseek-chat"}));
            emit_json(
                &serde_json::json!({"type":"tool_end","id":"t-big","name":"read","result":big,"bytes":220 * 1024}),
            );
            emit_json(&serde_json::json!({"type":"text_delta","delta":"done-long"}));
            emit_json(&serde_json::json!({"type":"agent_end","turns":1,"session_id":"SL"}));
            0
        }
        "hang_tree" => {
            let exe = env::current_exe().expect("current_exe");
            let mut child = Command::new(exe)
                .arg("--cp-stub-grandchild")
                .env("CP_STUB_DIR", &dir)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn grandchild");
            hold_lock_sentinel(&dir, "parent");
            let _ = child.kill();
            let _ = child.wait();
            0
        }
        other => {
            eprintln!("unknown CP_STUB_MODE={other:?}");
            4
        }
    };

    append_line(
        &dir.join("timeline.log"),
        &format!("end n={n} ts={} msg={conv_tag}", now_nanos()),
    );
    exit_code
}

pub type TestCase = (&'static str, fn());

/// Minimal libtest-compatible CLI runner for `harness = false` integration tests.
/// Supports `--list`, `-q`/`--quiet`, `--nocapture`, `--exact`, `--ignored`,
/// `--test-threads=...`, `--format ...`, `--show-output`, and name filters.
pub fn run_harness(cases: &[TestCase]) -> ExitCode {
    let mut list_only = false;
    let mut quiet = false;
    let mut exact = false;
    let mut ignored_only = false;
    let mut filters: Vec<String> = Vec::new();

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--list" => list_only = true,
            "-q" | "--quiet" => quiet = true,
            "--exact" => exact = true,
            "--ignored" => ignored_only = true,
            "--nocapture" | "--show-output" | "--include-ignored" => {}
            "--format" | "--test-threads" | "--color" | "--logfile" | "--report-time" => {
                i += 1; // skip value
            }
            s if s.starts_with("--test-threads=")
                || s.starts_with("--format=")
                || s.starts_with("--color=")
                || s.starts_with("--logfile=")
                || s.starts_with("--skip") => {}
            "--" => {}
            s if s.starts_with('-') => {
                eprintln!("unsupported harness flag: {s}");
                return ExitCode::from(2);
            }
            filter => filters.push(filter.to_owned()),
        }
        i += 1;
    }

    if ignored_only {
        if !list_only && !quiet {
            println!("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
        }
        return ExitCode::SUCCESS;
    }

    let selected: Vec<&TestCase> = cases
        .iter()
        .filter(|(name, _)| {
            if filters.is_empty() {
                true
            } else if exact {
                filters.iter().any(|f| f == name)
            } else {
                filters.iter().any(|f| name.contains(f.as_str()))
            }
        })
        .collect();

    if list_only {
        for (name, _) in &selected {
            println!("{name}: test");
        }
        return ExitCode::SUCCESS;
    }

    let filtered_out = cases.len() - selected.len();
    if !quiet {
        println!("\nrunning {} tests", selected.len());
    }
    let mut passed = 0usize;
    let mut failed = 0usize;
    for (name, func) in selected {
        let func = *func;
        // Run each test on a dedicated thread with an 8 MiB stack (matching libtest worker
        // isolation instead of Windows's 1 MiB default main-thread stack).
        let res = thread::Builder::new()
            .name((*name).to_owned())
            .stack_size(8 * 1024 * 1024)
            .spawn(func)
            .expect("spawn test thread")
            .join();
        match res {
            Ok(()) => {
                passed += 1;
                if !quiet {
                    println!("test {name} ... ok");
                }
            }
            Err(_) => {
                failed += 1;
                eprintln!("test {name} ... FAILED");
            }
        }
    }
    if !quiet || failed > 0 {
        println!(
            "\ntest result: {}. {} passed; {} failed; 0 ignored; 0 measured; {} filtered out",
            if failed == 0 { "ok" } else { "FAILED" },
            passed,
            failed,
            filtered_out
        );
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(101)
    }
}
