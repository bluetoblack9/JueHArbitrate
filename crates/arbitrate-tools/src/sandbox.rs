//! Three-platform subprocess sandboxing capability matrix and Linux Landlock
//! re-exec trampoline.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod other;

/// Hidden argv[1] sentinel triggering the Linux Landlock trampoline.
pub const TRAMPOLINE_ARG: &str = "__arbitrate_sandbox_landlock_exec";

/// Exit code emitted when the trampoline fails closed.
pub const TRAMPOLINE_FAIL_EXIT_CODE: i32 = 127;

/// Honest OS-level confinement capabilities for the current platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub fs_write: bool,
    pub network_deny: bool,
}

/// Subprocess confinement parameters passed to [`argv`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Options {
    pub writable_dirs: Vec<String>,
    pub allow_network: bool,
}

/// Errors produced while validating or constructing sandboxed invocations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxError {
    InvalidOption(String),
    NetworkConfinementUnsupported,
    PlatformUnsupported,
    TrampolineDecode(String),
    PlatformFailed(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOption(msg) => write!(f, "arbitrate sandbox: invalid option: {msg}"),
            Self::NetworkConfinementUnsupported => f.write_str(
                "arbitrate sandbox: network confinement (allow_network=false) is unsupported on this platform",
            ),
            Self::PlatformUnsupported => {
                f.write_str("arbitrate sandbox: filesystem confinement is unavailable on this platform")
            }
            Self::TrampolineDecode(msg) => {
                write!(f, "arbitrate sandbox: decode trampoline options: {msg}")
            }
            Self::PlatformFailed(msg) => write!(f, "arbitrate sandbox: {msg}"),
        }
    }
}

impl std::error::Error for SandboxError {}

/// Returns the current platform's confinement capabilities.
pub fn capabilities() -> Capabilities {
    #[cfg(target_os = "macos")]
    {
        macos::capabilities()
    }
    #[cfg(target_os = "linux")]
    {
        linux::capabilities()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        other::capabilities()
    }
}

/// Reports whether OS-level filesystem write confinement is available.
pub fn available() -> bool {
    capabilities().fs_write
}

/// Wraps `(program, args)` in the platform sandbox invocation.
///
/// Validates `program` and `opt.writable_dirs` upfront across all platforms.
pub fn argv<S: AsRef<str>>(
    opt: &Options,
    program: &str,
    args: &[S],
) -> Result<(String, Vec<String>), SandboxError> {
    if program.is_empty() {
        return Err(SandboxError::InvalidOption(
            "program cannot be empty".into(),
        ));
    }
    for dir in &opt.writable_dirs {
        if dir.is_empty() {
            return Err(SandboxError::InvalidOption(
                "writable_dirs cannot contain an empty path".into(),
            ));
        }
    }
    let arg_strings: Vec<String> = args.iter().map(|s| s.as_ref().to_string()).collect();

    #[cfg(target_os = "macos")]
    {
        macos::argv(opt, program, &arg_strings)
    }
    #[cfg(target_os = "linux")]
    {
        linux::argv(opt, program, &arg_strings)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        other::argv(opt, program, &arg_strings)
    }
}

/// Must be called as the very first statement in binaries supporting Linux Landlock
/// trampoline re-exec (including `arbitrate` in M2.4 D1 and `sandbox_trampoline`).
///
/// Returns immediately on normal invocations and on non-Linux targets.
pub fn run_trampoline_if_requested() {
    #[cfg(target_os = "linux")]
    {
        linux::run_trampoline_if_requested();
    }
    #[cfg(target_os = "macos")]
    {
        macos::run_trampoline_if_requested();
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        other::run_trampoline_if_requested();
    }
}

/// Encodes [`Options`] into an argv-safe base64 payload for the Linux trampoline.
pub fn encode_options(opt: &Options) -> Result<String, SandboxError> {
    let json = serde_json::to_vec(opt)
        .map_err(|e| SandboxError::TrampolineDecode(format!("serialize options: {e}")))?;
    Ok(STANDARD_NO_PAD.encode(json))
}

/// Decodes an argv-safe base64 payload back into [`Options`].
pub fn decode_options(encoded: &str) -> Result<Options, SandboxError> {
    let bytes = STANDARD_NO_PAD
        .decode(encoded)
        .map_err(|e| SandboxError::TrampolineDecode(format!("base64 decode: {e}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| SandboxError::TrampolineDecode(format!("json decode: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip_and_invalid_rejected() {
        let opt = Options {
            writable_dirs: vec!["/work/a".into(), "/work/space dir".into()],
            allow_network: true,
        };
        let enc = encode_options(&opt).unwrap();
        assert_eq!(decode_options(&enc).unwrap(), opt);
        assert!(matches!(
            decode_options("not-valid-base64!!!"),
            Err(SandboxError::TrampolineDecode(_))
        ));
    }

    #[test]
    fn argv_rejects_empty_program_and_empty_writable_dir() {
        assert!(matches!(
            argv(&Options::default(), "", &["a"]),
            Err(SandboxError::InvalidOption(_))
        ));
        assert!(matches!(
            argv(
                &Options {
                    writable_dirs: vec![String::new()],
                    allow_network: true,
                },
                "echo",
                &["hi"],
            ),
            Err(SandboxError::InvalidOption(_))
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_profile_shape_and_control_char_rejection() {
        let profile = macos::profile_for(&Options {
            writable_dirs: vec!["/some/dir/".into()],
            allow_network: false,
        })
        .unwrap();
        assert!(profile.contains("(version 1)"));
        assert!(profile.contains("(allow default)"));
        assert!(profile.contains("(deny file-write*)"));
        assert!(profile.contains("(allow file-write*"));
        assert!(profile.contains("(literal \"/dev/null\")"));
        assert!(profile.contains("(deny network*)"));
        assert!(!profile.contains("/some/dir/\""));

        let allow_net = macos::profile_for(&Options {
            writable_dirs: vec!["/some/dir".into()],
            allow_network: true,
        })
        .unwrap();
        assert!(!allow_net.contains("(deny network*)"));

        // Control chars (< 0x20) and DEL (0x7F) rejected to prevent SBPL injection
        for bad in [
            "/tmp/foo\n(allow file-write*)",
            "/tmp/foo\x7fbar",
            "/tmp/a\0b",
        ] {
            let err = macos::profile_for(&Options {
                writable_dirs: vec![bad.into()],
                allow_network: true,
            })
            .unwrap_err();
            assert!(matches!(err, SandboxError::InvalidOption(_)));
        }
    }
}
