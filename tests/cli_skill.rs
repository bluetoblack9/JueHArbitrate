mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use arbitrate_state::atomic::unix_now_secs;
use serde_json::{Value, json};
use support::TempRoot;

struct Fixture {
    _temp: TempRoot,
    project: PathBuf,
    user: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = TempRoot::new("skill");
        Self {
            project: temp.project_canonical("project"),
            user: temp.user_root(),
            _temp: temp,
        }
    }

    fn skill(&self, args: &[&str]) -> Output {
        support::isolated_command(env!("CARGO_BIN_EXE_arbitrate"))
            .current_dir(&self.project)
            .env("SEEK_HOME", &self.user)
            .arg("skill")
            .args(args)
            .output()
            .unwrap()
    }

    fn user_skills(&self) -> PathBuf {
        self.user.join("skills")
    }

    fn project_skills(&self) -> PathBuf {
        self.project.join(".arbitrate").join("skills")
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn failure(output: Output, message: &str) -> String {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(message), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn output_json(output: Output) -> Value {
    serde_json::from_str(&success(output)).unwrap()
}

fn write_skill(parent: &Path, name: &str, body: &str) -> PathBuf {
    let dir = parent.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: skill fixture\n---\n{body}\n"),
    )
    .unwrap();
    dir
}

#[test]
fn skill_help_and_flags_before_positionals() {
    let fixture = Fixture::new();
    assert!(success(fixture.skill(&["help"])).contains("arbitrate skill"));
    assert!(failure(fixture.skill(&["remove", "--help"]), "flag: help requested").is_empty());
    assert!(failure(fixture.skill(&["wat"]), "unknown skill subcommand").is_empty());
    write_skill(&fixture.user_skills(), "loaded-skill", "Body");
    assert!(
        failure(
            fixture.skill(&["status", "loaded-skill", "--json"]),
            "exactly one <name>",
        )
        .is_empty()
    );
    let status = output_json(fixture.skill(&["status", "--json", "loaded-skill"]));
    assert_eq!(status["name"], "loaded-skill");
    assert_eq!(status["source_tier"], "user");
    assert_eq!(status["body_bytes"], 5);
}

#[test]
fn skill_creates_installs_and_removes_local_package() {
    let fixture = Fixture::new();
    assert!(
        failure(
            fixture.skill(&["create", "--description", "abc", "sample"]),
            "first argument"
        )
        .is_empty()
    );
    assert!(
        failure(
            fixture.skill(&["create", "sample"]),
            "--description is required"
        )
        .is_empty()
    );
    assert!(
        success(fixture.skill(&[
            "new",
            "sample",
            "--description",
            "local fixture",
            "--project",
            "--into",
            "source"
        ]))
        .contains("scaffolded sample")
    );
    assert!(
        fixture
            .project
            .join("source/sample/references/.gitkeep")
            .is_file()
    );
    assert!(!fixture.project_skills().exists());
    assert!(
        success(fixture.skill(&["install", "--type", "local", "source/sample"]))
            .contains("installed sample")
    );
    let statuses = output_json(fixture.skill(&["status", "--json", "sample"]));
    assert_eq!(statuses["install_source"]["type"], "local");
    let stats = fixture.user_skills().join(".stats.jsonl");
    fs::write(&stats, b"preserved\n").unwrap();
    assert!(
        success(fixture.skill(&["rm", "--keep-stats=false", "sample"]))
            .contains("uninstalled sample")
    );
    assert!(!fixture.user_skills().join("sample").exists());
    assert_eq!(fs::read(stats).unwrap(), b"preserved\n");
}

#[test]
fn skill_git_install_and_update_use_subpath_and_reject_escape() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("git is unavailable; skipping repository fixture");
        return;
    }
    let fixture = Fixture::new();
    let origin = fixture.project.join("origin");
    fs::create_dir(&origin).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&origin)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q", "-b", "release"]);
    write_skill(&origin.join("nested"), "branch-skill", "version one");
    fs::write(origin.join("unrelated"), "outside subpath").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    let source = format!("{}#release", reqwest::Url::from_file_path(&origin).unwrap());
    assert!(
        failure(
            fixture.skill(&["install", "--type", "git", "--subpath", "..", &source]),
            "unsafe skill archive path",
        )
        .is_empty()
    );
    assert!(!fixture.user_skills().join("branch-skill").exists());
    assert!(
        success(fixture.skill(&[
            "install",
            "--type",
            "git",
            "--subpath",
            "nested/branch-skill",
            &source
        ]))
        .contains("installed branch-skill")
    );
    let installed = fixture.user_skills().join("branch-skill");
    assert!(
        fs::read_to_string(installed.join("SKILL.md"))
            .unwrap()
            .contains("version one")
    );
    assert!(!installed.join("unrelated").exists());
    assert!(!installed.join(".git").exists());
    write_skill(&origin.join("nested"), "branch-skill", "version two");
    git(&["commit", "-qam", "second"]);
    assert!(success(fixture.skill(&["update", "branch-skill"])).contains("updated branch-skill"));
    assert!(
        fs::read_to_string(installed.join("SKILL.md"))
            .unwrap()
            .contains("version two")
    );
}

#[test]
fn skill_update_all_reports_partial_failure() {
    let fixture = Fixture::new();
    let alpha = write_skill(&fixture.project, "alpha", "initial");
    write_skill(&fixture.project, "beta", "initial");
    for source in ["alpha", "beta"] {
        success(fixture.skill(&["install", source]));
    }
    fs::remove_dir_all(alpha).unwrap();
    let output = fixture.skill(&["update", "--all"]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("alpha"));
    let stdout = failure(output, "update --all: 1 of 2 skills failed");
    assert!(stdout.contains("beta ->"));
    assert!(failure(fixture.skill(&["update", "--all", "beta"]), "conflicts").is_empty());
}

#[test]
fn skill_list_and_idle_use_short_source_labels() {
    let fixture = Fixture::new();
    write_skill(&fixture.project_skills(), "project-skill", "project");
    write_skill(&fixture.user_skills(), "user-skill", "user");
    for (name, source) in [("project-skill", "project"), ("user-skill", "user")] {
        let rows = output_json(fixture.skill(&["list", "--source", source, "--json"]));
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["name"], name);
        assert_eq!(rows[0]["source"], source);
    }
    let idle =
        output_json(fixture.skill(&["stats", "--idle", "1h30m", "--distill=false", "--json"]));
    let idle = idle.as_array().unwrap();
    for (name, source) in [
        ("project-skill", "project"),
        ("user-skill", "user"),
        ("code-review", "builtin"),
    ] {
        assert!(
            idle.iter()
                .any(|row| row["name"] == name && row["source"] == source)
        );
    }
    let text = success(fixture.skill(&["stats", "--idle", "90m"]));
    assert!(text.lines().any(|line| line.split_whitespace().eq([
        "project-skill",
        "never",
        "project"
    ])));
    for (args, error) in [
        (
            &["stats", "--idle", "720h", "--top", "10"][..],
            "cannot be combined",
        ),
        (
            &["stats", "--idle", "720h", "--since", "720h"][..],
            "cannot be combined",
        ),
        (
            &["stats", "--idle", "720h", "--distill"][..],
            "cannot be combined",
        ),
        (&["stats", "--idle", "0s"][..], "positive duration"),
        (&["stats", "--idle", "bogus"][..], "duration"),
    ] {
        assert!(failure(fixture.skill(args), error).is_empty());
    }
}

#[test]
fn skill_stats_ranks_calls_and_reports_distill_funnel() {
    let fixture = Fixture::new();
    assert_eq!(output_json(fixture.skill(&["stats", "--json"])), json!([]));
    assert!(
        success(fixture.skill(&["stats", "--distill", "--json"]))
            .contains("no distillation telemetry")
    );
    fs::create_dir_all(fixture.user_skills()).unwrap();
    let now = unix_now_secs();
    let rows = [
        json!({"schema_version":1,"skill":"old","ts":now - 20_000}),
        json!({"schema_version":1,"skill":"alpha","model":"model-a","provider":"provider-a","ts":now}),
        json!({"schema_version":1,"skill":"alpha","model":"model-a","provider":"provider-a","ts":now}),
        json!({"schema_version":1,"skill":"beta","ts":now}),
        json!({"schema_version":1,"skill":"beta","provider":"distill-auto","stage":"L4","verdict":"DRAFT","ts":now}),
        json!({"schema_version":1,"skill":"beta","provider":"distill-auto","stage":"L0","verdict":"PASS","ts":now}),
    ];
    let data = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
    fs::write(fixture.user_skills().join(".stats.jsonl"), data).unwrap();
    let calls = output_json(fixture.skill(&["stats", "--top", "2", "--since", "1h", "--json"]));
    assert_eq!(calls[0]["name"], "alpha");
    assert_eq!(calls[0]["calls"], 2);
    assert_eq!(calls[0]["top_model"], "model-a");
    assert_eq!(calls[0]["top_provider"], "provider-a");
    assert_eq!(calls[1]["name"], "beta");
    assert_eq!(calls[1]["calls"], 1);
    assert_eq!(calls.as_array().unwrap().len(), 2);
    assert_eq!(
        output_json(fixture.skill(&["stats", "--distill", "--json"])),
        json!({"L0":{"PASS":1},"L4":{"DRAFT":1}}),
    );
    let funnel = success(fixture.skill(&["stats", "--distill"]));
    assert!(funnel.find("L0").unwrap() < funnel.find("L4").unwrap());
}

#[test]
fn skill_drafts_review_dispatch_and_collision() {
    let fixture = Fixture::new();
    let inbox = fixture.user_skills().join(".drafts");
    let draft = write_skill(&inbox, "drafted", "Draft body");
    let corrupt = write_skill(&inbox, "corrupt", "Damaged draft");
    fs::write(corrupt.join("SKILL.md"), "not a skill document").unwrap();
    let rows = output_json(fixture.skill(&["drafts", "--json"]));
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|row| row["name"] == "drafted")
    );
    for word in ["list", "help", "unknown"] {
        assert!(
            success(fixture.skill(&["drafts", word, "--json"]))
                .contains("show: arbitrate skill drafts show drafted")
        );
    }
    assert!(success(fixture.skill(&["drafts", "show", "drafted"])).contains("Draft body"));
    let output = failure(
        fixture.skill(&["drafts", "show", "corrupt"]),
        "draft SKILL.md no longer parses",
    );
    assert!(output.contains("not a skill document"));
    assert!(!output.contains("nearest installed skill"));
    fs::write(draft.join(".distill.json"), "bad sidecar JSON").unwrap();
    let output = success(fixture.skill(&["drafts", "show", "drafted"]));
    assert!(output.contains("(no sidecar)"));
    assert!(output.contains("nearest installed skill"));
    failure(
        fixture.skill(&["drafts", "approve", "--user", "--project", "drafted"]),
        "mutually exclusive",
    );
    write_skill(&fixture.user_skills(), "drafted", "Existing body");
    assert!(
        failure(
            fixture.skill(&["drafts", "approve", "--user", "drafted"]),
            "draft kept in the inbox"
        )
        .is_empty()
    );
    assert!(draft.exists());
    assert!(
        success(fixture.skill(&["drafts", "approve", "--user", "--force", "drafted"]))
            .contains("approved drafted")
    );
    assert!(!draft.exists());
    assert!(
        fs::read_to_string(fixture.user_skills().join("drafted/SKILL.md"))
            .unwrap()
            .contains("Draft body")
    );
    assert!(
        success(fixture.skill(&["drafts", "rm", "corrupt"])).contains("rejected draft corrupt")
    );
    assert!(!corrupt.exists());
}

#[test]
fn skill_stats_rejects_invalid_earlier_repeated_durations() {
    let fixture = Fixture::new();
    failure(
        fixture.skill(&["stats", "--since=1d", "--since=1h"]),
        "invalid duration",
    );
    failure(
        fixture.skill(&["stats", "--idle=bogus", "--idle=1h"]),
        "invalid duration",
    );
}

#[test]
fn draft_show_compares_the_first_visible_match_at_the_grey_threshold() {
    let fixture = Fixture::new();
    let inbox = fixture.user_skills().join(".drafts");
    let draft = write_skill(&inbox, "same-name", "");
    fs::write(
        draft.join("SKILL.md"),
        "---\nname: same-name\ndescription: abcde\n---\nfghijklmnopqrstu\n",
    )
    .unwrap();

    for (root, name, description) in [
        (fixture.project_skills(), "same-name", "abcde fgh"),
        (fixture.project_skills(), "tied-skill", "abcde fgh"),
        (fixture.user_skills(), "same-name", "abcde fghijklmnopqrstu"),
    ] {
        let dir = write_skill(&root, name, "");
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\n"),
        )
        .unwrap();
    }
    let roots = [&fixture.project, &fixture.user];
    let before = roots.map(|root| support::snapshot_tree(root));
    let out = success(fixture.skill(&["drafts", "show", "same-name"]));
    assert!(
        out.ends_with(concat!(
            "\nnearest installed skill: same-name (similarity 0.35)\n",
            "--- a/same-name vs draft same-name\n",
            "+++ b/same-name vs draft same-name\n",
            "@@ -1,1 +1,3 @@\n",
            "-abcde fgh\n+abcde\n+\n+fghijklmnopqrstu\n\n"
        )),
        "{out}"
    );
    assert_eq!(roots.map(|root| support::snapshot_tree(root)), before);
}

#[test]
fn draft_show_skips_diff_when_overlap_is_below_the_grey_threshold() {
    let fixture = Fixture::new();
    let inbox = fixture.user_skills().join(".drafts");
    let draft = write_skill(&inbox, "drafted", "");
    fs::write(
        draft.join("SKILL.md"),
        "---\nname: drafted\ndescription: 壱弐参肆伍陸漆捌玖拾\n---\n",
    )
    .unwrap();
    let out = success(fixture.skill(&["drafts", "show", "drafted"]));
    assert!(
        out.ends_with("\nnearest installed skill: none (no meaningful overlap)\n"),
        "{out}"
    );

    let weak = write_skill(&fixture.user_skills(), "weak-overlap", "");
    fs::write(
        weak.join("SKILL.md"),
        "---\nname: weak-overlap\ndescription: 壱弐参\n---\n",
    )
    .unwrap();
    let out = success(fixture.skill(&["drafts", "show", "drafted"]));
    assert!(
        out.ends_with(
            "\nnearest installed skill: none (best weak-overlap at 0.12, below the 0.35 grey-zone threshold)\n"
        ),
        "{out}"
    );
}

#[test]
fn draft_show_ranks_embedded_skills_without_an_installed_package() {
    let fixture = Fixture::new();
    let builtin = arbitrate_state::skill::parse(
        include_bytes!("../assets/builtin-skills/plan-mode.md"),
        "fixture",
    )
    .unwrap();
    let draft = write_skill(&fixture.user_skills().join(".drafts"), "drafted", "");
    fs::write(
        draft.join("SKILL.md"),
        format!(
            "---\nname: drafted\ndescription: {}\n---\n",
            serde_json::to_string(&builtin.description).unwrap()
        ),
    )
    .unwrap();
    let output = success(fixture.skill(&["drafts", "show", "drafted"]));
    assert!(
        output.contains("\nnearest installed skill: plan-mode (similarity 1.00)\n"),
        "{output}"
    );
}

#[test]
fn draft_show_limits_diff_cells_and_bytes_after_preserving_the_panel() {
    let fixture = Fixture::new();
    let markdown = |name: &str, body: &str| {
        format!("---\nname: {name}\ndescription: abcdefghijklmnopqrstuvwxyz\n---\n{body}\n")
    };
    let installed = write_skill(&fixture.project_skills(), "installed", "").join("SKILL.md");
    let draft = write_skill(&fixture.user_skills().join(".drafts"), "drafted", "").join("SKILL.md");
    // Each text has a description, a separator, and 997 body lines. With
    // the leading LCS row and column the matrix has exactly 1,000,000 cells.
    let lines = "x\n".repeat(996);
    fs::write(&installed, markdown("installed", &format!("{lines}y"))).unwrap();
    fs::write(&draft, markdown("drafted", &format!("{lines}z"))).unwrap();
    let output = success(fixture.skill(&["drafts", "show", "drafted"]));
    assert!(output.ends_with("-y\n+z\n\n"));
    fs::write(&draft, markdown("drafted", &format!("{lines}z\nw"))).unwrap();
    let output = failure(
        fixture.skill(&["drafts", "show", "drafted"]),
        "drafts show: diff too large",
    );
    assert!(output.contains("nearest installed skill: installed (similarity "));
    assert!(!output.contains("--- a/"));

    // With only three lines, the byte budget is the applicable limit.
    fs::write(&draft, markdown("drafted", &"x".repeat(1024 * 1024))).unwrap();
    let output = failure(
        fixture.skill(&["drafts", "show", "drafted"]),
        "drafts show: diff too large",
    );
    assert!(output.contains("nearest installed skill: installed (similarity "));
    assert!(!output.contains("--- a/"));
}
