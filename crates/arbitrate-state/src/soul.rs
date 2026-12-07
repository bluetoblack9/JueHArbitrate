mod maintenance;
mod merge;
mod tokens;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use arbitrate_core::frontmatter;
use arbitrate_core::paths::Paths;
use serde::{Deserialize, Serialize};

use crate::fs_atomic::atomic_write_bytes;

pub use maintenance::{PendingEvaluation, evaluate_pending};
pub use merge::{
    format_l_candidates_markdown, levenshtein_chars, merge_into_l, parse_l_markdown,
    trait_similarity,
};
pub use tokens::{
    estimate_tokens, is_bullet_line, truncate_markdown_bullets, truncate_soul_stable,
};

pub const SCHEMA_VERSION: u32 = 1;
pub const MAX_SOUL_TOKENS: usize = 450;
pub const TRUNC_NOTICE_BUDGET: usize = 15;
pub const MAX_PENDING_TOKENS: usize = 2000;
pub const MERGE_SIMILARITY_THRESHOLD: f64 = 0.55;
pub const PROMOTE_SOURCE_THRESHOLD: usize = 3;
pub const PROMOTE_MIN_AGE_SECS: i64 = 14 * 86_400;
pub const PENDING_EXPIRY_SECS: i64 = 30 * 86_400;
pub const TRUNCATION_NOTICE: &str = "… *(truncated — soul.md exceeds token budget)*";

#[derive(Debug)]
pub enum SoulError {
    MissingFrontmatter(PathBuf),
    UnterminatedFrontmatter(PathBuf),
    MissingSchemaVersion(PathBuf),
    InvalidSchemaVersion { path: PathBuf, found: String },
    InvalidUpdatedAt { path: PathBuf, found: String },
    Io { path: PathBuf, source: io::Error },
}

impl std::fmt::Display for SoulError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingFrontmatter(path) => write!(f, "{}: missing frontmatter", path.display()),
            Self::UnterminatedFrontmatter(path) => {
                write!(f, "{}: unterminated frontmatter", path.display())
            }
            Self::MissingSchemaVersion(path) => {
                write!(f, "{}: missing schema_version", path.display())
            }
            Self::InvalidSchemaVersion { path, found } => {
                write!(
                    f,
                    "{}: unsupported schema_version {found:?}",
                    path.display()
                )
            }
            Self::InvalidUpdatedAt { path, found } => {
                write!(f, "{}: invalid updated_at {found:?}", path.display())
            }
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for SoulError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Soul {
    pub path: PathBuf,
    pub schema_version: u32,
    pub updated_at: i64,
    pub stable: String,
    pub pending: String,
    pub raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LCandidate {
    pub trait_text: String,
    #[serde(default)]
    pub why: String,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_seen: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
}

impl Soul {
    pub fn empty(path: PathBuf) -> Self {
        Self {
            path,
            schema_version: SCHEMA_VERSION,
            updated_at: 0,
            stable: String::new(),
            pending: String::new(),
            raw: String::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, SoulError> {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::empty(path.to_path_buf()));
            }
            Err(source) => {
                return Err(SoulError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        let parsed = frontmatter::split(raw.as_bytes()).map_err(|err| match err {
            frontmatter::FrontmatterError::NoFrontmatter
            | frontmatter::FrontmatterError::EmptyAfterOpener => {
                SoulError::MissingFrontmatter(path.to_path_buf())
            }
            frontmatter::FrontmatterError::Unterminated => {
                SoulError::UnterminatedFrontmatter(path.to_path_buf())
            }
        })?;
        let schema_text = parsed
            .scalars
            .get("schema_version")
            .ok_or_else(|| SoulError::MissingSchemaVersion(path.to_path_buf()))?;
        let schema_version = schema_text
            .parse::<u32>()
            .ok()
            .filter(|v| *v == SCHEMA_VERSION)
            .ok_or_else(|| SoulError::InvalidSchemaVersion {
                path: path.to_path_buf(),
                found: schema_text.clone(),
            })?;
        let updated_at = match parsed.scalars.get("updated_at") {
            None => 0,
            Some(value) => value
                .parse::<i64>()
                .map_err(|_| SoulError::InvalidUpdatedAt {
                    path: path.to_path_buf(),
                    found: value.clone(),
                })?,
        };
        let body =
            raw_body(&raw).ok_or_else(|| SoulError::UnterminatedFrontmatter(path.to_path_buf()))?;
        let sections = split_markdown_sections(&body);
        Ok(Self {
            path: path.to_path_buf(),
            schema_version,
            updated_at,
            stable: sections.section_body(&body, Section::Stable),
            pending: sections.section_body(&body, Section::Pending),
            raw,
        })
    }

    pub fn load_from_paths(paths: &Paths) -> Result<Self, SoulError> {
        Self::load(&paths.soul())
    }

    pub fn save(&self) -> Result<(), SoulError> {
        atomic_write_bytes(&self.path, self.raw.as_bytes(), true).map_err(|source| SoulError::Io {
            path: self.path.clone(),
            source,
        })
    }

    pub fn set_sections(&mut self, stable: &str, pending: &str, now: i64) {
        let mut body = if self.raw.is_empty() {
            "\n# User profile\n\n".to_owned()
        } else {
            raw_body(&self.raw).unwrap_or_default()
        };
        let sections = split_markdown_sections(&body);
        let mut targets = Vec::new();
        if let Some((start, _, _)) = sections.stable {
            targets.push((start, Section::Stable, stable));
        }
        if let Some((start, _, _)) = sections.pending {
            targets.push((start, Section::Pending, pending));
        }
        targets.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, section, value) in targets {
            body = replace_section(&body, &sections, section, value);
        }
        if sections.stable.is_none() {
            body = append_section(&body, "Stable", stable);
        }
        if sections.pending.is_none() {
            body = append_section(&body, "Pending", pending);
        }
        self.schema_version = SCHEMA_VERSION;
        self.updated_at = now;
        self.stable = stable.trim().to_owned();
        self.pending = pending.trim().to_owned();
        self.raw = format!("---\nschema_version: 1\nupdated_at: {now}\n---\n{body}");
    }

    pub fn stable_for_prompt(&self) -> String {
        truncate_soul_stable(&self.stable)
    }

    pub fn apply_maintenance(
        &mut self,
        promoted: &[LCandidate],
        kept: &[LCandidate],
        now: i64,
    ) -> Result<(), SoulError> {
        let promoted_markdown = format_l_candidates_markdown(promoted);
        let mut stable = self.stable.clone();
        if !promoted_markdown.is_empty() {
            if !stable.trim().is_empty() {
                stable = format!("{}\n\n{}", stable.trim_end(), promoted_markdown);
            } else {
                stable = promoted_markdown;
            }
        }
        let pending = format_l_candidates_markdown(kept);
        let mut updated = self.clone();
        updated.set_sections(&stable, &pending, now);
        updated.save()?;
        *self = updated;
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Stable,
    Pending,
    Other,
}

struct Sections {
    stable: Option<(usize, usize, usize)>,
    pending: Option<(usize, usize, usize)>,
}

impl Sections {
    fn section_body(&self, body: &str, section: Section) -> String {
        let Some((_, body_start, end)) = (match section {
            Section::Stable => self.stable,
            Section::Pending => self.pending,
            Section::Other => None,
        }) else {
            return String::new();
        };
        body[body_start..end].trim().to_owned()
    }
}

fn split_markdown_sections(body: &str) -> Sections {
    let mut headings = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let normalized = line.trim_end_matches(['\n', '\r']);
        let trimmed = normalized.trim_start();
        if let Some((ch, min_len)) = fence {
            if is_fence_close(trimmed, ch, min_len) {
                fence = None;
            }
        } else if let Some((ch, len)) = fence_open(trimmed) {
            fence = Some((ch, len));
        } else if is_section_heading(normalized, "Stable") {
            headings.push((
                Section::Stable,
                offset,
                offset + line.len(),
                normalized.len(),
            ));
        } else if is_section_heading(normalized, "Pending") {
            headings.push((
                Section::Pending,
                offset,
                offset + line.len(),
                normalized.len(),
            ));
        } else if normalized.starts_with("## ") {
            headings.push((
                Section::Other,
                offset,
                offset + line.len(),
                normalized.len(),
            ));
        }
        offset += line.len();
    }
    let mut sections = Sections {
        stable: None,
        pending: None,
    };
    for (idx, (kind, start, body_start, _)) in headings.iter().enumerate() {
        let end = headings.get(idx + 1).map_or(body.len(), |h| h.1);
        let slot = match kind {
            Section::Stable => &mut sections.stable,
            Section::Pending => &mut sections.pending,
            Section::Other => continue,
        };
        if slot.is_none() {
            *slot = Some((*start, *body_start, end));
        }
    }
    sections
}

fn is_section_heading(line: &str, name: &str) -> bool {
    let Some(tail) = line.strip_prefix("## ") else {
        return false;
    };
    let Some(rest) = tail.strip_prefix(name) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with(char::is_whitespace)
        || rest.starts_with('(')
        || rest.starts_with('（')
}

fn fence_open(line: &str) -> Option<(char, usize)> {
    let ch = line.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let len = line.chars().take_while(|c| *c == ch).count();
    if len < 3 || (ch == '`' && line[len..].contains('`')) {
        return None;
    }
    Some((ch, len))
}

fn is_fence_close(line: &str, ch: char, min_len: usize) -> bool {
    let len = line.chars().take_while(|c| *c == ch).count();
    len >= min_len && line[len..].trim().is_empty()
}

fn replace_section(body: &str, sections: &Sections, section: Section, value: &str) -> String {
    let Some((start, body_start, end)) = (match section {
        Section::Stable => sections.stable,
        Section::Pending => sections.pending,
        Section::Other => None,
    }) else {
        return body.to_owned();
    };
    let mut heading = body[start..body_start].to_owned();
    let suffix = &body[end..];
    let value = value.trim();
    let newline = if heading.ends_with("\r\n") || body.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if !heading.ends_with('\n') {
        heading.push_str(newline);
    }
    let sep = if suffix.is_empty() {
        newline
    } else if newline == "\r\n" {
        "\r\n\r\n"
    } else {
        "\n\n"
    };
    format!(
        "{}{}{}{}{}",
        &body[..start],
        heading,
        if value.is_empty() {
            String::new()
        } else {
            format!("{value}{newline}")
        },
        sep,
        suffix
    )
}

fn append_section(body: &str, name: &str, value: &str) -> String {
    let mut output = body.to_owned();
    if !output.is_empty() && !output.ends_with('\n') {
        output.push('\n');
    }
    if !output.ends_with("\n\n") {
        output.push('\n');
    }
    output.push_str("## ");
    output.push_str(name);
    output.push_str("\n\n");
    output.push_str(value.trim());
    output.push('\n');
    output
}

fn raw_body(raw: &str) -> Option<String> {
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut offset = 0;
    let mut opener = false;
    for line in text.split_inclusive('\n') {
        let normalized = line.trim_end_matches(['\n', '\r']);
        if !opener {
            if normalized.is_empty() || normalized.chars().all(|ch| ch == ' ') {
                offset += line.len();
                continue;
            }
            if !normalized.trim_start_matches(' ').starts_with("---") {
                return None;
            }
            opener = true;
        } else if normalized == "---" {
            return Some(text[offset + line.len()..].to_owned());
        }
        offset += line.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_estimation_and_bullet_detection_follow_boundaries() {
        assert_eq!(estimate_tokens("abcd界界"), 1);
        assert_eq!(estimate_tokens("界界界"), 1);
        assert!(is_bullet_line("- item"));
        assert!(is_bullet_line("+ item"));
        assert!(!is_bullet_line("  - continuation"));
        assert!(!is_bullet_line("*item"));
    }

    #[test]
    fn truncation_keeps_complete_bullet_blocks() {
        let markdown = format!("- short entry\n  - detail\n\n- {}", "large ".repeat(500));
        let truncated = truncate_soul_stable(&markdown);
        assert!(truncated.contains("- short entry\n  - detail"));
        assert!(!truncated.contains("- large"));
        assert!(truncated.contains(TRUNCATION_NOTICE));
        assert!(estimate_tokens(&truncated) <= MAX_SOUL_TOKENS);
    }

    #[test]
    fn truncation_reserves_the_actual_notice_without_cutting_a_bullet() {
        let markdown = format!("- {}\n- {}", "x".repeat(154), "y".repeat(180));
        assert_eq!(
            truncate_markdown_bullets(&markdown, 40, 0),
            TRUNCATION_NOTICE
        );
    }

    #[test]
    fn candidate_markdown_has_exact_template_and_round_trips() {
        let candidate = LCandidate {
            trait_text: "prefers explicit errors".to_owned(),
            why: "seen in reviews".to_owned(),
            sources: vec!["zeta".to_owned(), "alpha".to_owned(), "zeta".to_owned()],
            first_seen: Some(0),
            last_seen: Some(86_400),
        };
        let rendered = format_l_candidates_markdown(std::slice::from_ref(&candidate));
        assert_eq!(
            rendered,
            "- **prefers explicit errors**\n  - 来源 / why: seen in reviews\n  - sources: alpha, zeta\n  - 首次观察：1970-01-01\n  - 最近确认：1970-01-02"
        );
        let mut canonical = candidate;
        canonical.sources = vec!["alpha".to_owned(), "zeta".to_owned()];
        assert_eq!(parse_l_markdown(&rendered), vec![canonical]);
    }

    #[test]
    fn character_distance_and_word_similarity_are_stable() {
        assert_eq!(levenshtein_chars("kitten", "sitting"), 3);
        assert_eq!(levenshtein_chars("猫狗", "猫猫"), 1);
        assert!(
            (trait_similarity(
                "prefers explicit error handling",
                "prefers explicit handling"
            ) - 0.75)
                .abs()
                < f64::EPSILON
        );
        assert!((trait_similarity("中文偏好", "中文习惯") - 0.5).abs() < f64::EPSILON);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "arbitrate-soul-unit-{label}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inline_backtick_span_before_headings_does_not_hide_or_duplicate_sections() {
        let dir = TempDir::new("inline-fence");
        let path = dir.0.join("soul.md");
        fs::write(
            &path,
            "---\nschema_version: 1\nupdated_at: 10\n---\n\n```cargo test```\n\n## Stable\n\n- old stable\n\n## Pending\n\n- old pending\n",
        )
        .unwrap();

        let mut soul = Soul::load(&path).unwrap();
        assert_eq!(soul.stable, "- old stable");
        assert_eq!(soul.pending, "- old pending");

        soul.set_sections("- new stable", "- new pending", 20);
        assert_eq!(soul.raw.matches("## Stable").count(), 1);
        assert_eq!(soul.raw.matches("## Pending").count(), 1);
        assert!(soul.raw.contains("```cargo test```"));
        soul.save().unwrap();

        let reloaded = Soul::load(&path).unwrap();
        assert_eq!(reloaded.stable, "- new stable");
        assert_eq!(reloaded.pending, "- new pending");
    }

    #[test]
    fn leading_spaces_before_frontmatter_opener_round_trip() {
        let dir = TempDir::new("leading-spaces");
        let path = dir.0.join("soul.md");
        fs::write(
            &path,
            "  ---\nschema_version: 1\nupdated_at: 10\n---\n\n# Intro\n\n## Stable\n\n- trait\n\n## Pending\n\n- cand\n",
        )
        .unwrap();

        let mut soul = Soul::load(&path).unwrap();
        assert_eq!(soul.schema_version, SCHEMA_VERSION);
        assert_eq!(soul.updated_at, 10);
        assert_eq!(soul.stable, "- trait");
        assert_eq!(soul.pending, "- cand");

        soul.set_sections("- updated", "- kept", 20);
        assert!(soul.raw.contains("# Intro"));
        soul.save().unwrap();

        let reloaded = Soul::load(&path).unwrap();
        assert_eq!(reloaded.updated_at, 20);
        assert_eq!(reloaded.stable, "- updated");
        assert_eq!(reloaded.pending, "- kept");
    }

    #[test]
    fn incoming_stable_with_unclosed_fence_does_not_duplicate_pending() {
        let dir = TempDir::new("unclosed-fence");
        let path = dir.0.join("soul.md");
        fs::write(
            &path,
            "---\nschema_version: 1\nupdated_at: 10\n---\n\n# User profile\n\n## Stable\n\n- old\n\n## Pending\n\n- old pending\n",
        )
        .unwrap();

        let mut soul = Soul::load(&path).unwrap();
        soul.set_sections("```rust\nunclosed fence", "- kept pending", 20);
        assert_eq!(soul.raw.matches("## Stable").count(), 1);
        assert_eq!(soul.raw.matches("## Pending").count(), 1);
        assert!(soul.raw.contains("## Pending\n- kept pending\n"));
    }

    #[test]
    fn load_missing_from_paths_empty_preamble_and_save_parent_dirs() {
        let dir = TempDir::new("lifecycle");
        let missing = dir.0.join("missing.md");
        assert_eq!(Soul::load(&missing).unwrap(), Soul::empty(missing));

        let paths = Paths::from_root(dir.0.join("state"));
        let empty_from_paths = Soul::load_from_paths(&paths).unwrap();
        assert_eq!(empty_from_paths, Soul::empty(paths.soul()));

        let nested = dir.0.join("nested/dir/soul.md");
        let mut soul = Soul::empty(nested.clone());
        soul.set_sections("- stable item", "- pending item", 42);
        assert!(soul.raw.contains("# User profile"));
        soul.save().unwrap();
        assert!(nested.exists());

        let loaded = Soul::load_from_paths(&Paths::from_root(dir.0.join("state")));
        assert!(loaded.is_ok());

        fs::create_dir_all(paths.soul().parent().unwrap()).unwrap();
        fs::write(
            paths.soul(),
            "---\nschema_version: 1\nupdated_at: 5\n---\n\n## Stable\n- from paths\n",
        )
        .unwrap();
        let via_paths = Soul::load_from_paths(&paths).unwrap();
        assert_eq!(via_paths.stable, "- from paths");
        assert_eq!(via_paths.updated_at, 5);
    }

    #[test]
    fn load_returns_unterminated_frontmatter_error() {
        let dir = TempDir::new("unterminated");
        let path = dir.0.join("soul.md");
        fs::write(&path, "---\nschema_version: 1\nupdated_at: 10\n").unwrap();
        assert!(matches!(
            Soul::load(&path),
            Err(SoulError::UnterminatedFrontmatter(found)) if found == path
        ));
    }

    #[test]
    fn backtick_code_fence_hides_stable_heading_inside_fence() {
        let dir = TempDir::new("backtick-fence");
        let path = dir.0.join("soul.md");
        fs::write(
            &path,
            "---\nschema_version: 1\n---\n\n```md\n## Stable\n- fake stable\n```\n\n## Stable\n\n- real stable\n",
        )
        .unwrap();
        let soul = Soul::load(&path).unwrap();
        assert_eq!(soul.stable, "- real stable");
    }

    #[test]
    fn token_estimation_bullets_and_stable_truncation_edge_cases() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcdefgh"), 2);
        assert_eq!(estimate_tokens("界界界界界界"), 2);
        assert_eq!(estimate_tokens("abcd界界界"), 2);

        assert!(is_bullet_line("* item"));
        assert!(!is_bullet_line("-hello"));
        assert!(!is_bullet_line("plain text"));
        assert!(!is_bullet_line(""));
        assert!(!is_bullet_line("# heading"));

        assert_eq!(truncate_soul_stable(""), "");
        let under_limit = "- concise preference";
        assert_eq!(truncate_soul_stable(under_limit), under_limit);

        let with_preamble = format!(
            "User profile preamble.\n\n- kept trait\n  - nested sub-bullet\n- {}",
            "overflow ".repeat(500)
        );
        let truncated = truncate_soul_stable(&with_preamble);
        assert!(truncated.starts_with("User profile preamble."));
        assert!(truncated.contains("- kept trait\n  - nested sub-bullet"));
        assert!(!truncated.contains("overflow"));
        assert!(truncated.contains(TRUNCATION_NOTICE));
        assert!(estimate_tokens(&truncated) <= MAX_SOUL_TOKENS);
    }

    #[test]
    fn evaluate_pending_and_apply_maintenance_enforce_thresholds() {
        let now = 2_000_000_000;
        let markdown = format_l_candidates_markdown(&[
            LCandidate {
                trait_text: "session excluded".to_owned(),
                why: String::new(),
                sources: vec![
                    "proj-a".to_owned(),
                    "proj-b".to_owned(),
                    "session:s1".to_owned(),
                    "session:s2".to_owned(),
                ],
                first_seen: Some(now - 20 * 86_400),
                last_seen: Some(now - 86_400),
            },
            LCandidate {
                trait_text: "too young".to_owned(),
                why: String::new(),
                sources: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
                first_seen: Some(now - 13 * 86_400),
                last_seen: Some(now - 86_400),
            },
            LCandidate {
                trait_text: "too few sources".to_owned(),
                why: String::new(),
                sources: vec!["a".to_owned(), "b".to_owned()],
                first_seen: Some(now - 20 * 86_400),
                last_seen: Some(now - 86_400),
            },
        ]);
        let eval = evaluate_pending(&markdown, now);
        assert!(eval.promoted.is_empty());
        assert_eq!(eval.kept.len(), 3);
        assert!(eval.dropped.is_empty());

        let dir = TempDir::new("maintenance-empty");
        let path = dir.0.join("soul.md");
        let mut soul = Soul::empty(path.clone());
        let promoted = LCandidate {
            trait_text: "promoted from empty".to_owned(),
            why: "confirmed".to_owned(),
            sources: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            first_seen: Some(now - 14 * 86_400),
            last_seen: Some(now),
        };
        soul.apply_maintenance(&[promoted], &eval.kept, now)
            .unwrap();
        assert!(soul.stable.starts_with("- **promoted from empty**"));
        let reloaded = Soul::load(&path).unwrap();
        assert_eq!(reloaded.stable, soul.stable);
        assert_eq!(reloaded.pending, soul.pending);
    }

    #[test]
    fn merge_into_l_handles_empty_similar_sorting_and_budget_cap() {
        let single = LCandidate {
            trait_text: "prefers explicit error handling".to_owned(),
            why: "seen in PR".to_owned(),
            sources: vec!["alpha".to_owned()],
            first_seen: Some(10 * 86_400),
            last_seen: Some(20 * 86_400),
        };
        assert_eq!(
            merge_into_l("", std::slice::from_ref(&single)),
            format_l_candidates_markdown(std::slice::from_ref(&single))
        );
        let verbatim = "untouched existing markdown\n- custom";
        assert_eq!(merge_into_l(verbatim, &[]), verbatim);

        let existing = format_l_candidates_markdown(std::slice::from_ref(&single));
        let incoming_similar = LCandidate {
            trait_text: "prefers explicit handling".to_owned(),
            why: "seen in review".to_owned(),
            sources: vec!["beta".to_owned()],
            first_seen: Some(5 * 86_400),
            last_seen: Some(25 * 86_400),
        };
        let merged = merge_into_l(&existing, &[incoming_similar]);
        let parsed = parse_l_markdown(&merged);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].trait_text, "prefers explicit error handling");
        assert_eq!(parsed[0].why, "seen in PR; seen in review");
        assert_eq!(parsed[0].sources, ["alpha", "beta"]);
        assert_eq!(parsed[0].first_seen, Some(5 * 86_400));
        assert_eq!(parsed[0].last_seen, Some(25 * 86_400));

        let sorted = merge_into_l(
            "",
            &[
                LCandidate {
                    trait_text: "zulu".to_owned(),
                    why: String::new(),
                    sources: vec!["s1".to_owned()],
                    first_seen: None,
                    last_seen: None,
                },
                LCandidate {
                    trait_text: "alpha".to_owned(),
                    why: String::new(),
                    sources: vec!["s1".to_owned()],
                    first_seen: None,
                    last_seen: None,
                },
                LCandidate {
                    trait_text: "longer trait".to_owned(),
                    why: String::new(),
                    sources: vec!["s1".to_owned()],
                    first_seen: None,
                    last_seen: None,
                },
                LCandidate {
                    trait_text: "two".to_owned(),
                    why: String::new(),
                    sources: vec!["s1".to_owned(), "s2".to_owned()],
                    first_seen: None,
                    last_seen: None,
                },
            ],
        );
        let order: Vec<_> = parse_l_markdown(&sorted)
            .into_iter()
            .map(|c| c.trait_text)
            .collect();
        assert_eq!(order, ["two", "longer trait", "alpha", "zulu"]);

        let oversized: Vec<_> = (0..100)
            .map(|i| {
                let words = (0..15)
                    .map(|j| format!("t{i}_{j}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                LCandidate {
                    trait_text: format!("c{i:03} {words}"),
                    why: format!("rationale_{i:03}"),
                    sources: vec![format!("src-{i:03}")],
                    first_seen: Some(0),
                    last_seen: Some(86_400),
                }
            })
            .collect();
        let capped = merge_into_l("", &oversized);
        assert!(capped.contains(TRUNCATION_NOTICE));
        assert!(estimate_tokens(&capped) <= MAX_PENDING_TOKENS);
    }
}
