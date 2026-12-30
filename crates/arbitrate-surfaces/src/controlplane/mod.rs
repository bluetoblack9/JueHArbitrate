//! Remote control plane public ports and shared domain types.

pub mod frontend;

pub use frontend::{
    BoxFuture, ConvID, Frontend, FrontendError, Inbound, Reply, RunEvent, StreamSender,
};
