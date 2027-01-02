//! Remote control plane public ports, persistence, executor, router, and serve supervisor.

mod audio;
pub mod bindings;
#[cfg(feature = "feishu")]
pub mod feishu;
pub mod speaker;
pub mod voice;
pub use speaker::Speaker;
pub use voice::{DeepSeekVoiceAsr, VoiceAsr, VoiceFrontend};
pub mod executor;
pub mod fake;
pub mod frontend;
pub mod router;
pub mod serve;
mod web;
mod web_auth;
mod web_rpc;
mod web_static;
mod web_stream;
mod web_subagents;
mod web_topic;
pub use web::{DEFAULT_WEB_ADDR, WebConfig, WebFrontend};
pub use web_stream::WebPush;

pub use bindings::{BINDINGS_SCHEMA_VERSION, Binding, BindingStore, BindingStoreError, ClockFn};
pub use executor::{
    DEFAULT_EXEC_MAX_PARALLEL, DEFAULT_EXEC_TIMEOUT, EXEC_KILL_WAIT_GRACE, ExecRequest, ExecResult,
    Executor, ExecutorConfig, ExecutorError,
};
pub use fake::FakeFrontend;
pub use frontend::{
    BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply, RunEvent, StreamSender,
};
pub use router::{DEFAULT_DEDUP_CAPACITY, ReplySpeaker, Router, RouterConfig, UNBOUND_HINT};
pub use serve::{
    DEFAULT_SERVE_DRAIN_WAIT, DEFAULT_SERVE_HANDLER_GRACE, DEFAULT_SERVE_QUEUE_DEPTH, EXIT_CLEAN,
    EXIT_DRAIN_INCOMPLETE, EXIT_FRONTENDS_DOWN, ServeConfig, ServeError, ServeSource, exit_code,
    serve,
};
