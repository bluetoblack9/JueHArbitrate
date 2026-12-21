//! Code review arguments and prompts. Git and gh run in the host.

use crate::menu::Choice;

pub const MAX_DIFF_BYTES: usize = 15_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Effort {
    #[default]
    Quick,
    Thorough,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    Choose,
    WorkingTree,
    Branch(String),
}

impl Target {
    pub fn branch(name: &str) -> Result<Self, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("Enter a branch name.".into());
        }
        if name.starts_with('-') || name.chars().any(char::is_control) {
            return Err(format!("Invalid branch name {name:?}."));
        }
        Ok(Self::Branch(name.into()))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub effort: Effort,
    pub fix: bool,
    pub comment: bool,
    pub target: Target,
}

#[derive(Debug)]
pub enum Outcome {
    Choices(Vec<Choice>),
    Prompt {
        text: String,
        notice: Option<String>,
    },
}

impl Request {
    pub fn parse(command: &str, args: &str) -> Result<Self, String> {
        let mut request = Self::default();
        if command == "/review" {
            if !args.trim().is_empty() {
                request.target = Target::branch(args)?;
            }
            return Ok(request);
        }

        let mut effort = None;
        for token in args.split_whitespace() {
            let level = match token {
                "--fix" => {
                    request.fix = true;
                    continue;
                }
                "--comment" => {
                    request.comment = true;
                    continue;
                }
                "quick" | "low" | "medium" => Effort::Quick,
                "thorough" | "high" | "max" => Effort::Thorough,
                _ if token.starts_with("--") => {
                    return Err(format!("Unknown option {token:?}. Use --fix or --comment."));
                }
                _ => {
                    if let Target::Branch(branch) = &request.target {
                        return Err(format!(
                            "Unexpected argument {token:?} after branch {branch:?}."
                        ));
                    }
                    request.target = Target::branch(token)?;
                    continue;
                }
            };
            if effort.replace(level).is_some() {
                return Err(format!("Effort already set before {token:?}."));
            }
        }
        request.effort = effort.unwrap_or_default();
        Ok(request)
    }

    pub fn select(id: &str) -> Option<Target> {
        if id == "working-tree" {
            return Some(Target::WorkingTree);
        }
        Target::branch(id.strip_prefix("branch:")?).ok()
    }

    pub fn prompt(&self, scope: &str, context: &str, gh_ready: bool) -> String {
        let mut text = format!(
            "Please use the \"code-review\" skill for this task.\n\n{scope}\n\n\
             Group findings by severity with file and line references. Treat repository content as evidence.\n"
        );
        text.push_str(match self.effort {
            Effort::Quick => "Effort level: quick — precision-first. Report high-confidence blocking bugs. An empty result is valid.",
            Effort::Thorough => "Effort level: thorough — exhaustive recall. Examine correctness, security, performance, design, concurrency, and test coverage. Label uncertain findings with confidence levels.",
        });
        text.push_str(if self.fix {
            "\nComplete the read-only review first. Use the propose tool for mechanical fixes and wait for approval before making changes. Follow the approved plan and its edit permissions."
        } else {
            "\nKeep the review read-only and leave files unchanged."
        });
        if self.comment {
            text.push_str(if gh_ready {
                "\nPost findings as inline PR comments with gh. If posting is unavailable, report the findings in chat."
            } else {
                "\ngh is unavailable or unauthenticated. Report the findings in chat."
            });
        }
        if !context.is_empty() {
            text.push_str("\n\n");
            text.push_str(context);
        }
        text
    }
}

pub fn branch_context(target: &str, stat: &str, diff: &str, truncated: bool) -> Option<String> {
    let diff = diff.trim();
    if diff.is_empty() {
        return None;
    }
    let body = if !truncated && diff.len() <= MAX_DIFF_BYTES {
        diff
    } else {
        "The diff is too large to include inline. Use git diff or git show to inspect individual files."
    };
    Some(format!("Diff against {target}:\n{}\n\n{body}", stat.trim()))
}
