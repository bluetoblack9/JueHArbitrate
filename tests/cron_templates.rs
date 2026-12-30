mod support;

use std::{fs, path::Path, process::Command};

const PLIST: &str = include_str!("../templates/cron/com.arbitrate.cron.plist");
const SERVICE: &str = include_str!("../templates/cron/arbitrate-cron.service");
const TIMER: &str = include_str!("../templates/cron/arbitrate-cron.timer");
const WINDOWS: &str = include_str!("../templates/cron/register-arbitrate-cron.ps1");

fn plist(exe: &str) -> String {
    PLIST.replace(
        "@ARBITRATE_EXE@",
        &exe.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;"),
    )
}

fn service(exe: &str) -> String {
    SERVICE.replace(
        "@ARBITRATE_EXE@",
        &exe.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$"),
    )
}

fn assert_validation(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "validator {command:?} exited {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn validate_native(directory: &Path) {
    if cfg!(target_os = "macos") {
        assert_validation(
            Command::new("/usr/bin/plutil")
                .arg("-lint")
                .arg(directory.join("com.arbitrate.cron.plist")),
        );
    } else if cfg!(target_os = "linux") {
        assert_validation(
            Command::new("systemd-analyze")
                .args(["verify", "--man=no"])
                .arg(directory.join("arbitrate-cron.service"))
                .arg(directory.join("arbitrate-cron.timer")),
        );
    } else if cfg!(windows) {
        // Parse the registration script and its sample invocation without executing either.
        let parse = r#"
$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$script = [System.Management.Automation.Language.Parser]::ParseFile(
    $env:ARBITRATE_CRON_TEMPLATE, [ref] $tokens, [ref] $errors
)
if ($errors.Count -ne 0) {
    $errors | ForEach-Object { [Console]::Error.WriteLine($_.Message) }
    exit 1
}
if ($script.ParamBlock.Parameters[0].Name.VariablePath.UserPath -ne 'ArbitrateExe') {
    exit 1
}
$sample = [System.Management.Automation.Language.Parser]::ParseInput(
    $env:ARBITRATE_CRON_SAMPLE, [ref] $tokens, [ref] $errors
)
if ($errors.Count -ne 0) { exit 1 }
$command = $sample.EndBlock.Statements[0].PipelineElements[0]
if ($command.CommandElements[2].Value -ne $env:ARBITRATE_CRON_EXE) { exit 1 }
"#;
        let exe = r"C:\Program Files\O'Brien & Sons\arbitrate.exe";
        let sample = format!(
            "& '.\\register-arbitrate-cron.ps1' -ArbitrateExe '{}'",
            exe.replace('\'', "''")
        );
        assert_validation(
            Command::new("powershell.exe")
                .args([
                    "-NoLogo",
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    parse,
                ])
                .env(
                    "ARBITRATE_CRON_TEMPLATE",
                    directory.join("register-arbitrate-cron.ps1"),
                )
                .env("ARBITRATE_CRON_SAMPLE", sample)
                .env("ARBITRATE_CRON_EXE", exe),
        );
    }
}

#[test]
fn cron_templates_preserve_minute_cadence_and_argument_boundaries() {
    assert!(plist("/a & b/<bin>/arbitrate").contains(
        "<array>\n    <string>/a &amp; b/&lt;bin&gt;/arbitrate</string>\n    <string>cron</string>\n    <string>tick</string>\n  </array>"
    ));
    assert!(PLIST.contains("<string>com.arbitrate.cron</string>"));
    assert!(PLIST.contains("<key>StartInterval</key>\n  <integer>60</integer>"));
    assert!(PLIST.contains("<key>RunAtLoad</key>\n  <true/>"));

    assert!(SERVICE.contains("Type=oneshot"));
    assert!(
        service(r#"/home/A B/bin/"%test$"/arbitrate"#)
            .contains(r#"ExecStart="/home/A B/bin/\"%%test$$\"/arbitrate" cron tick"#)
    );
    assert!(TIMER.contains("OnBootSec=1min"));
    assert!(TIMER.contains("OnUnitActiveSec=1min"));
    assert!(TIMER.contains("WantedBy=timers.target"));

    assert!(
        WINDOWS.contains("New-ScheduledTaskAction -Execute $ArbitrateExe -Argument 'cron tick'")
    );
    assert!(WINDOWS.contains("-RepetitionInterval (New-TimeSpan -Minutes 1)"));
    assert!(WINDOWS.contains("-LogonType Interactive"));
    assert!(WINDOWS.contains("-MultipleInstances IgnoreNew"));
    assert!(WINDOWS.contains("Register-ScheduledTask -TaskName $TaskName"));
    assert!(!WINDOWS.contains("-Force"));

    let root = support::TempRoot::new("cron-templates");
    let exe = if cfg!(target_os = "linux") {
        let bin = root.path.join("bin with spaces & 100%");
        fs::create_dir(&bin).unwrap();
        let exe = bin.join("arbitrate");
        fs::copy(env!("CARGO_BIN_EXE_arbitrate"), &exe).unwrap();
        exe.to_str().unwrap().to_owned()
    } else {
        "/Applications/Fixture & Tools/arbitrate".into()
    };
    for (name, contents) in [
        ("com.arbitrate.cron.plist", plist(&exe)),
        ("arbitrate-cron.service", service(&exe)),
        ("arbitrate-cron.timer", TIMER.to_owned()),
        ("register-arbitrate-cron.ps1", WINDOWS.to_owned()),
    ] {
        fs::write(root.path.join(name), contents).unwrap();
    }
    validate_native(&root.path);
}
