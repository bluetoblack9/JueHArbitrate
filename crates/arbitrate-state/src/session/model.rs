//! Session domain types, canonical ID helpers, disk DTOs, and `repair`/`fork`.

use std::collections::HashSet;
use std::fmt;
use std::io;
use std::path::PathBuf;

use arbitrate_core::paths::PathsError;
use arbitrate_core::types::{FilePart, ImagePart, Message, ToolCall, Usage};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const ENV_SESSIONS_DIR: &str = "SEEK_SESSIONS_DIR";
pub const EMPTY_TOOL_CONTENT_PLACEHOLDER: &str = "(no output)";

#[derive(Debug)]
pub enum SessionError {
    InvalidId(String),
    EmptyPath,
    InvalidDestination { path: PathBuf },
    InvalidTimestamp { unix_secs: i64 },
    Entropy(io::Error),
    AppendRecoveryRequired { id: String },
    Locked { id: String },
    AlreadyExists { id: String },
    NotFound { path: PathBuf },
    UnsupportedSchemaVersion { found: u32 },
    HeaderIdMismatch { expected: String, found: String },
    InvalidHeader(String),
    InvalidMessage { line: usize, reason: String },
    CommittedCountOutOfBounds { committed: usize, actual: usize },
    CorruptTail { line: usize, reason: String },
    InvalidPagination { offset: usize, limit: usize },
    Paths(PathsError),
    Io { path: PathBuf, source: io::Error },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid session id: {id}"),
            Self::EmptyPath => write!(f, "empty session path"),
            Self::InvalidDestination { path } => {
                write!(f, "invalid session destination: {}", path.display())
            }
            Self::InvalidTimestamp { unix_secs } => {
                write!(f, "invalid timestamp for session id: {unix_secs}")
            }
            Self::Entropy(err) => write!(f, "failed to read system entropy: {err}"),
            Self::AppendRecoveryRequired { id } => {
                write!(f, "session {id} requires append recovery before resuming")
            }
            Self::Locked { id } => write!(f, "session {id} is locked by another writer"),
            Self::AlreadyExists { id } => write!(f, "session {id} already exists"),
            Self::NotFound { path } => write!(f, "session file not found: {}", path.display()),
            Self::UnsupportedSchemaVersion { found } => {
                write!(f, "unsupported session schema version: {found}")
            }
            Self::HeaderIdMismatch { expected, found } => {
                write!(
                    f,
                    "session header id mismatch: expected {expected}, found {found}"
                )
            }
            Self::InvalidHeader(reason) => write!(f, "invalid session header: {reason}"),
            Self::InvalidMessage { line, reason } => {
                write!(f, "invalid session message at line {line}: {reason}")
            }
            Self::CommittedCountOutOfBounds { committed, actual } => write!(
                f,
                "committed_message_count ({committed}) exceeds message count ({actual})"
            ),
            Self::CorruptTail { line, reason } => {
                write!(f, "corrupt trailing session data at line {line}: {reason}")
            }
            Self::InvalidPagination { offset, limit } => {
                write!(
                    f,
                    "invalid pagination parameters: offset={offset}, limit={limit}"
                )
            }
            Self::Paths(err) => write!(f, "{err}"),
            Self::Io { path, source } => {
                write!(f, "session I/O error on {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for SessionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Entropy(err) => Some(err),
            Self::Paths(err) => Some(err),
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<PathsError> for SessionError {
    fn from(err: PathsError) -> Self {
        Self::Paths(err)
    }
}

pub fn validate_id(id: &str) -> Result<(), SessionError> {
    let bytes = id.as_bytes();
    if bytes.len() != 32 || bytes[8] != b'-' || bytes[15] != b'-' {
        return Err(SessionError::InvalidId(id.to_string()));
    }
    let digits_ok =
        bytes[0..8].iter().all(u8::is_ascii_digit) && bytes[9..15].iter().all(u8::is_ascii_digit);
    let hex_ok = bytes[16..32]
        .iter()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if !digits_ok || !hex_ok {
        return Err(SessionError::InvalidId(id.to_string()));
    }
    let year: u32 = id[0..4].parse().unwrap_or(0);
    let month: u32 = id[4..6].parse().unwrap_or(0);
    let day: u32 = id[6..8].parse().unwrap_or(0);
    let hour: u32 = id[9..11].parse().unwrap_or(99);
    let minute: u32 = id[11..13].parse().unwrap_or(99);
    let second: u32 = id[13..15].parse().unwrap_or(99);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if !(1..=days_in_month).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return Err(SessionError::InvalidId(id.to_string()));
    }
    Ok(())
}

fn format_id(prefix: &str, random: [u8; 8]) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(32);
    out.push_str(prefix);
    out.push('-');
    for byte in random {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn generate_id() -> Result<String, SessionError> {
    generate_id_at(crate::atomic::unix_now_secs())
}

pub fn generate_id_at(unix_secs: i64) -> Result<String, SessionError> {
    generate_id_with_rng(unix_secs, crate::atomic::random_bytes_8)
}

pub fn generate_id_with_bytes(unix_secs: i64, random: [u8; 8]) -> Result<String, SessionError> {
    let prefix = crate::atomic::format_compact_utc(unix_secs)
        .map_err(|_| SessionError::InvalidTimestamp { unix_secs })?;
    Ok(format_id(&prefix, random))
}

pub(crate) fn generate_id_with_rng<F>(unix_secs: i64, rng: F) -> Result<String, SessionError>
where
    F: FnOnce() -> io::Result<[u8; 8]>,
{
    let prefix = crate::atomic::format_compact_utc(unix_secs)
        .map_err(|_| SessionError::InvalidTimestamp { unix_secs })?;
    let random = rng().map_err(SessionError::Entropy)?;
    Ok(format_id(&prefix, random))
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionHeader {
    pub schema_version: u32,
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub yolo: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub plan: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub goal: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub system_prompt: String,
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub cumulative_cost_usd: f64,
    pub committed_message_count: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub parent_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub effort: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

impl SessionHeader {
    pub fn validate(&self, expected_id: Option<&str>) -> Result<(), SessionError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(SessionError::UnsupportedSchemaVersion {
                found: self.schema_version,
            });
        }
        validate_id(&self.id)?;
        if let Some(expected) = expected_id
            && self.id != expected
        {
            return Err(SessionError::HeaderIdMismatch {
                expected: expected.to_string(),
                found: self.id.clone(),
            });
        }
        if !self.cumulative_cost_usd.is_finite() {
            return Err(SessionError::InvalidHeader(
                "cumulative_cost_usd must be finite".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub schema_version: u32,
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model: String,
    pub yolo: bool,
    pub plan: bool,
    pub goal: String,
    pub cwd: String,
    pub system_prompt: String,
    pub turns: u64,
    pub tool_calls: u64,
    pub usage: Usage,
    pub cumulative_cost_usd: f64,
    pub committed_message_count: usize,
    pub parent_id: String,
    pub effort: String,
    pub tools: Vec<String>,
    pub messages: Vec<Message>,
}

impl Session {
    pub fn new(
        model: &str,
        cwd: &str,
        system_prompt: &str,
        yolo: bool,
        plan: bool,
    ) -> Result<Self, SessionError> {
        Self::new_at(
            model,
            cwd,
            system_prompt,
            yolo,
            plan,
            crate::atomic::unix_now_secs(),
        )
    }

    pub fn new_at(
        model: &str,
        cwd: &str,
        system_prompt: &str,
        yolo: bool,
        plan: bool,
        now_unix: i64,
    ) -> Result<Self, SessionError> {
        let id = generate_id_at(now_unix)?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            id,
            created_at: now_unix,
            updated_at: now_unix,
            model: model.to_string(),
            yolo,
            plan,
            goal: String::new(),
            cwd: cwd.to_string(),
            system_prompt: system_prompt.to_string(),
            turns: 0,
            tool_calls: 0,
            usage: Usage::default(),
            cumulative_cost_usd: 0.0,
            committed_message_count: 0,
            parent_id: String::new(),
            effort: String::new(),
            tools: Vec::new(),
            messages: Vec::new(),
        })
    }

    pub fn from_parts(header: SessionHeader, messages: Vec<Message>) -> Self {
        Self {
            schema_version: header.schema_version,
            id: header.id,
            created_at: header.created_at,
            updated_at: header.updated_at,
            model: header.model,
            yolo: header.yolo,
            plan: header.plan,
            goal: header.goal,
            cwd: header.cwd,
            system_prompt: header.system_prompt,
            turns: header.turns,
            tool_calls: header.tool_calls,
            usage: header.usage,
            cumulative_cost_usd: header.cumulative_cost_usd,
            committed_message_count: header.committed_message_count,
            parent_id: header.parent_id,
            effort: header.effort,
            tools: header.tools,
            messages,
        }
    }

    pub fn to_header(&self) -> SessionHeader {
        SessionHeader {
            schema_version: self.schema_version,
            id: self.id.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
            model: self.model.clone(),
            yolo: self.yolo,
            plan: self.plan,
            goal: self.goal.clone(),
            cwd: self.cwd.clone(),
            system_prompt: self.system_prompt.clone(),
            turns: self.turns,
            tool_calls: self.tool_calls,
            usage: self.usage,
            cumulative_cost_usd: self.cumulative_cost_usd,
            committed_message_count: self.committed_message_count,
            parent_id: self.parent_id.clone(),
            effort: self.effort.clone(),
            tools: self.tools.clone(),
        }
    }

    pub fn touch(&mut self) {
        self.updated_at = crate::atomic::unix_now_secs();
    }

    pub fn repair(&mut self) -> usize {
        for msg in &mut self.messages {
            if msg.role == "tool" && msg.content.is_empty() {
                msg.content = EMPTY_TOOL_CONTENT_PLACEHOLDER.to_string();
            }
        }

        let Some(last_idx) = self
            .messages
            .iter()
            .rposition(|m| m.role == "assistant" && !m.tool_calls.is_empty())
        else {
            return 0;
        };

        let mut pending: HashSet<&str> = self.messages[last_idx]
            .tool_calls
            .iter()
            .map(|tc| tc.id.as_str())
            .collect();
        for msg in &self.messages[last_idx + 1..] {
            if msg.role == "tool" {
                pending.remove(msg.tool_call_id.as_str());
            }
        }
        if pending.is_empty() {
            return 0;
        }

        let dropped = self.messages.len() - last_idx;
        self.messages.truncate(last_idx);
        self.committed_message_count = self.committed_message_count.min(self.messages.len());
        dropped
    }

    pub fn fork(&self) -> Result<Self, SessionError> {
        self.fork_at(crate::atomic::unix_now_secs())
    }

    pub fn fork_at(&self, now_unix: i64) -> Result<Self, SessionError> {
        let id = generate_id_at(now_unix)?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            id,
            created_at: now_unix,
            updated_at: now_unix,
            model: self.model.clone(),
            yolo: self.yolo,
            plan: self.plan,
            goal: String::new(),
            cwd: self.cwd.clone(),
            system_prompt: self.system_prompt.clone(),
            turns: 0,
            tool_calls: 0,
            usage: Usage::default(),
            cumulative_cost_usd: 0.0,
            committed_message_count: 0,
            parent_id: self.id.clone(),
            effort: String::new(),
            tools: Vec::new(),
            messages: self.messages.clone(),
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub model: String,
    pub turns: u64,
    pub tool_calls: u64,
    pub parent_id: String,
    pub cwd: String,
    pub cumulative_cost_usd: f64,
}

impl From<&SessionHeader> for SessionInfo {
    fn from(header: &SessionHeader) -> Self {
        Self {
            id: header.id.clone(),
            created_at: header.created_at,
            updated_at: header.updated_at,
            model: header.model.clone(),
            turns: header.turns,
            tool_calls: header.tool_calls,
            parent_id: header.parent_id.clone(),
            cwd: header.cwd.clone(),
            cumulative_cost_usd: header.cumulative_cost_usd,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskMessage {
    pub role: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<DiskToolCall>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<DiskImageRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<DiskFileRef>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub predicted_next: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskToolCall {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub arguments: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskImageRef {
    pub asset: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskFileRef {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asset: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_id: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub expires_at: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub purpose: String,
}

impl DiskMessage {
    pub fn validate(&self, line: usize) -> Result<(), SessionError> {
        if self.role.is_empty() {
            return Err(SessionError::InvalidMessage {
                line,
                reason: "missing or empty role".to_string(),
            });
        }
        for tc in &self.tool_calls {
            if tc.id.is_empty() {
                return Err(SessionError::InvalidMessage {
                    line,
                    reason: "tool_call missing id".to_string(),
                });
            }
            if tc.name.is_empty() {
                return Err(SessionError::InvalidMessage {
                    line,
                    reason: "tool_call missing name".to_string(),
                });
            }
        }
        for img in &self.images {
            if img.asset.is_empty() {
                return Err(SessionError::InvalidMessage {
                    line,
                    reason: "image missing asset".to_string(),
                });
            }
        }
        Ok(())
    }

    pub fn from_message(msg: &Message, line: usize) -> Result<Self, SessionError> {
        let disk = Self {
            role: msg.role.clone(),
            content: msg.content.clone(),
            name: msg.name.clone(),
            tool_call_id: msg.tool_call_id.clone(),
            tool_calls: msg
                .tool_calls
                .iter()
                .map(|tc| DiskToolCall {
                    id: tc.id.clone(),
                    kind: tc.kind.clone(),
                    name: tc.name.clone(),
                    arguments: tc.arguments.clone(),
                })
                .collect(),
            images: msg
                .images
                .iter()
                .map(|img| DiskImageRef {
                    asset: img.asset.clone(),
                })
                .collect(),
            files: msg
                .files
                .iter()
                .map(|f| DiskFileRef {
                    asset: f.asset.clone(),
                    file_id: f.file_id.clone(),
                    expires_at: f.expires_at,
                    purpose: f.purpose.clone(),
                })
                .collect(),
            reasoning_content: msg.reasoning_content.clone(),
            predicted_next: msg.predicted_next.clone(),
        };
        disk.validate(line)?;
        Ok(disk)
    }

    pub fn into_message(self) -> Message {
        Message {
            role: self.role,
            content: self.content,
            name: self.name,
            tool_call_id: self.tool_call_id,
            tool_calls: self
                .tool_calls
                .into_iter()
                .map(|tc| ToolCall {
                    index: None,
                    id: tc.id,
                    kind: tc.kind,
                    name: tc.name,
                    arguments: tc.arguments,
                })
                .collect(),
            images: self
                .images
                .into_iter()
                .map(|img| ImagePart {
                    asset: img.asset,
                    url: String::new(),
                })
                .collect(),
            files: self
                .files
                .into_iter()
                .map(|f| FilePart {
                    asset: f.asset,
                    file_id: f.file_id,
                    expires_at: f.expires_at,
                    purpose: f.purpose,
                })
                .collect(),
            reasoning_content: self.reasoning_content,
            predicted_next: self.predicted_next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn sample_header() -> SessionHeader {
        SessionHeader {
            schema_version: SCHEMA_VERSION,
            id: "20260121-103045-0123456789abcdef".to_string(),
            created_at: 1_768_991_445,
            updated_at: 1_768_991_445,
            model: "deepseek-chat".to_string(),
            yolo: false,
            plan: false,
            goal: String::new(),
            cwd: "/workspace/repo".to_string(),
            system_prompt: String::new(),
            turns: 0,
            tool_calls: 0,
            usage: Usage::default(),
            cumulative_cost_usd: 0.0,
            committed_message_count: 0,
            parent_id: String::new(),
            effort: String::new(),
            tools: Vec::new(),
        }
    }

    fn user_msg(content: &str) -> Message {
        Message {
            role: "user".to_string(),
            content: content.to_string(),
            ..Default::default()
        }
    }

    fn assistant_msg(content: &str, tool_calls: Vec<ToolCall>) -> Message {
        Message {
            role: "assistant".to_string(),
            content: content.to_string(),
            tool_calls,
            ..Default::default()
        }
    }

    fn tool_msg(tool_call_id: &str, content: &str) -> Message {
        Message {
            role: "tool".to_string(),
            content: content.to_string(),
            tool_call_id: tool_call_id.to_string(),
            ..Default::default()
        }
    }

    fn tc(id: &str, name: &str) -> ToolCall {
        ToolCall {
            index: None,
            id: id.to_string(),
            kind: "function".to_string(),
            name: name.to_string(),
            arguments: "{}".to_string(),
        }
    }

    #[test]
    fn generate_id_format_sortable_unique_and_propagates_entropy_error() {
        let id = generate_id().expect("generate_id");
        assert_eq!(id.len(), 32);
        validate_id(&id).expect("generated id should validate");

        let fixed = generate_id_with_bytes(
            1_768_991_445,
            [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef],
        )
        .expect("generate_id_with_bytes");
        assert_eq!(fixed, "20260121-103045-0123456789abcdef");

        let mut seen = HashSet::with_capacity(500);
        for _ in 0..500 {
            let candidate = generate_id_at(1_768_991_445).expect("generate_id_at");
            assert_eq!(candidate.len(), 32);
            assert!(candidate.starts_with("20260121-103045-"));
            validate_id(&candidate).expect("valid generated id");
            assert!(seen.insert(candidate), "duplicate id in same second");
        }

        let earlier = generate_id_at(1_768_991_445).expect("earlier");
        let later = generate_id_at(1_768_991_446).expect("later");
        assert!(earlier < later, "{earlier} should sort before {later}");

        let err_over =
            generate_id_with_bytes(253_402_300_800, [0u8; 8]).expect_err("year 10000 should fail");
        assert!(matches!(
            err_over,
            SessionError::InvalidTimestamp {
                unix_secs: 253_402_300_800
            }
        ));

        let err_neg =
            generate_id_with_bytes(-62_167_219_201, [0u8; 8]).expect_err("year -1 should fail");
        assert!(matches!(
            err_neg,
            SessionError::InvalidTimestamp {
                unix_secs: -62_167_219_201
            }
        ));

        let err_entropy =
            generate_id_with_rng(1_768_991_445, || Err(io::Error::other("entropy failure")))
                .expect_err("entropy error should propagate");
        assert!(matches!(err_entropy, SessionError::Entropy(_)));
    }

    #[test]
    fn validate_id_enforces_canonical_format_and_rejects_traversal_and_reserved_names() {
        for valid in [
            "20260121-103045-0123456789abcdef",
            "20240229-235959-abcdef0123456789",
            "20000229-000000-0000000000000000",
        ] {
            validate_id(valid).unwrap_or_else(|e| panic!("expected {valid} to be valid: {e}"));
        }

        for invalid in [
            "",
            ".",
            "..",
            "../20260121-103045-0123456789abcdef",
            "20260121/103045-0123456789abcdef",
            "20260121\\103045-0123456789abcdef",
            "CON",
            "NUL",
            "PRN",
            "AUX",
            "COM1",
            "LPT1",
            "20260121-103045-0123456789ABCDEF",
            "20260121-103045-0123456789abcde",
            "20260121-103045-0123456789abcdef0",
            "20260121_103045-0123456789abcdef",
            "20260121-103045_0123456789abcdef",
            "20260231-103045-0123456789abcdef",
            "20230229-103045-0123456789abcdef",
            "19000229-103045-0123456789abcdef",
            "20260015-103045-0123456789abcdef",
            "20261301-103045-0123456789abcdef",
            "20260431-103045-0123456789abcdef",
            "20260100-103045-0123456789abcdef",
            "20260121-240000-0123456789abcdef",
            "20260121-236000-0123456789abcdef",
            "20260121-235960-0123456789abcdef",
        ] {
            let err =
                validate_id(invalid).expect_err(&format!("expected {invalid:?} to be rejected"));
            assert!(matches!(err, SessionError::InvalidId(_)));
        }
    }

    #[test]
    fn header_serde_requires_schema_version_id_timestamps_and_committed_count() {
        let minimal_valid = serde_json::json!({
            "schema_version": 1,
            "id": "20260121-103045-0123456789abcdef",
            "created_at": 1_768_991_445i64,
            "updated_at": 1_768_991_445i64,
            "committed_message_count": 0
        });
        let parsed: SessionHeader =
            serde_json::from_value(minimal_valid.clone()).expect("minimal header parses");
        parsed
            .validate(Some("20260121-103045-0123456789abcdef"))
            .expect("validates");

        for required_key in [
            "schema_version",
            "id",
            "created_at",
            "updated_at",
            "committed_message_count",
        ] {
            let mut obj = minimal_valid.as_object().expect("json object").clone();
            obj.remove(required_key);
            let res: Result<SessionHeader, _> =
                serde_json::from_value(serde_json::Value::Object(obj));
            assert!(
                res.is_err(),
                "missing {required_key} must fail deserialization"
            );
        }

        let mut bad_ver = sample_header();
        bad_ver.schema_version = 2;
        assert!(matches!(
            bad_ver.validate(None),
            Err(SessionError::UnsupportedSchemaVersion { found: 2 })
        ));

        let header = sample_header();
        assert!(matches!(
            header.validate(Some("20260121-103045-ffffffffffffffff")),
            Err(SessionError::HeaderIdMismatch { .. })
        ));

        let mut bad_cost = sample_header();
        bad_cost.cumulative_cost_usd = f64::NAN;
        assert!(matches!(
            bad_cost.validate(None),
            Err(SessionError::InvalidHeader(_))
        ));
        bad_cost.cumulative_cost_usd = f64::INFINITY;
        assert!(matches!(
            bad_cost.validate(None),
            Err(SessionError::InvalidHeader(_))
        ));

        let val = serde_json::to_value(&header).expect("serialize minimal header");
        let obj = val.as_object().expect("header json object");
        assert!(!obj.contains_key("messages"));
        for omitted in [
            "plan",
            "goal",
            "system_prompt",
            "parent_id",
            "effort",
            "tools",
        ] {
            assert!(
                !obj.contains_key(omitted),
                "{omitted} should be omitted when default/empty"
            );
        }

        let mut full = sample_header();
        full.plan = true;
        full.goal = "ship".to_string();
        full.system_prompt = "sys".to_string();
        full.parent_id = "20260120-000000-0123456789abcdef".to_string();
        full.effort = "high".to_string();
        full.tools = vec!["bash".to_string(), "read".to_string()];
        let full_json = serde_json::to_string(&full).expect("serialize full header");
        let roundtrip: SessionHeader = serde_json::from_str(&full_json).expect("deserialize full");
        assert_eq!(roundtrip, full);

        let info = SessionInfo::from(&full);
        assert_eq!(info.id, full.id);
        assert_eq!(info.turns, full.turns);
        assert_eq!(info.parent_id, full.parent_id);
        assert_eq!(info.cwd, full.cwd);
    }

    #[test]
    fn disk_message_roundtrip_strips_transient_fields_and_validates_required() {
        let msg = Message {
            role: "assistant".to_string(),
            content: "checking".to_string(),
            name: String::new(),
            tool_call_id: String::new(),
            tool_calls: vec![ToolCall {
                index: Some(3),
                id: "call_1".to_string(),
                kind: "function".to_string(),
                name: "read".to_string(),
                arguments: "{\"path\":\"a.txt\"}".to_string(),
            }],
            images: vec![ImagePart {
                asset: "img/shot.png".to_string(),
                url: "data:image/png;base64,AAAA".to_string(),
            }],
            files: vec![
                FilePart {
                    asset: "doc/a.pdf".to_string(),
                    file_id: "file_1".to_string(),
                    expires_at: 0,
                    purpose: "assistants".to_string(),
                },
                FilePart {
                    asset: String::new(),
                    file_id: "file_2".to_string(),
                    expires_at: 1_800_000_000,
                    purpose: "user_data".to_string(),
                },
            ],
            reasoning_content: String::new(),
            predicted_next: String::new(),
        };

        let disk = DiskMessage::from_message(&msg, 2).expect("from_message");
        let val = serde_json::to_value(&disk).expect("serialize disk message");
        let obj = val.as_object().expect("message object");
        assert!(!obj.contains_key("schema_version"));
        assert!(!obj.contains_key("reasoning_content"));
        assert!(!obj.contains_key("predicted_next"));
        assert!(!obj.contains_key("name"));
        assert!(!obj.contains_key("tool_call_id"));

        let tc_obj = obj["tool_calls"][0].as_object().expect("tool_call object");
        assert!(!tc_obj.contains_key("index"));

        let img_obj = obj["images"][0].as_object().expect("image object");
        assert!(!img_obj.contains_key("url"));

        let file0_obj = obj["files"][0].as_object().expect("file 0 object");
        assert!(!file0_obj.contains_key("expires_at"));
        let file1_obj = obj["files"][1].as_object().expect("file 1 object");
        assert_eq!(file1_obj["expires_at"], 1_800_000_000);

        let json_line = serde_json::to_string(&disk).expect("to_string");
        let decoded: DiskMessage = serde_json::from_str(&json_line).expect("from_str");
        decoded.validate(2).expect("decoded validates");
        let restored = decoded.into_message();
        assert_eq!(restored.tool_calls[0].index, None);
        assert_eq!(restored.images[0].url, "");
        assert_eq!(restored.files[0], msg.files[0]);
        assert_eq!(restored.files[1], msg.files[1]);

        let mut empty_role = msg.clone();
        empty_role.role.clear();
        assert!(matches!(
            DiskMessage::from_message(&empty_role, 3),
            Err(SessionError::InvalidMessage { line: 3, .. })
        ));

        let mut empty_tc_id = msg.clone();
        empty_tc_id.tool_calls[0].id.clear();
        assert!(matches!(
            DiskMessage::from_message(&empty_tc_id, 4),
            Err(SessionError::InvalidMessage { line: 4, .. })
        ));

        let mut empty_tc_name = msg.clone();
        empty_tc_name.tool_calls[0].name.clear();
        assert!(matches!(
            DiskMessage::from_message(&empty_tc_name, 5),
            Err(SessionError::InvalidMessage { line: 5, .. })
        ));

        let mut empty_img_asset = msg;
        empty_img_asset.images[0].asset.clear();
        assert!(matches!(
            DiskMessage::from_message(&empty_img_asset, 6),
            Err(SessionError::InvalidMessage { line: 6, .. })
        ));
    }

    #[test]
    fn repair_drops_trailing_orphan_tool_calls() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        session.messages = vec![
            user_msg("hi"),
            assistant_msg("calling", vec![tc("c1", "bash")]),
        ];
        session.committed_message_count = 2;

        let dropped = session.repair();
        assert_eq!(dropped, 1);
        assert_eq!(session.messages, vec![user_msg("hi")]);
        assert_eq!(session.committed_message_count, 1);
    }

    #[test]
    fn repair_leaves_valid_history_alone() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        let original = vec![
            user_msg("run"),
            assistant_msg("", vec![tc("c1", "bash"), tc("c2", "read")]),
            tool_msg("c1", "ok1"),
            tool_msg("c2", "ok2"),
            assistant_msg("done", vec![]),
        ];
        session.messages = original.clone();
        session.committed_message_count = original.len();

        let dropped = session.repair();
        assert_eq!(dropped, 0);
        assert_eq!(session.messages, original);
        assert_eq!(session.committed_message_count, original.len());
    }

    #[test]
    fn repair_preserves_later_valid_batch_when_earlier_batch_has_orphan() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        let original = vec![
            user_msg("first"),
            assistant_msg("", vec![tc("c_orphan", "bash")]),
            user_msg("second"),
            assistant_msg("", vec![tc("c_valid", "read")]),
            tool_msg("c_valid", "file contents"),
        ];
        session.messages = original.clone();
        session.committed_message_count = original.len();

        let dropped = session.repair();
        assert_eq!(dropped, 0);
        assert_eq!(session.messages, original);
    }

    #[test]
    fn repair_partial_multi_call_still_counts_as_orphan() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        session.messages = vec![
            user_msg("run two"),
            assistant_msg("", vec![tc("c1", "bash"), tc("c2", "read")]),
            tool_msg("c1", "only first"),
        ];
        session.committed_message_count = 3;

        let dropped = session.repair();
        assert_eq!(dropped, 2);
        assert_eq!(session.messages, vec![user_msg("run two")]);
        assert_eq!(session.committed_message_count, 1);
    }

    #[test]
    fn repair_backfills_empty_tool_content() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        session.messages = vec![
            user_msg("run"),
            assistant_msg("", vec![tc("c1", "bash"), tc("c2", "read")]),
            tool_msg("c1", ""),
            tool_msg("c2", "non-empty"),
        ];

        let dropped = session.repair();
        assert_eq!(dropped, 0);
        assert_eq!(session.messages[2].content, EMPTY_TOOL_CONTENT_PLACEHOLDER);
        assert_eq!(session.messages[3].content, "non-empty");
    }

    #[test]
    fn repair_backfill_does_not_touch_other_roles() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        session.messages = vec![
            Message {
                role: "system".to_string(),
                content: String::new(),
                ..Default::default()
            },
            user_msg(""),
            assistant_msg("", vec![]),
        ];

        let dropped = session.repair();
        assert_eq!(dropped, 0);
        assert_eq!(session.messages[0].content, "");
        assert_eq!(session.messages[1].content, "");
        assert_eq!(session.messages[2].content, "");
    }

    #[test]
    fn repair_happy_path_no_tool_calls_anywhere() {
        let mut session =
            Session::new_at("m", "/cwd", "", false, false, 1_768_991_445).expect("session");
        let original = vec![user_msg("hello"), assistant_msg("hi there", vec![])];
        session.messages = original.clone();

        let dropped = session.repair();
        assert_eq!(dropped, 0);
        assert_eq!(session.messages, original);
    }

    #[test]
    fn fork_creates_new_id_parent_link_resets_counters_and_deep_copies() {
        let mut parent = Session::new_at(
            "deepseek-reasoner",
            "/repo",
            "be terse",
            true,
            true,
            1_768_991_445,
        )
        .expect("parent session");
        parent.turns = 4;
        parent.tool_calls = 9;
        parent.usage = Usage {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            prompt_cache_hit_tokens: 80,
            prompt_cache_miss_tokens: 20,
        };
        parent.cumulative_cost_usd = 0.42;
        parent.goal = "fix bug".to_string();
        parent.effort = "high".to_string();
        parent.tools = vec!["bash".to_string(), "edit".to_string()];
        parent.committed_message_count = 2;
        parent.messages = vec![user_msg("hello"), assistant_msg("world", vec![])];

        let mut child = parent.fork_at(1_768_992_000).expect("fork_at");
        validate_id(&child.id).expect("valid forked id");
        assert_ne!(child.id, parent.id);
        assert_eq!(child.schema_version, SCHEMA_VERSION);
        assert_eq!(child.created_at, 1_768_992_000);
        assert_eq!(child.updated_at, 1_768_992_000);
        assert_eq!(child.parent_id, parent.id);
        assert_eq!(child.model, parent.model);
        assert_eq!(child.yolo, parent.yolo);
        assert_eq!(child.plan, parent.plan);
        assert_eq!(child.cwd, parent.cwd);
        assert_eq!(child.system_prompt, parent.system_prompt);

        assert_eq!(child.turns, 0);
        assert_eq!(child.tool_calls, 0);
        assert_eq!(child.usage, Usage::default());
        assert_eq!(child.cumulative_cost_usd, 0.0);
        assert_eq!(child.goal, "");
        assert_eq!(child.effort, "");
        assert!(child.tools.is_empty());
        assert_eq!(child.committed_message_count, 0);

        assert_eq!(child.messages, parent.messages);
        child.messages.push(user_msg("branch only"));
        assert_eq!(parent.messages.len(), 2);
    }
}
