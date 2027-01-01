//! The HTTP adapter only frames a single asset call; the registry owns the envelope.
use crate::rpc::{Registry, dispatch_asset};
use http::{Response, StatusCode, header};
use http_body_util::BodyExt;
use hyper::body::Incoming;

pub(super) async fn handle(
    registry: &Registry,
    mut body: Incoming,
) -> Result<Response<Vec<u8>>, (StatusCode, String)> {
    const MAX: usize = 1 << 20;
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame
            .map_err(|e| (StatusCode::BAD_REQUEST, format!("read body: {e}")))?
            .into_data()
        else {
            continue;
        };
        if data.len() > MAX - bytes.len() {
            return Err((StatusCode::PAYLOAD_TOO_LARGE, "body exceeds 1 MiB".into()));
        }
        bytes.extend_from_slice(&data);
    }
    let builder = Response::builder();
    Ok(match dispatch_asset(registry, &bytes).await {
        None => builder.status(StatusCode::NO_CONTENT).body(vec![]).unwrap(),
        Some(response) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&response).expect("validated RPC response"))
            .unwrap(),
    })
}
