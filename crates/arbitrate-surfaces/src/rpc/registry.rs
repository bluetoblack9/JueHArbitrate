//! Transport-agnostic JSON-RPC 2.0 method dispatch table.

use super::types::{CODE_METHOD_NOT_FOUND, RpcError};
use serde_json::{Value, value::RawValue};
use std::{collections::HashMap, future::Future, pin::Pin, sync::Arc};

/// Future returned by an RPC method handler.
pub type MethodFuture = Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send>>;

/// Type-erased RPC method handler registered at startup.
pub type MethodFn = Arc<dyn Fn(Option<Box<RawValue>>) -> MethodFuture + Send + Sync>;

/// Startup-registered, read-only concurrent JSON-RPC 2.0 method registry.
#[derive(Default)]
pub struct Registry {
    methods: HashMap<String, MethodFn>,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            methods: HashMap::new(),
        }
    }

    /// Registers `handler` under `name`; later registrations overwrite earlier ones.
    pub fn register(&mut self, name: impl Into<String>, handler: MethodFn) {
        self.methods.insert(name.into(), handler);
    }

    pub fn contains(&self, name: &str) -> bool {
        self.methods.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.methods.len()
    }

    pub fn is_empty(&self) -> bool {
        self.methods.is_empty()
    }

    /// Dispatches one call; unknown names return `CODE_METHOD_NOT_FOUND` (`-32601`).
    pub fn dispatch(&self, name: &str, params: Option<Box<RawValue>>) -> MethodFuture {
        match self.methods.get(name) {
            Some(handler) => handler(params),
            None => {
                let err = RpcError::new(CODE_METHOD_NOT_FOUND, format!("method not found: {name}"));
                Box::pin(async move { Err(err) })
            }
        }
    }
}
