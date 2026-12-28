//! Shared, best-effort guard for unattended shell commands.

use arbitrate_tools::tools::bash::CommandGuard;
use regex::Regex;
use std::sync::{Arc, LazyLock};

static PATTERNS: LazyLock<[(Regex, &str); 4]> = LazyLock::new(|| {
    [
        (
            r"(?-u:\b)git[ \t\n\f\r]+push(?-u:\b)",
            "autopilot runs unattended and does not push — leave local commits for review",
        ),
        (
            r"(?-u:\b)git[ \t\n\f\r]+remote[ \t\n\f\r]+(?:add|set-url|rename|remove|set-head)(?-u:\b)",
            "autopilot may not change git remotes",
        ),
        (
            r"(?-u:\b)gh[ \t\n\f\r]+(?:pr|repo|release)[ \t\n\f\r]+(?:create|merge|close|edit|delete|ready)(?-u:\b)",
            "autopilot does not open/merge PRs or change repos — leave local commits for review",
        ),
        (
            r"(?-u:\b)gh[ \t\n\f\r]+api(?-u:\b)",
            "autopilot may not call the GitHub API",
        ),
    ]
    .map(|(pattern, reason)| (Regex::new(pattern).expect("constant guard pattern"), reason))
});

/// Checks the listed remote mutations before Bash dispatches any command.
pub fn command_guard() -> CommandGuard {
    Arc::new(|command| {
        PATTERNS
            .iter()
            .find_map(|(pattern, reason)| pattern.is_match(command).then(|| (*reason).to_owned()))
    })
}
