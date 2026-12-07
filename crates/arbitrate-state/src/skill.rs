//! Skill parsing and discovery across the project, user, and embedded tiers.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt::{self, Write};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::{fs, io};

use arbitrate_core::frontmatter::{FrontmatterError, split};
use arbitrate_core::paths::{Paths, ROOT_DIR_NAME};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

pub const INSTALL_SIDECAR_NAME: &str = ".install.json";
pub const INSTALL_SCHEMA_VERSION: u32 = 1;
pub const SOURCE_LABEL_PROJECT: &str = "project .arbitrate";
pub const SOURCE_LABEL_USER: &str = "user ~/.arbitrate";
pub const SOURCE_LABEL_BUILTIN: &str = "builtin";

const BUILTINS: &[(&str, &[u8])] = &[
    (
        "code-review",
        include_bytes!("../../../assets/builtin-skills/code-review.md"),
    ),
    (
        "dual-model",
        include_bytes!("../../../assets/builtin-skills/dual-model.md"),
    ),
    (
        "go-test-runner",
        include_bytes!("../../../assets/builtin-skills/go-test-runner.md"),
    ),
    (
        "plan-mode",
        include_bytes!("../../../assets/builtin-skills/plan-mode.md"),
    ),
];

pub fn is_valid_skill_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        && bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Debug)]
pub enum SkillError {
    Frontmatter {
        source: String,
        err: FrontmatterError,
    },
    MissingName {
        source: String,
    },
    InvalidName {
        source: String,
        name: String,
    },
    MissingDescription {
        source: String,
    },
    InvalidInstallSidecar {
        path: PathBuf,
        detail: String,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for SkillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frontmatter { source, err } => write!(f, "skill {source}: {err}"),
            Self::MissingName { source } => write!(f, "skill {source}: frontmatter missing `name`"),
            Self::InvalidName { source, name } => write!(
                f,
                "skill {source}: name {name:?} must be kebab-case ([a-z][a-z0-9-]*)"
            ),
            Self::MissingDescription { source } => {
                write!(f, "skill {source}: frontmatter missing `description`")
            }
            Self::InvalidInstallSidecar { path, detail } => {
                write!(
                    f,
                    "skills: {}: invalid install sidecar: {detail}",
                    path.display()
                )
            }
            Self::Io { path, source } => write!(f, "skills: {}: {source}", path.display()),
        }
    }
}

impl std::error::Error for SkillError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Frontmatter { err, .. } => Some(err),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillType {
    SingleFile,
    Package,
    Builtin,
}

impl SkillType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleFile => "single-file",
            Self::Package => "package",
            Self::Builtin => "builtin",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallRecord {
    pub schema_version: u32,
    pub name: String,
    pub source_type: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub installed_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub body: String,
    pub source: String,
    pub kind: SkillType,
    pub version: String,
    pub license: String,
    pub author: String,
    pub keywords: Vec<String>,
    pub allowed_tools: Vec<String>,
    pub extra: BTreeMap<String, String>,
    pub install_source: Option<InstallRecord>,
}

#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// Defaults to the current working directory.
    pub project_dir: Option<PathBuf>,
    /// Defaults to the resolved user skills directory, if available.
    pub user_skills_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadStats {
    pub by_source: BTreeMap<String, usize>,
    pub errors: Vec<String>,
}

impl LoadStats {
    pub fn format_load_summary(&self) -> String {
        let total: usize = self.by_source.values().sum();
        if total == 0 {
            return String::new();
        }
        let parts = self
            .by_source
            .iter()
            .filter(|&(_, count)| *count > 0)
            .map(|(source, count)| format!("{count} from {source}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("Loaded {total} skills ({parts})")
    }
}

#[derive(Default)]
pub struct SkillSet {
    by_name: BTreeMap<String, usize>,
    skills: Vec<Skill>,
    shadowed: BTreeMap<String, Vec<String>>,
}

impl SkillSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, skill: Skill) -> bool {
        if skill.name.is_empty() {
            return false;
        }
        match self.by_name.entry(skill.name.clone()) {
            Entry::Occupied(_) => {
                self.shadowed
                    .entry(skill.name)
                    .or_default()
                    .push(skill.source);
                false
            }
            Entry::Vacant(entry) => {
                entry.insert(self.skills.len());
                self.skills.push(skill);
                true
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.by_name.get(name).map(|&index| &self.skills[index])
    }

    pub fn shadowed(&self, name: &str) -> &[String] {
        self.shadowed.get(name).map_or(&[], Vec::as_slice)
    }

    pub fn list(&self) -> Vec<&Skill> {
        self.skills.iter().collect()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub fn manifest(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut manifest = String::from(
            "# Available skills\n\n\
             Each skill describes when it should be applied. To use one, call the `Skill` tool with the skill's `name`; the tool returns the skill's instructions, which you should then follow.\n\n",
        );
        for skill in &self.skills {
            let description = skill.description.replace("\r\n", " ").replace('\n', " ");
            writeln!(manifest, "- {}: {}", skill.name, description)
                .expect("writing to String cannot fail");
        }
        manifest
    }
}

pub fn parse(data: &[u8], source: &str) -> Result<Skill, SkillError> {
    let mut parsed = split(data).map_err(|err| SkillError::Frontmatter {
        source: source.to_owned(),
        err,
    })?;
    let name = parsed
        .scalars
        .remove("name")
        .filter(|name| !name.is_empty())
        .ok_or_else(|| SkillError::MissingName {
            source: source.to_owned(),
        })?;
    if !is_valid_skill_name(&name) {
        return Err(SkillError::InvalidName {
            source: source.to_owned(),
            name,
        });
    }
    let description = parsed
        .scalars
        .remove("description")
        .filter(|desc| !desc.is_empty())
        .ok_or_else(|| SkillError::MissingDescription {
            source: source.to_owned(),
        })?;
    parsed.scalars.remove("keywords");
    parsed.scalars.remove("allowed-tools");
    Ok(Skill {
        name,
        description,
        body: parsed.body,
        source: source.to_owned(),
        kind: SkillType::SingleFile,
        version: parsed.scalars.remove("version").unwrap_or_default(),
        license: parsed.scalars.remove("license").unwrap_or_default(),
        author: parsed.scalars.remove("author").unwrap_or_default(),
        keywords: parsed.lists.remove("keywords").unwrap_or_default(),
        allowed_tools: parsed.lists.remove("allowed-tools").unwrap_or_default(),
        extra: parsed.scalars,
        install_source: None,
    })
}

pub fn load(opts: &LoadOptions) -> (SkillSet, LoadStats) {
    let mut set = SkillSet::new();
    let mut stats = LoadStats::default();
    let project_skills = opts
        .project_dir
        .as_deref()
        .unwrap_or_else(|| Path::new("."))
        .join(ROOT_DIR_NAME)
        .join("skills");
    load_dir(&mut set, &mut stats, &project_skills, SOURCE_LABEL_PROJECT);

    let user_skills = opts
        .user_skills_dir
        .clone()
        .or_else(|| Paths::resolve().ok().map(|paths| paths.user_skills()));
    if let Some(dir) = user_skills {
        load_dir(&mut set, &mut stats, &dir, SOURCE_LABEL_USER);
    }
    load_embedded(&mut set, &mut stats);
    (set, stats)
}

fn load_dir(set: &mut SkillSet, stats: &mut LoadStats, dir: &Path, label: &str) {
    let before = set.len();
    stats.by_source.insert(label.to_owned(), 0);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            stats
                .errors
                .push(format!("skills: read {} ({label}): {err}", dir.display()));
            return;
        }
    };
    let mut sorted = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => sorted.push(entry),
            Err(err) => stats
                .errors
                .push(format!("skills: read {} ({label}): {err}", dir.display())),
        }
    }
    sorted.sort_by_key(fs::DirEntry::file_name);
    for entry in sorted {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.starts_with(b".") {
            continue;
        }
        let path = entry.path();
        let result = match entry.file_type() {
            Ok(kind) if kind.is_dir() => load_package(&path, &mut stats.errors),
            Ok(_) if bytes.ends_with(b".md") => parse_file(&path).map(Some),
            Ok(_) => continue,
            Err(source) => Err(SkillError::Io { path, source }),
        };
        match result {
            Ok(Some(skill)) => {
                set.add(skill);
            }
            Ok(None) => {}
            Err(err) => stats.errors.push(err.to_string()),
        }
    }
    stats.by_source.insert(label.to_owned(), set.len() - before);
}

fn parse_file(path: &Path) -> Result<Skill, SkillError> {
    let data = read_regular_file(path)?;
    parse(&data, &path.to_string_lossy())
}

fn read_regular_file(path: &Path) -> Result<Vec<u8>, SkillError> {
    let read = || {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Opening a FIFO could block before we can inspect the handle.
            options.custom_flags(libc::O_NONBLOCK);
        }
        let mut file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular file",
            ));
        }
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        Ok(data)
    };
    read().map_err(|source| SkillError::Io {
        path: path.to_owned(),
        source,
    })
}

fn load_package(dir: &Path, warnings: &mut Vec<String>) -> Result<Option<Skill>, SkillError> {
    let (entry, warning) = find_package_entry_file(dir).map_err(|source| SkillError::Io {
        path: dir.to_owned(),
        source,
    })?;
    if let Some(warning) = warning {
        warnings.push(warning);
    }
    let Some(entry) = entry else {
        return Ok(None);
    };
    let mut skill = parse_file(&entry)?;
    skill.kind = SkillType::Package;
    match read_install_record_strict(&dir.join(INSTALL_SIDECAR_NAME)) {
        Ok(record) => skill.install_source = Some(record),
        Err(SkillError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
        Err(err) => warnings.push(err.to_string()),
    }
    Ok(Some(skill))
}

pub(crate) fn find_package_entry_file(
    dir: &Path,
) -> Result<(Option<PathBuf>, Option<String>), io::Error> {
    let (mut upper, mut lower) = (None, None);
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let slot = match entry.file_name().as_encoded_bytes() {
            b"SKILL.md" => &mut upper,
            b"skill.md" => &mut lower,
            _ => continue,
        };
        let path = entry.path();
        // Follow symlinks like the upstream entry probe, after matching the stored spelling.
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => *slot = Some(path),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }
    let warning = match (&upper, &lower) {
        (Some(_), Some(_)) => Some(format!(
            "skills: {}: both SKILL.md and lowercase skill.md exist; using SKILL.md",
            dir.display()
        )),
        (None, None) => Some(format!(
            "skills: {}: directory has no SKILL.md or skill.md; skipped",
            dir.display()
        )),
        _ => None,
    };
    Ok((upper.or(lower), warning))
}

pub fn load_builtins() -> SkillSet {
    let mut set = SkillSet::new();
    load_embedded(&mut set, &mut LoadStats::default());
    set
}

fn load_embedded(set: &mut SkillSet, stats: &mut LoadStats) {
    let before = set.len();
    for (name, bytes) in BUILTINS {
        match parse(bytes, &format!("builtin:{name}")) {
            Ok(mut skill) => {
                skill.kind = SkillType::Builtin;
                set.add(skill);
            }
            Err(err) => stats.errors.push(err.to_string()),
        }
    }
    stats
        .by_source
        .insert(SOURCE_LABEL_BUILTIN.to_owned(), set.len() - before);
}

pub fn read_install_record_strict(path: &Path) -> Result<InstallRecord, SkillError> {
    let data = read_regular_file(path)?;
    let invalid = |detail| SkillError::InvalidInstallSidecar {
        path: path.to_owned(),
        detail,
    };
    let mut json = serde_json::Deserializer::from_slice(&data);
    let record = json
        .deserialize_map(InstallRecordObject)
        .map_err(|err| invalid(err.to_string()))?;
    json.end().map_err(|err| invalid(err.to_string()))?;
    if record.schema_version != INSTALL_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported schema_version {}",
            record.schema_version
        )));
    }
    if !is_valid_skill_name(&record.name) {
        return Err(invalid(format!("invalid skill name {:?}", record.name)));
    }
    if !matches!(record.source_type.as_str(), "local" | "git" | "https") {
        return Err(invalid(format!(
            "invalid source_type {:?}",
            record.source_type
        )));
    }
    if record.source.is_empty() {
        return Err(invalid("source must not be empty".to_owned()));
    }
    Ok(record)
}

// A struct's derived deserializer accepts a positional array and ignores duplicate
// unknown fields. Validate the sidecar's object shape before deserializing its fields.
struct InstallRecordObject;

impl<'de> Visitor<'de> for InstallRecordObject {
    type Value = InstallRecord;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an install record object with unique fields")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(serde::de::Error::custom(format!("duplicate field {key:?}")));
            }
            fields.insert(key, map.next_value()?);
        }
        serde_json::from_value(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_RECORD: &str = r#"{"schema_version":1,"name":"tracked","source_type":"git","source":"https://example.invalid/repo","subpath":"skills/tracked","resolved_commit":"e112","installed_at":10,"updated_at":20,"future":{"enabled":true}}"#;

    fn skill_text(name: &str, description: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\n\n{body}")
    }

    fn write(path: &Path, contents: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = crate::atomic::tmp_path(&std::env::temp_dir().join("arbitrate-skill-tests"));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn project(&self) -> PathBuf {
            self.0.join("project").join(ROOT_DIR_NAME).join("skills")
        }

        fn user(&self) -> PathBuf {
            self.0.join("user")
        }

        fn load(&self) -> (SkillSet, LoadStats) {
            load(&LoadOptions {
                project_dir: Some(self.0.join("project")),
                user_skills_dir: Some(self.user()),
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_preserves_fields_body_and_source() {
        let skill = parse(
            b"\xef\xbb\xbf\n\n---\nname: test-runner\ndescription: \"Use when: tests need attention\"\nversion: 2.1.0\nlicense: MIT\nauthor: maintainer@example.invalid\nfuture: hello\nignored-list: [a, b]\n---\n\n# Instructions\nReview tests.\n",
            "test-runner.md",
        )
        .unwrap();
        assert_eq!(skill.name, "test-runner");
        assert_eq!(skill.description, "Use when: tests need attention");
        assert_eq!(skill.body, "# Instructions\nReview tests.\n");
        assert_eq!(skill.source, "test-runner.md");
        assert_eq!(skill.version, "2.1.0");
        assert_eq!(skill.license, "MIT");
        assert_eq!(skill.author, "maintainer@example.invalid");
        assert_eq!(
            skill.extra,
            BTreeMap::from([("future".into(), "hello".into())])
        );
        assert!(skill.install_source.is_none());
    }

    #[test]
    fn parse_propagates_frontmatter_errors_with_source() {
        for (data, expected) in [
            (&b"body\n"[..], FrontmatterError::NoFrontmatter),
            (&b"---"[..], FrontmatterError::EmptyAfterOpener),
            (
                &b"---\nname: no-close\n"[..],
                FrontmatterError::Unterminated,
            ),
        ] {
            let err = parse(data, "fixture.md").unwrap_err();
            assert!(
                matches!(err, SkillError::Frontmatter { ref source, ref err }
                if source == "fixture.md" && *err == expected)
            );
            assert!(err.to_string().contains("fixture.md"));
        }
    }

    #[test]
    fn parse_requires_a_valid_name_and_description() {
        let no_name = parse(b"---\ndescription: description\n---\nbody", "x");
        assert!(matches!(no_name, Err(SkillError::MissingName { source }) if source == "x"));
        for invalid in ["MixedCase", "1skill", "-name", "a_1", "é", "a b", "a/1"] {
            assert!(!is_valid_skill_name(invalid), "{invalid:?}");
            let err = parse(skill_text(invalid, "description", "").as_bytes(), "x").unwrap_err();
            assert!(matches!(err, SkillError::InvalidName { name, source }
                if name == invalid && source == "x"));
        }
        assert!(!is_valid_skill_name(""));
        for valid in ["a", "a1", "a-1", "a--", "abc"] {
            assert!(is_valid_skill_name(valid), "{valid:?}");
        }
        let no_description = parse(b"---\nname: test-runner\n---\nbody", "x");
        assert!(
            matches!(no_description, Err(SkillError::MissingDescription { source }) if source == "x")
        );
    }

    #[test]
    fn parse_supports_inline_and_block_lists_and_scalar_description() {
        for list in ["[Read, \"Grep\", Bash]", "\n  - Read\n  - Grep\n  - Bash"] {
            let input = format!(
                "---\nname: sample\nallowed-tools: {list}\nkeywords: [fixture, rust]\ndescription: |\n  first\n  second\nversion: 1.0.0\n---\n\n# Body\nnot a list item"
            );
            let skill = parse(input.as_bytes(), "x").unwrap();
            assert_eq!(skill.allowed_tools, ["Read", "Grep", "Bash"]);
            assert_eq!(skill.keywords, ["fixture", "rust"]);
            assert_eq!(skill.description, "first\nsecond");
            assert_eq!(skill.version, "1.0.0");
            assert_eq!(skill.body, "# Body\nnot a list item");
            assert!(skill.extra.is_empty());
        }
    }

    #[test]
    fn set_preserves_insertion_order_and_shadowed_sources() {
        let mut set = SkillSet::new();
        assert!(set.is_empty());
        assert_eq!(set.manifest(), "");
        assert!(set.get("missing").is_none());
        assert!(set.shadowed("missing").is_empty());
        for (name, source, inserted) in [
            ("beta", "first", true),
            ("alpha", "second", true),
            ("beta", "third", false),
            ("beta", "fourth", false),
        ] {
            assert_eq!(
                set.add(parse(skill_text(name, "description", "").as_bytes(), source).unwrap()),
                inserted
            );
        }
        assert_eq!(set.len(), 2);
        assert_eq!(set.get("beta").unwrap().source, "first");
        assert_eq!(set.shadowed("beta"), ["third", "fourth"]);
        assert_eq!(
            set.list()
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            ["beta", "alpha"]
        );
        assert!(
            set.manifest()
                .ends_with("- beta: description\n- alpha: description\n")
        );
    }

    #[test]
    fn manifest_excludes_body_and_flattens_description() {
        let mut set = SkillSet::new();
        let mut skill = parse(
            b"---\nname: alpha\ndescription: first line\n---\ninstructions kept out of the manifest",
            "fixture",
        ).unwrap();
        skill.description = "first line\r\nsecond line\nthird line".into();
        assert!(set.add(skill));
        assert_eq!(
            set.manifest(),
            "# Available skills\n\n\
             Each skill describes when it should be applied. To use one, call the `Skill` tool with the skill's `name`; the tool returns the skill's instructions, which you should then follow.\n\n\
             - alpha: first line second line third line\n"
        );
    }

    #[test]
    fn empty_disk_tiers_load_four_builtins_with_trigger_descriptions() {
        let (set, stats) = Fixture::new().load();
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(
            stats.by_source,
            BTreeMap::from([
                ("project .arbitrate".into(), 0),
                ("user ~/.arbitrate".into(), 0),
                ("builtin".into(), 4)
            ])
        );
        assert_eq!(
            set.list()
                .iter()
                .map(|skill| skill.name.as_str())
                .collect::<Vec<_>>(),
            ["code-review", "dual-model", "go-test-runner", "plan-mode"]
        );
        for (name, trigger) in [
            ("code-review", "/code-review"),
            ("dual-model", "multi-step"),
            ("go-test-runner", "go test"),
            ("plan-mode", "plan-analyze"),
        ] {
            let skill = set.get(name).unwrap();
            assert!(skill.description.contains(trigger));
            assert_eq!(skill.kind, SkillType::Builtin);
            assert_eq!(skill.source, format!("builtin:{name}"));
            assert_eq!(load_builtins().get(name), Some(skill));
        }
    }

    #[test]
    fn loader_applies_sorted_first_wins_across_tiers() {
        let fixture = Fixture::new();
        let project = fixture.project();
        let user = fixture.user();
        for (path, name, description) in [
            (project.join("z.md"), "dual-model", "late project"),
            (project.join("a.md"), "dual-model", "first project"),
            (user.join("edits.md"), "dual-model", "user"),
            (user.join("fill.md"), "user-only", "fallback"),
        ] {
            write(&path, skill_text(name, description, ""));
        }
        let (set, stats) = fixture.load();
        assert!(stats.errors.is_empty());
        assert_eq!(set.get("dual-model").unwrap().description, "first project");
        assert_eq!(
            set.get("dual-model").unwrap().source,
            project.join("a.md").to_string_lossy()
        );
        assert_eq!(set.get("user-only").unwrap().description, "fallback");
        assert_eq!(
            set.shadowed("dual-model"),
            [
                project.join("z.md").to_string_lossy().into_owned(),
                user.join("edits.md").to_string_lossy().into_owned(),
                "builtin:dual-model".to_owned()
            ]
        );
        assert_eq!(stats.by_source[SOURCE_LABEL_PROJECT], 1);
        assert_eq!(stats.by_source[SOURCE_LABEL_USER], 1);
        assert_eq!(stats.by_source[SOURCE_LABEL_BUILTIN], 3);
    }

    #[test]
    fn loader_ignores_hidden_entries_and_reports_visible_malformed_files() {
        let fixture = Fixture::new();
        let project = fixture.project();
        write(&project.join("broken.md"), "body without frontmatter");
        write(&project.join("good.md"), skill_text("good", "valid", ""));
        write(
            &project.join(".hidden.md"),
            skill_text("hidden", "ignored", ""),
        );
        write(
            &project.join(".drafts/SKILL.md"),
            skill_text("draft", "ignored", ""),
        );
        write(
            &project.join("notes.MD"),
            skill_text("notes", "ignored", ""),
        );
        for name in [".stats.jsonl", ".stats.jsonl.lock", ".install.json"] {
            write(&project.join(name), "ignored");
        }
        let (set, stats) = fixture.load();
        assert!(set.get("good").is_some());
        for ignored in ["broken", "hidden", "draft", "notes"] {
            assert!(set.get(ignored).is_none(), "{ignored}");
        }
        assert_eq!(stats.errors.len(), 1);
        assert!(stats.errors[0].contains("broken.md"));
    }

    #[test]
    fn loader_matches_original_spelling_of_package_entry() {
        let fixture = Fixture::new();
        let project = fixture.project();
        for (entry, name) in [("upper/SKILL.md", "upper"), ("lower/skill.md", "lower")] {
            write(
                &project.join(entry),
                skill_text(name, "description", "# Body"),
            );
        }
        write(
            &project.join("mixed/Skill.md"),
            skill_text("mixed", "ignored", ""),
        );
        fs::create_dir_all(project.join("empty")).unwrap();
        fs::create_dir_all(project.join("directory/SKILL.md")).unwrap();
        let (set, stats) = fixture.load();
        for (name, entry) in [("upper", "SKILL.md"), ("lower", "skill.md")] {
            let skill = set.get(name).unwrap();
            assert_eq!(skill.kind, SkillType::Package);
            assert_eq!(
                skill.source,
                project.join(name).join(entry).to_string_lossy()
            );
            assert_eq!(skill.body, "# Body");
            assert!(skill.install_source.is_none());
        }
        assert!(set.get("mixed").is_none());
        assert_eq!(stats.errors.len(), 3);
        for (warning, name) in stats.errors.iter().zip(["directory", "empty", "mixed"]) {
            assert!(
                warning.contains(project.join(name).to_str().unwrap()),
                "{warning}"
            );
            assert!(warning.contains("no SKILL.md or skill.md"), "{warning}");
        }
    }

    #[test]
    fn loader_prefers_uppercase_when_both_stored_spellings_exist() {
        let fixture = Fixture::new();
        let dir = fixture.project().join("dual");
        write(&dir.join("SKILL.md"), skill_text("dual", "upper", ""));
        if dir.join("skill.md").exists() {
            // Distinct case-only names cannot coexist on this filesystem.
            return;
        }
        write(&dir.join("skill.md"), skill_text("dual", "lower", ""));
        let (set, stats) = fixture.load();
        assert_eq!(set.get("dual").unwrap().description, "upper");
        assert_eq!(stats.errors.len(), 1);
        assert!(stats.errors[0].contains("both SKILL.md and lowercase skill.md"));
    }

    #[test]
    fn package_and_single_file_coexist_without_loading_package_resources() {
        let fixture = Fixture::new();
        let project = fixture.project();
        let package = project.join("pkg");
        write(
            &project.join("single.md"),
            skill_text("single", "single", ""),
        );
        write(
            &package.join("SKILL.md"),
            skill_text("pkg", "package", "Use [API](references/api.md)."),
        );
        write(
            &package.join("references/api.md"),
            skill_text("api", "ignored", ""),
        );
        write(&package.join("README.md"), "package readme");
        let (set, stats) = fixture.load();
        assert_eq!(stats.by_source[SOURCE_LABEL_PROJECT], 2);
        assert!(stats.errors.is_empty());
        assert_eq!(set.get("single").unwrap().kind.as_str(), "single-file");
        assert_eq!(set.get("pkg").unwrap().kind.as_str(), "package");
        assert_eq!(set.get("plan-mode").unwrap().kind.as_str(), "builtin");
        assert_eq!(
            set.get("pkg").unwrap().body,
            "Use [API](references/api.md)."
        );
        assert!(set.get("api").is_none());
    }

    #[test]
    fn loader_attaches_valid_sidecar_and_warns_about_malformed_ones() {
        let fixture = Fixture::new();
        let user = fixture.user();
        for (name, record) in [
            ("tracked", VALID_RECORD.to_owned()),
            ("malformed", "invalid JSON".into()),
            (
                "future",
                VALID_RECORD.replace("\"schema_version\":1", "\"schema_version\":2"),
            ),
        ] {
            let package = user.join(name);
            write(
                &package.join("SKILL.md"),
                skill_text(name, "description", ""),
            );
            write(&package.join(".install.json"), record);
        }
        let (set, stats) = fixture.load();
        assert_eq!(stats.by_source[SOURCE_LABEL_USER], 3);
        let record = set.get("tracked").unwrap().install_source.as_ref().unwrap();
        assert_eq!(record.name, "tracked");
        assert_eq!(record.schema_version, 1);
        assert_eq!(record.source_type, "git");
        assert_eq!(record.source, "https://example.invalid/repo");
        assert_eq!(record.subpath.as_deref(), Some("skills/tracked"));
        assert_eq!(record.resolved_commit.as_deref(), Some("e112"));
        assert!(record.sha256.is_none());
        assert_eq!((record.installed_at, record.updated_at), (10, 20));
        for name in ["future", "malformed"] {
            assert!(set.get(name).unwrap().install_source.is_none());
        }
        assert_eq!(stats.errors.len(), 2);
        assert!(stats.errors[0].contains("unsupported schema_version 2"));
        assert!(stats.errors[1].contains("invalid install sidecar"));
    }

    #[test]
    fn strict_sidecar_requires_a_unique_field_v1_object() {
        let fixture = Fixture::new();
        let path = fixture.0.join(".install.json");
        assert!(matches!(
            read_install_record_strict(&path),
            Err(SkillError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
        for bad in [
            r#"[1,"tracked","git","https://example.invalid/repo",null,null,null,10,20]"#.to_owned(),
            VALID_RECORD.replacen('{', r#"{"name":"tracked","#, 1),
            VALID_RECORD.replacen('{', r#"{"future":null,"#, 1),
            VALID_RECORD.replace(r#""schema_version":1,"#, ""),
            VALID_RECORD.replace(r#""schema_version":1"#, r#""schema_version":-1"#),
            VALID_RECORD.replace(r#""name":"tracked""#, r#""name":"Invalid""#),
            VALID_RECORD.replace(r#""source_type":"git""#, r#""source_type":"ftp""#),
            VALID_RECORD.replace(
                r#""source":"https://example.invalid/repo""#,
                r#""source":"""#,
            ),
            format!("{VALID_RECORD} {{}}"),
        ] {
            write(&path, &bad);
            assert!(
                matches!(read_install_record_strict(&path), Err(SkillError::InvalidInstallSidecar { path: actual, .. }) if actual == path),
                "{bad}"
            );
        }
    }

    #[test]
    fn summary_is_sorted_and_omits_zero_counts() {
        let mut stats = LoadStats::default();
        assert_eq!(stats.format_load_summary(), "");
        stats.by_source.insert("user ~/.arbitrate".into(), 0);
        assert_eq!(stats.format_load_summary(), "");
        stats.by_source.insert("project .arbitrate".into(), 2);
        stats.by_source.insert("builtin".into(), 3);
        assert_eq!(
            stats.format_load_summary(),
            "Loaded 5 skills (3 from builtin, 2 from project .arbitrate)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn loader_skips_unreadable_special_files_without_blocking() {
        use std::ffi::CString;

        let fixture = Fixture::new();
        let project = fixture.project();
        fs::create_dir_all(project.join("package")).unwrap();
        write(
            &project.join("tracked/SKILL.md"),
            skill_text("tracked", "still available", ""),
        );
        for relative in ["direct.md", "package/SKILL.md", "tracked/.install.json"] {
            let path = CString::new(project.join(relative).as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: The path is NUL-terminated and remains valid for the call.
            let result = unsafe { libc::mkfifo(path.as_ptr(), 0o600) };
            assert_eq!(result, 0, "{}", io::Error::last_os_error());
        }
        let (set, stats) = fixture.load();
        assert!(set.get("direct").is_none());
        assert!(set.get("package").is_none());
        assert!(set.get("tracked").unwrap().install_source.is_none());
        assert_eq!(stats.errors.len(), 3);
        assert!(stats.errors[0].contains("expected a regular file"));
        assert!(stats.errors[1].contains("no SKILL.md or skill.md"));
        assert!(stats.errors[2].contains("expected a regular file"));
    }

    #[test]
    fn parse_rejects_present_but_empty_name_and_description() {
        for raw in [
            "---\nname:\ndescription: ok\n---\nbody",
            "---\nname: \"\"\ndescription: ok\n---\nbody",
        ] {
            let err = parse(raw.as_bytes(), "empty-name.md").unwrap_err();
            assert!(
                matches!(err, SkillError::MissingName { ref source } if source == "empty-name.md"),
                "{err:?}"
            );
        }

        for raw in [
            "---\nname: valid-name\ndescription:\n---\nbody",
            "---\nname: valid-name\ndescription: \"\"\n---\nbody",
        ] {
            let err = parse(raw.as_bytes(), "empty-desc.md").unwrap_err();
            assert!(
                matches!(err, SkillError::MissingDescription { ref source } if source == "empty-desc.md"),
                "{err:?}"
            );
        }
    }

    #[test]
    fn parse_supports_single_quoted_and_strip_block_scalars_without_extra_leak() {
        let input = "\
---
name: 'quoted-skill'
description: |-
  first line
  second line

version: '1.2.3'
author: 'dev@example.invalid'
keywords: scalar-keywords
allowed-tools: scalar-tools
---
body text";
        let skill = parse(input.as_bytes(), "quoted.md").unwrap();
        assert_eq!(skill.name, "quoted-skill");
        assert_eq!(skill.description, "first line\nsecond line");
        assert_eq!(skill.version, "1.2.3");
        assert_eq!(skill.author, "dev@example.invalid");
        assert!(skill.keywords.is_empty());
        assert!(skill.allowed_tools.is_empty());
        assert!(skill.extra.is_empty(), "extra leaked: {:?}", skill.extra);
        assert_eq!(skill.body, "body text");
    }

    #[test]
    fn set_rejects_empty_skill_name() {
        let mut set = SkillSet::new();
        let empty = Skill {
            name: String::new(),
            description: "desc".into(),
            body: String::new(),
            source: "fixture".into(),
            kind: SkillType::SingleFile,
            version: String::new(),
            license: String::new(),
            author: String::new(),
            keywords: Vec::new(),
            allowed_tools: Vec::new(),
            extra: BTreeMap::new(),
            install_source: None,
        };
        assert!(!set.add(empty));
        assert!(set.is_empty());
        assert_eq!(set.len(), 0);
        assert!(set.get("").is_none());
        assert!(set.shadowed("").is_empty());
    }

    #[test]
    fn loader_records_non_fatal_error_when_project_skills_path_is_a_file() {
        let fixture = Fixture::new();
        let project_skills = fixture.project();
        write(&project_skills, "not a directory");

        let (set, stats) = fixture.load();
        assert_eq!(stats.by_source[SOURCE_LABEL_PROJECT], 0);
        assert_eq!(stats.by_source[SOURCE_LABEL_USER], 0);
        assert_eq!(stats.by_source[SOURCE_LABEL_BUILTIN], 4);
        assert_eq!(set.len(), 4);
        assert_eq!(stats.errors.len(), 1);
        assert!(
            stats.errors[0].contains(&project_skills.display().to_string()),
            "{:?}",
            stats.errors
        );
    }
}
