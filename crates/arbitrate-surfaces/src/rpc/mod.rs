//! Transport-agnostic JSON-RPC 2.0 envelope, error codes, and method registry.

pub mod registry;
pub mod types;

pub use registry::{MethodFn, MethodFuture, Registry};
pub use types::{
    CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_INVALID_REQUEST, CODE_MEMORY_NOT_FOUND,
    CODE_METHOD_NOT_FOUND, CODE_PARSE_ERROR, CODE_PERMISSION_DENIED, CODE_PROJECT_NOT_FOUND,
    CODE_RATE_LIMITED, CODE_SESSION_NOT_FOUND, Request, Response, RpcError, raw_null_id,
};
