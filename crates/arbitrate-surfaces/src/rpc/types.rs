//! JSON-RPC 2.0 envelope and error model.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, value::RawValue};
use std::fmt;

/// Standard JSON-RPC 2.0 error codes.
pub const CODE_PARSE_ERROR: i32 = -32700;
pub const CODE_INVALID_REQUEST: i32 = -32600;
pub const CODE_METHOD_NOT_FOUND: i32 = -32601;
pub const CODE_INVALID_PARAMS: i32 = -32602;
pub const CODE_INTERNAL_ERROR: i32 = -32603;

/// Frozen application error codes (`-32001..-32005`).
pub const CODE_SESSION_NOT_FOUND: i32 = -32001;
pub const CODE_MEMORY_NOT_FOUND: i32 = -32002;
pub const CODE_PROJECT_NOT_FOUND: i32 = -32003;
pub const CODE_PERMISSION_DENIED: i32 = -32004;
pub const CODE_RATE_LIMITED: i32 = -32005;

/// JSON-RPC 2.0 error payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: i32, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

impl fmt::Display for RpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "json-rpc {}: {}", self.code, self.message)
    }
}

impl std::error::Error for RpcError {}

/// Returns a raw JSON `null` identifier for responses whose request ID is unavailable.
pub fn raw_null_id() -> Box<RawValue> {
    RawValue::from_string("null".to_owned()).expect("valid JSON null")
}

/// Deserializes a field that is present in the JSON object — preserving explicit `null` as
/// `Some(RawValue("null"))` while absent fields fall through `#[serde(default)]` to `None`.
fn deserialize_present_raw<'de, D>(deserializer: D) -> Result<Option<Box<RawValue>>, D::Error>
where
    D: Deserializer<'de>,
{
    Box::<RawValue>::deserialize(deserializer).map(Some)
}

/// JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub jsonrpc: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_raw"
    )]
    pub id: Option<Box<RawValue>>,
    #[serde(default)]
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Box<RawValue>>,
}

impl Request {
    /// Validates envelope fields beyond JSON syntax (`jsonrpc == "2.0"` and non-empty `method`).
    pub fn validate(&self) -> Result<(), RpcError> {
        if self.jsonrpc != "2.0" {
            return Err(RpcError::new(
                CODE_INVALID_REQUEST,
                r#"jsonrpc must be "2.0""#,
            ));
        }
        if self.method.is_empty() {
            return Err(RpcError::new(CODE_INVALID_REQUEST, "method is required"));
        }
        Ok(())
    }

    /// Returns `true` only when the `"id"` member was absent (explicit `"id": null` is a call).
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// JSON-RPC 2.0 response envelope (`result` and `error` are mutually exclusive).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: Box<RawValue>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_present_raw"
    )]
    pub result: Option<Box<RawValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// Builds a success response, preserving falsy results (`null`, `0`, `false`, `""`).
    pub fn result(id: Box<RawValue>, value: &impl Serialize) -> Result<Self, RpcError> {
        let raw = serde_json::value::to_raw_value(value)
            .map_err(|err| RpcError::new(CODE_INTERNAL_ERROR, format!("marshal result: {err}")))?;
        Ok(Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(raw),
            error: None,
        })
    }

    /// Builds an error response for a recovered or `raw_null_id()` request ID.
    pub fn error(id: Box<RawValue>, error: RpcError) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(error),
        }
    }
}
