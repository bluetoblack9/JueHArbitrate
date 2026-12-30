mod support;

use std::{
    fs,
    process::{Command, Output},
};

use serde_json::Value;
use support::TempRoot;

fn cron(root: &TempRoot) -> Command {
    let mut cmd = support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"));
    cmd.current_dir(&root.path)
        .env("HOME", root.path.join("user"))
        .env("USERPROFILE", root.path.join("user"))
        .env("SEEK_HOME", root.path.join("home"))
        .env("SEEK_SESSIONS_DIR", root.path.join("sessions"))
        .env("SEEK_OPENCODE_CATALOG", "0")
        .arg("cron");
    cmd
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn real_binary_runs_and_accounts_for_a_failed_child_without_credentials() {
    let root = TempRoot::new("cron-integration");
    let project = root.project("project with spaces");
    let prompt = "unique marker 中文";
    success(
        cron(&root)
            .args(["create", "--name=failure", "--notify=never", "--cwd"])
            .arg(&project)
            .arg(prompt)
            .output()
            .unwrap(),
    );

    let out = cron(&root).args(["run", "failure"]).output().unwrap();
    let report = success(out);
    assert!(report.contains("status: failed"), "{report}");
    let run_id = report
        .lines()
        .find_map(|line| line.strip_prefix("  run id: "))
        .unwrap();
    let log = fs::read_to_string(root.path.join(format!("home/cron/runs/{run_id}.jsonl"))).unwrap();
    let records: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records[0]["run_id"], run_id);
    assert_eq!(records[0]["job_name"], "failure");
    assert_eq!(
        records[0]["project_root"],
        project.to_string_lossy().as_ref()
    );
    assert_eq!(records[0]["command"][1], "-p");
    assert_eq!(records[0]["command"][2], prompt);
    assert_eq!(records[0]["command"][3], "--no-save");
    assert_eq!(records[0]["command"][4], "--no-cron-tick");
    assert_eq!(records[0]["command"][5], "--yolo");
    assert_eq!(records.last().unwrap()["event"], "failed");
    assert_ne!(records.last().unwrap()["exit_code"], 0);
    assert!(records.iter().any(|item| {
        item["event"] == "stderr"
            && item["data"]
                .as_str()
                .is_some_and(|text| text.contains("API key"))
    }));
    assert!(!root.path.join("sessions").exists());
    assert!(!project.join(".arbitrate").exists());
}

#[test]
fn real_binary_refuses_to_tick_unknown_job_schema_and_preserves_it() {
    let root = TempRoot::new("cron-old-schema");
    let dir = root.path.join("home/cron");
    fs::create_dir_all(&dir).unwrap();
    let job_file = dir.join("jobs.jsonl");
    let fixture = r#"{"schema_version":1000,"name":"bad","schedule":"@daily","prompt":"unused"}"#;
    fs::write(&job_file, fixture).unwrap();
    let out = cron(&root).args(["tick", "--verbose"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported jobs schema_version"));
    assert_eq!(fs::read_to_string(job_file).unwrap(), fixture);
}

#[test]
fn real_binary_ignores_legacy_cron_directories() {
    let root = TempRoot::new("cron-legacy-paths");
    let legacy = [root.path.join("user/.seek"), root.path.join(".seek")];
    for dir in &legacy {
        let cron_dir = dir.join("cron");
        fs::create_dir_all(&cron_dir).unwrap();
        fs::write(
            cron_dir.join("jobs.jsonl"),
            r#"{"schema_version":1,"name":"legacy-only","schedule":"@every 1m","prompt":"must not run","next_run_at":160,"notify":"never"}"#,
        )
        .unwrap();
    }
    let snapshot = || legacy.each_ref().map(|dir| support::snapshot_tree(dir));
    let before = snapshot();

    assert_eq!(
        success(
            cron(&root)
                .env_remove("SEEK_HOME")
                .args(["list", "--json"])
                .output()
                .unwrap()
        ),
        "null\n"
    );
    assert_eq!(
        success(
            cron(&root)
                .env_remove("SEEK_HOME")
                .args(["tick", "--verbose"])
                .output()
                .unwrap()
        ),
        "tick: 0 job(s) considered, none due\n"
    );
    assert_eq!(snapshot(), before);
    assert!(!root.path.join("user/.arbitrate/cron/jobs.jsonl").exists());
}

#[test]
fn real_binary_refuses_unversioned_jobs_in_the_current_directory() {
    let root = TempRoot::new("cron-unversioned-job");
    let dir = root.path.join("home/cron");
    fs::create_dir_all(&dir).unwrap();
    let jobs = dir.join("jobs.jsonl");
    let old_record =
        r#"{"name":"unversioned","schedule":"@every 1m","prompt":"must not run","notify":"never"}"#;
    fs::write(&jobs, old_record).unwrap();
    let out = cron(&root).args(["tick", "--verbose"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("missing schema_version"),
        "{out:?}"
    );
    assert_eq!(fs::read_to_string(jobs).unwrap(), old_record);
    assert!(!dir.join("runs").exists());
}
