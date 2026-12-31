use serde::Deserialize;
use serde_json::value::RawValue;

use super::{
    CODE_INVALID_REQUEST, CODE_PARSE_ERROR, Registry, Request, Response, RpcError, raw_null_id,
};

/// Processes one asset-plane request. A valid notification produces no response or method call.
pub async fn dispatch_asset(registry: &Registry, body: &[u8]) -> Option<Response> {
    let raw = match serde_json::from_slice::<&RawValue>(body) {
        Ok(raw) => raw,
        Err(error) => {
            return Some(Response::error(
                raw_null_id(),
                RpcError::new(CODE_PARSE_ERROR, format!("parse error: {error}")),
            ));
        }
    };
    if !raw.get().starts_with('{') {
        return Some(Response::error(
            raw_null_id(),
            RpcError::new(CODE_INVALID_REQUEST, "request must be an object"),
        ));
    }
    let request: Request = match serde_json::from_str(raw.get()) {
        Ok(request) => request,
        Err(error) => {
            #[derive(Deserialize)]
            struct RecoverId {
                id: Option<Box<RawValue>>,
            }
            let id = serde_json::from_str::<RecoverId>(raw.get())
                .ok()
                .and_then(|request| request.id)
                .unwrap_or_else(raw_null_id);
            return Some(Response::error(
                id,
                RpcError::new(CODE_INVALID_REQUEST, format!("invalid request: {error}")),
            ));
        }
    };
    if let Err(error) = request.validate() {
        return Some(Response::error(
            request.id.unwrap_or_else(raw_null_id),
            error,
        ));
    }
    if request.is_notification() {
        return None;
    }

    let id = request.id.unwrap_or_else(raw_null_id);
    match registry.dispatch(&request.method, request.params).await {
        Ok(value) => Some(
            Response::result(id.clone(), &value).unwrap_or_else(|error| Response::error(id, error)),
        ),
        Err(error) => Some(Response::error(id, error)),
    }
}
