use arbitrate_core::types::Usage;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::Error;
use crate::client::{Client, decode_success};
use crate::wire::{EncodeError, InboundUsage, MODEL_V41_FLASH, WireObject};

const ENDPOINT_FIM: &str = "/beta/completions";

#[derive(Debug, Clone, Default)]
pub struct FimRequest {
    pub model: String,
    pub prompt: String,
    pub suffix: String,
    pub max_tokens: i64,
    pub temperature: Option<f64>,
    pub stop: Vec<String>,
}

#[derive(Debug, Default)]
pub struct FimChoice {
    pub index: i64,
    pub text: String,
    pub finish_reason: String,
}

#[derive(Debug, Default)]
pub struct FimResponse {
    pub id: String,
    pub object: String,
    pub choices: Vec<FimChoice>,
    pub usage: Usage,
}

#[derive(Serialize)]
struct OutboundFim<'a> {
    model: &'a str,
    prompt: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    suffix: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f64>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    stop: &'a [String],
}

#[derive(Deserialize)]
struct InboundFim {
    id: Option<String>,
    object: Option<String>,
    choices: Option<Vec<WireObject<InboundChoice>>>,
    usage: Option<WireObject<InboundUsage>>,
}

#[derive(Deserialize)]
struct InboundChoice {
    index: Option<i64>,
    text: Option<String>,
    finish_reason: Option<String>,
}

fn decode_fim(body: &[u8]) -> Result<FimResponse, serde_json::Error> {
    let WireObject(response): WireObject<InboundFim> = serde_json::from_slice(body)?;
    Ok(FimResponse {
        id: response.id.unwrap_or_default(),
        object: response.object.unwrap_or_default(),
        choices: response
            .choices
            .unwrap_or_default()
            .into_iter()
            .map(|WireObject(choice)| FimChoice {
                index: choice.index.unwrap_or_default(),
                text: choice.text.unwrap_or_default(),
                finish_reason: choice.finish_reason.unwrap_or_default(),
            })
            .collect(),
        usage: response
            .usage
            .map(|WireObject(usage)| usage.into())
            .unwrap_or_default(),
    })
}

impl Client {
    pub async fn fim(
        &self,
        request: &FimRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<FimResponse, Error> {
        if request.prompt.is_empty() {
            return Err(Error::RequestConfig(
                "fim requires a non-empty prompt".into(),
            ));
        }
        if request.temperature.is_some_and(|value| !value.is_finite()) {
            return Err(Error::Encode(EncodeError::NonFinite("temperature")));
        }
        let model = if request.model.is_empty() {
            MODEL_V41_FLASH
        } else {
            &request.model
        };
        let outbound = OutboundFim {
            model,
            prompt: &request.prompt,
            suffix: &request.suffix,
            max_tokens: (request.max_tokens != 0).then_some(request.max_tokens),
            temperature: request.temperature,
            stop: &request.stop,
        };
        let body = serde_json::to_vec(&outbound)
            .map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_FIM, body.clone().into())
                .await?;
            decode_success(response, decode_fim).await
        })
        .await
    }
}
