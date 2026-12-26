//! Slash command metadata shared by lookup, completion, and help.

use crate::filepicker::MenuCommand;

pub struct Command {
    /// Canonical name used to dispatch this command, including the leading slash.
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub usage: &'static str,
    pub description: &'static str,
    pub idle: bool,
    pub picker: Option<&'static str>,
    pub(crate) verbs: &'static [(&'static str, &'static str)],
}

const fn command(name: &'static str, usage: &'static str, description: &'static str) -> Command {
    Command {
        name,
        aliases: &[],
        usage,
        description,
        idle: false,
        picker: None,
        verbs: &[],
    }
}

pub(crate) const ALL: &[Command] = &[
    Command {
        aliases: &["/?"],
        picker: Some("help-topic"),
        ..command(
            "/help",
            "/help [all|commands|keys|about]",
            "Open the help overlay.",
        )
    },
    command(
        "/keys",
        "/keys",
        "Show the active key bindings and user overrides.",
    ),
    Command {
        aliases: &["/new"],
        idle: true,
        ..command(
            "/clear",
            "/clear",
            "Start a new conversation and clear the screen.",
        )
    },
    Command {
        picker: Some("model"),
        ..command(
            "/model",
            "/model [id|refresh]",
            "Switch models or refresh the OpenCode Go catalogue.",
        )
    },
    Command {
        aliases: &["/quit", "/q"],
        ..command(
            "/exit",
            "/exit",
            "Save the current session and quit arbitrate.",
        )
    },
    Command {
        picker: Some("effort"),
        ..command(
            "/effort",
            "/effort [off|high|max]",
            "Set the DeepSeek reasoning effort for this session.",
        )
    },
    command(
        "/yolo",
        "/yolo",
        "Toggle automatic permission approval for this session.",
    ),
    command("/plan", "/plan", "Toggle plan mode for this session."),
    command(
        "/goal",
        "/goal [<condition>|clear]",
        "Show goal status. Goal execution is planned for M4.",
    ),
    Command {
        picker: Some("review"),
        ..command(
            "/review",
            "/review [branch]",
            "Review changes using quick mode.",
        )
    },
    command(
        "/code-review",
        "/code-review [quick|thorough] [--fix] [--comment] [branch]",
        "Review changes at a chosen effort. Optionally plan fixes or post PR comments.",
    ),
    Command {
        idle: true,
        ..command(
            "/branch",
            "/branch",
            "Fork this session into a new session with the same history.",
        )
    },
    Command {
        idle: true,
        ..command(
            "/compact",
            "/compact",
            "Summarize conversation history to free context space.",
        )
    },
    Command {
        idle: true,
        ..command(
            "/distill",
            "/distill [--dry-run]",
            "Review extracted memories and skill drafts. Dry run previews skill drafts.",
        )
    },
    Command {
        picker: Some("skill-verb"),
        verbs: &[
            ("use", "Invoke a loaded skill with an optional task"),
            ("list", "Show loaded skills and their sources"),
            ("status", "Show details for one skill"),
            ("stats", "Show historical skill use"),
            (
                "install",
                "Install a skill from a local path or remote source",
            ),
            ("update", "Refresh installed skills"),
            ("uninstall", "Remove an installed skill"),
            ("drafts", "Review skill drafts"),
            ("help", "Show skill CLI help"),
        ],
        ..command(
            "/skill",
            "/skill <verb> [args]",
            "Use or manage skills and drafts.",
        )
    },
    command(
        "/skills",
        "/skills [--used]",
        "List loaded skills or skills used in this session.",
    ),
    Command {
        picker: Some("subcmd:/memory"),
        verbs: &[
            ("list", "List entries with their scope and age"),
            ("show", "Show the full text of an entry"),
            ("search", "Search entries by substring"),
            ("archive", "Retire an entry"),
        ],
        ..command(
            "/memory",
            "/memory <verb> [args]",
            "List, show, search, or archive project memory.",
        )
    },
    Command {
        picker: Some("subcmd:/hooks"),
        verbs: &[
            ("list", "List configured hooks and their events"),
            ("check", "Validate hook scripts"),
            ("trust", "Trust a hook by ID"),
            ("audit", "Show recent hook decisions"),
        ],
        ..command(
            "/hooks",
            "/hooks [list|check|trust|audit]",
            "List, check, trust, or audit shell hooks.",
        )
    },
    Command {
        aliases: &["/s"],
        ..command(
            "/steer",
            "/steer [text]",
            "Interrupt the current response with new or queued instructions.",
        )
    },
    Command {
        idle: true,
        ..command(
            "/setup",
            "/setup",
            "Save an API key for the selected provider.",
        )
    },
    command(
        "/lang",
        "/lang [en|zh]",
        "Show or change the saved interface language. SEEK_LANG overrides it at launch.",
    ),
    command(
        "/diagnose",
        "/diagnose",
        "Show version, environment, and session details for bug reports.",
    ),
    Command {
        idle: true,
        ..command(
            "/upgrade",
            "/upgrade [--force] [--dry-run]",
            "Verify a release and optionally replace the running binary.",
        )
    },
    command(
        "/checkpoints",
        "/checkpoints",
        "List git checkpoints for this session.",
    ),
    command(
        "/agents",
        "/agents [--all|types]",
        "List subagents for this session (--all for project-wide, types for definitions).",
    ),
    command(
        "/worktrees",
        "/worktrees",
        "List managed Git worktrees, including those from prior sessions.",
    ),
    command(
        "/restore",
        "/restore [last|<turn>] [--force]",
        "Restore files from a git checkpoint while keeping HEAD in place.",
    ),
    command(
        "/undo",
        "/undo [<path>] [--force]",
        "Undo the most recent recorded file change.",
    ),
    command(
        "/redo",
        "/redo [<path>] [--force]",
        "Redo the most recently undone file change.",
    ),
];

pub fn lookup(name: &str) -> Option<&'static Command> {
    ALL.iter()
        .find(|command| command.name == name || command.aliases.contains(&name))
}

pub fn menu_commands() -> Vec<MenuCommand> {
    ALL.iter()
        .map(|command| MenuCommand {
            name: command.name.into(),
            aliases: command.aliases.iter().copied().map(String::from).collect(),
            picker: command.picker.map(String::from),
        })
        .collect()
}
