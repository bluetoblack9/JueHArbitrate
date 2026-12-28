//! Go-style flag parsing shared by the product entry point and leaf commands.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlagKind {
    Bool,
    String,
    Int,
}

#[derive(Debug, Eq, PartialEq)]
pub enum FlagError {
    Help,
    Invalid(String),
}

#[derive(Debug)]
enum Value {
    Bool(bool),
    String(String),
    Int(i64),
}

#[derive(Debug)]
pub struct FlagParser {
    values: BTreeMap<String, Value>,
    pub positional: Vec<String>,
}

impl FlagParser {
    pub fn parse(args: &[String], specs: &[(&str, FlagKind)]) -> Result<Self, FlagError> {
        Self::parse_with(args, specs, |_, _| Ok(()))
    }

    pub(super) fn parse_with(
        args: &[String],
        specs: &[(&str, FlagKind)],
        mut validate_string: impl FnMut(&str, &str) -> Result<(), String>,
    ) -> Result<Self, FlagError> {
        let mut values = BTreeMap::new();
        let mut args = args.iter().peekable();
        while let Some(&arg) = args.peek() {
            let Some(name) = arg.strip_prefix('-').filter(|name| !name.is_empty()) else {
                break;
            };
            args.next();
            if name == "-" {
                break;
            }
            let name = name.strip_prefix('-').unwrap_or(name);
            if name.starts_with(['-', '=']) {
                return Err(FlagError::Invalid(format!("bad flag syntax: {arg}")));
            }
            let (name, assigned) = match name.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (name, None),
            };
            let Some(&(_, kind)) = specs.iter().find(|(flag, _)| *flag == name) else {
                return Err(match name {
                    "h" | "help" => FlagError::Help,
                    _ => FlagError::Invalid(format!("flag provided but not defined: -{name}")),
                });
            };

            let value = if kind == FlagKind::Bool {
                match assigned {
                    None | Some("1" | "t" | "T" | "true" | "TRUE" | "True") => Value::Bool(true),
                    Some("0" | "f" | "F" | "false" | "FALSE" | "False") => Value::Bool(false),
                    Some(value) => {
                        return Err(FlagError::Invalid(format!(
                            "invalid boolean value {value:?} for -{name}: parse error"
                        )));
                    }
                }
            } else {
                let value = assigned
                    .or_else(|| args.next().map(String::as_str))
                    .ok_or_else(|| {
                        FlagError::Invalid(format!("flag needs an argument: -{name}"))
                    })?;
                match kind {
                    FlagKind::String => {
                        validate_string(name, value).map_err(|reason| {
                            FlagError::Invalid(format!(
                                "invalid value {value:?} for flag -{name}: {reason}"
                            ))
                        })?;
                        Value::String(value.to_owned())
                    }
                    FlagKind::Int => Value::Int(parse_int(value).map_err(|reason| {
                        FlagError::Invalid(format!(
                            "invalid value {value:?} for flag -{name}: {reason}"
                        ))
                    })?),
                    FlagKind::Bool => unreachable!(),
                }
            };
            values.insert(name.to_owned(), value);
        }

        Ok(Self {
            values,
            positional: args.cloned().collect(),
        })
    }

    pub fn explicit(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.values.get(name)? {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn string(&self, name: &str) -> Option<&str> {
        match self.values.get(name)? {
            Value::String(value) => Some(value),
            _ => None,
        }
    }

    pub fn int(&self, name: &str) -> Option<i64> {
        match self.values.get(name)? {
            Value::Int(value) => Some(*value),
            _ => None,
        }
    }
}

fn parse_int(text: &str) -> Result<i64, &'static str> {
    const SYNTAX: &str = "parse error";
    const RANGE: &str = "value out of range";

    let negative = text.starts_with('-');
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let (radix, digits, prefixed) = match unsigned.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &unsigned[2..], true),
        [b'0', b'o' | b'O', ..] => (8, &unsigned[2..], true),
        [b'0', b'b' | b'B', ..] => (2, &unsigned[2..], true),
        [b'0', _, ..] => (8, unsigned, false),
        _ => (10, unsigned, false),
    };
    let limit = i64::MAX as u64 + u64::from(negative);
    let mut magnitude = 0_u64;
    let mut follows_digit = prefixed;
    for character in digits.chars() {
        if character == '_' && follows_digit {
            follows_digit = false;
            continue;
        }
        let digit = character.to_digit(radix).ok_or(SYNTAX)?;
        follows_digit = true;
        magnitude = magnitude
            .checked_mul(u64::from(radix))
            .and_then(|number| number.checked_add(u64::from(digit)))
            .filter(|number| *number <= limit)
            .ok_or(RANGE)?;
    }
    if digits.is_empty() || !follows_digit {
        return Err(SYNTAX);
    }
    // The only magnitude outside i64::MAX is the valid negative endpoint.
    Ok(if negative {
        (magnitude as i64).wrapping_neg()
    } else {
        magnitude as i64
    })
}

/// Move options before positional arguments for commands that allow options after a name.
pub fn flags_first(args: &[String], value_flags: &[&str]) -> Vec<String> {
    let mut flags = Vec::with_capacity(args.len());
    let mut positional = Vec::new();
    let mut args = args.iter();
    let mut terminated = false;
    while let Some(arg) = args.next() {
        let Some(name) = arg.strip_prefix('-').filter(|name| !name.is_empty()) else {
            positional.push(arg.clone());
            continue;
        };
        flags.push(arg.clone());
        let name = name.strip_prefix('-').unwrap_or(name);
        terminated |= arg == "--";
        if value_flags.contains(&name) {
            match args.next() {
                Some(value) => flags.push(value.clone()),
                None if !terminated => {
                    // Keep the missing value visible to the parser.
                    return flags;
                }
                None => {}
            }
        }
    }
    flags.extend(positional);
    flags
}

// These definitions drive parsing, defaults, and usage together.
macro_rules! top_flags {
    ($($name:literal => $field:ident: $kind:ident = $default:expr, $help:literal;)*) => {
        #[derive(Clone, Debug)]
        pub struct Flags {
            pub positional: Vec<String>,
            $(pub $field: top_flags!(@type $kind),)*
            explicit: BTreeSet<String>,
        }

        impl Flags {
            pub fn parse(args: &[String]) -> Result<Self, FlagError> {
                let parser = FlagParser::parse(args, &[$(($name, FlagKind::$kind)),*])?;
                Ok(Self {
                    $($field: top_flags!(@value parser, $name, $kind, $default),)*
                    positional: parser.positional,
                    explicit: parser.values.into_keys().collect(),
                })
            }

            pub fn explicit(&self, name: &str) -> bool {
                self.explicit.contains(name)
            }
        }

        pub(super) const TOP_FLAG_HELP: &[(&str, FlagKind, &str, &str)] = &[
            $(($name, FlagKind::$kind, top_flags!(@default $kind, $default), $help)),*
        ];
    };
    (@type Bool) => { bool };
    (@type Int) => { i64 };
    (@type String) => { String };
    (@default Bool, $value:expr) => { "" };
    (@default Int, $value:expr) => { if $value == 0 { "" } else { stringify!($value) } };
    (@default String, $value:expr) => { $value };
    (@value $parser:ident, $name:literal, Bool, $value:expr) => { $parser.bool($name).unwrap_or($value) };
    (@value $parser:ident, $name:literal, Int, $value:expr) => { $parser.int($name).unwrap_or($value) };
    (@value $parser:ident, $name:literal, String, $value:expr) => { $parser.string($name).unwrap_or($value).to_owned() };
}

top_flags! {
    "p" => prompt: String = "", "prompt text (non-empty text or piped stdin enables print mode)";
    "model" => model: String = "", "model ID (default depends on provider)";
    "max-turns" => max_turns: Int = 200, "safety bound on agent loop iterations";
    "max-tokens" => max_tokens: Int = 0, "completion token cap per call (0 uses the effort-linked default)";
    "auto-continue" => auto_continue: Bool = false, "resume text-only turns without user input";
    "yolo" => yolo: Bool = false, "allow bash and writes outside the working directory without prompting";
    "plan" => plan: Bool = false, "use read-only exploration to produce a plan";
    "json" => json: Bool = false, "emit agent events as JSONL on stdout (implies print mode)";
    "resume" => resume: String = "", "load a saved session by ID (see arbitrate -list)";
    "continue" => cont: Bool = false, "load the most recently updated session";
    "no-save" => no_save: Bool = false, "avoid writing session data to disk";
    "no-suggest" => no_suggest: Bool = false, "disable suggested replies";
    "no-cron-tick" => no_cron_tick: Bool = false, "skip the startup cron tick";
    "list" => list: Bool = false, "list saved sessions and exit";
    "no-project-md" => no_project_md: Bool = false, "skip loading AGENTS.md from the project tree";
    "provider" => provider: String = "", "LLM provider: deepseek, anthropic, openai, gemini, glm, opencode, or compatible";
    "base-url" => base_url: String = "", "base URL for compatible, glm, or opencode";
    "provider-name" => provider_name: String = "Compatible", "display name for the compatible provider";
    "theme" => theme: String = "auto", "color theme: auto, dark, or light";
    "rpc" => rpc: Bool = false, "run a JSON-RPC 2.0 server over stdio";
    "benchmark" => benchmark: String = "", "run a benchmark task (self-hosting or fim-patch)";
    "benchmark-out" => benchmark_out: String = "", "write the benchmark JSON report to a file (default: stdout)";
    "version" => version: Bool = false, "print version info and exit";
    "upgrade" => upgrade: Bool = false, "download the latest release and replace this binary";
    "upgrade-force" => upgrade_force: Bool = false, "allow upgrading a development build";
    "upgrade-dry-run" => upgrade_dry_run: Bool = false, "verify an upgrade without replacing the binary";
    "upgrade-check" => upgrade_check: Bool = false, "check for a newer release";
    "install" => install: Bool = false, "add arbitrate to the user PATH (Windows)";
    "dream" => dream: Bool = false, "scan project memory for candidates to promote";
    "dream-write" => dream_write: Bool = false, "with -dream, append candidates to the Pending section of soul.md";
    "keep-checkpoints" => keep_checkpoints: Bool = false, "preserve file checkpoints across session end";
    "tools" => tools: String = "", "comma-separated tool whitelist (empty uses the default registry, unknown names exit 2)";
}

/// Parse a leaf command's flags and emit the FlagSet diagnostics on stderr.
pub(super) fn parse_leaf(
    args: &[String],
    specs: &[(&str, FlagKind)],
    usage: &str,
) -> Result<FlagParser, String> {
    parse_leaf_to(args, specs, usage, &mut std::io::stderr())
}

#[allow(dead_code)]
pub(super) fn parse_leaf_with(
    args: &[String],
    specs: &[(&str, FlagKind)],
    usage: &str,
    validate_string: impl FnMut(&str, &str) -> Result<(), String>,
) -> Result<FlagParser, String> {
    parse_leaf_with_to(args, specs, usage, &mut std::io::stderr(), validate_string)
}

pub(super) fn parse_leaf_to(
    args: &[String],
    specs: &[(&str, FlagKind)],
    usage: &str,
    stderr: &mut dyn std::io::Write,
) -> Result<FlagParser, String> {
    parse_leaf_with_to(args, specs, usage, stderr, |_, _| Ok(()))
}

pub(super) fn parse_leaf_with_to(
    args: &[String],
    specs: &[(&str, FlagKind)],
    usage: &str,
    stderr: &mut dyn std::io::Write,
    validate_string: impl FnMut(&str, &str) -> Result<(), String>,
) -> Result<FlagParser, String> {
    FlagParser::parse_with(args, specs, validate_string).map_err(|error| {
        let message = match error {
            FlagError::Help => "flag: help requested".to_owned(),
            FlagError::Invalid(message) => {
                let _ = writeln!(stderr, "{message}");
                message
            }
        };
        let _ = write!(stderr, "{usage}");
        message
    })
}
