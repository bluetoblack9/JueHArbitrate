//! Linux Landlock ABI >= V3 re-exec trampoline subprocess confinement.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use landlock::{
    ABI, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetStatus,
};

use super::{
    Capabilities, Options, SandboxError, TRAMPOLINE_ARG, TRAMPOLINE_FAIL_EXIT_CODE, decode_options,
    encode_options,
};

pub(super) fn capabilities() -> Capabilities {
    let fs_write = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_write(ABI::V3))
        .and_then(|r| r.create())
        .is_ok();
    Capabilities {
        fs_write,
        network_deny: false,
    }
}

pub(super) fn argv(
    opt: &Options,
    program: &str,
    args: &[String],
) -> Result<(String, Vec<String>), SandboxError> {
    // Layer 1 fail-closed: Landlock cannot deny arbitrary outbound network.
    if !opt.allow_network {
        return Err(SandboxError::NetworkConfinementUnsupported);
    }
    if !capabilities().fs_write {
        return Err(SandboxError::PlatformUnsupported);
    }
    let encoded = encode_options(opt)?;
    let self_exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.into_os_string().into_string().ok())
        .unwrap_or_else(|| "/proc/self/exe".to_string());

    let mut out = Vec::with_capacity(args.len() + 4);
    out.push(TRAMPOLINE_ARG.to_string());
    out.push(encoded);
    out.push("--".to_string());
    out.push(program.to_string());
    out.extend(args.iter().cloned());
    Ok((self_exe, out))
}

pub(super) fn run_trampoline_if_requested() {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).and_then(|s| s.to_str()) != Some(TRAMPOLINE_ARG) {
        return;
    }
    if args.len() < 5 || args[3] != "--" {
        eprintln!("arbitrate sandbox: malformed trampoline argv");
        std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
    }
    let Some(encoded) = args[2].to_str() else {
        eprintln!("arbitrate sandbox: non-UTF-8 trampoline options");
        std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
    };
    let opt = match decode_options(encoded) {
        Ok(o) => o,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
        }
    };

    // Layer 2 fail-closed: refuse to exec unconfined if allow_network == false.
    if !opt.allow_network {
        eprintln!(
            "arbitrate sandbox: network confinement (allow_network=false) is unsupported on Linux"
        );
        std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
    }

    if let Err(err) = apply_landlock(&opt) {
        eprintln!("arbitrate sandbox: landlock: {err}");
        std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
    }

    let err = Command::new(&args[4]).args(&args[5..]).exec();
    eprintln!(
        "arbitrate sandbox: exec {:?}: {err}",
        args[4].to_string_lossy()
    );
    std::process::exit(TRAMPOLINE_FAIL_EXIT_CODE);
}

fn apply_landlock(opt: &Options) -> Result<(), String> {
    let write_access = AccessFs::from_write(ABI::V3);
    let file_write_access = write_access & AccessFs::from_file(ABI::V3);

    let mut ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(write_access)
        .map_err(|e| format!("handle_access: {e}"))?
        .create()
        .map_err(|e| format!("create ruleset: {e}"))?;

    let mut dirs: Vec<String> = opt.writable_dirs.clone();
    let tmp = std::env::temp_dir();
    if let Some(tmp_s) = tmp.to_str()
        && !tmp_s.is_empty()
    {
        dirs.push(tmp_s.to_string());
    }

    for dir in dirs {
        if dir.is_empty() || !Path::new(&dir).exists() {
            continue;
        }
        let fd = PathFd::new(&dir).map_err(|e| format!("open writable dir {dir:?}: {e}"))?;
        ruleset = ruleset
            .add_rule(PathBeneath::new(fd, write_access))
            .map_err(|e| format!("add_rule({dir:?}): {e}"))?;
    }

    if Path::new("/dev/null").exists() {
        let fd = PathFd::new("/dev/null").map_err(|e| format!("open /dev/null: {e}"))?;
        ruleset = ruleset
            .add_rule(PathBeneath::new(fd, file_write_access))
            .map_err(|e| format!("add_rule(/dev/null): {e}"))?;
    }

    let status = ruleset
        .restrict_self()
        .map_err(|e| format!("restrict_self: {e}"))?;
    if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
        return Err(format!(
            "landlock not fully enforced (ruleset={:?}, no_new_privs={})",
            status.ruleset, status.no_new_privs
        ));
    }
    Ok(())
}
