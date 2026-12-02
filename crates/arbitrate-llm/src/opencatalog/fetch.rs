use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Method, Response, Url};

use crate::transport::{DEFAULT_CATALOG_TIMEOUT, Transport, TransportClient};

use super::{CatalogError, Snapshot, parse};

pub const DEFAULT_MODELS_URL: &str = "https://opencode.ai/inference/go/v1/models";
const MODELS_PATH: &str = "models";
const MAX_BODY_BYTES: usize = 1 << 20;
const MAX_ERROR_BYTES: usize = 512;

#[derive(Clone)]
pub struct CatalogClient {
    transport: Transport,
}

pub fn default_client(use_system_proxy: bool) -> Result<CatalogClient, CatalogError> {
    let mut base = Url::parse(DEFAULT_MODELS_URL).map_err(|_| CatalogError::RequestConfig)?;
    base.path_segments_mut()
        .map_err(|_| CatalogError::RequestConfig)?
        .pop()
        .push("");
    let client =
        TransportClient::new(HeaderMap::new(), use_system_proxy).map_err(transport_error)?;
    CatalogClient::with_options(base, client, DEFAULT_CATALOG_TIMEOUT)
}

impl CatalogClient {
    pub fn with_options(
        base: Url,
        client: TransportClient,
        timeout: Duration,
    ) -> Result<Self, CatalogError> {
        if !matches!(base.scheme(), "http" | "https")
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err(CatalogError::RequestConfig);
        }
        Ok(Self {
            transport: Transport::new(client, base, timeout),
        })
    }

    pub async fn fetch(&self, api_key: &str) -> Result<Snapshot, CatalogError> {
        let api_key = api_key.trim();
        if api_key.is_empty() {
            return Err(CatalogError::MissingKey);
        }
        if !api_key.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(CatalogError::RequestConfig);
        }
        let mut authorization = HeaderValue::try_from(format!("Bearer {api_key}"))
            .map_err(|_| CatalogError::RequestConfig)?;
        authorization.set_sensitive(true);
        let mut response = self
            .transport
            .request(Method::GET, MODELS_PATH)
            .map_err(|_| CatalogError::RequestConfig)?
            .header(AUTHORIZATION, authorization)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(transport_error)?;

        let status = response.status();
        if !status.is_success() {
            return Err(CatalogError::HttpStatus {
                status: status.as_u16(),
                body_prefix: error_prefix(&mut response, api_key).await,
            });
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_BODY_BYTES as u64)
        {
            return Err(CatalogError::BodyTooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if chunk.len() > MAX_BODY_BYTES - body.len() {
                return Err(CatalogError::BodyTooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        parse(&body, now_unix)
    }
}

fn transport_error(error: reqwest::Error) -> CatalogError {
    CatalogError::Transport(error.without_url())
}

async fn error_prefix(response: &mut Response, api_key: &str) -> String {
    let mut raw = Vec::new();
    let mut cut = false;
    while raw.len() < MAX_ERROR_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let remaining = MAX_ERROR_BYTES - raw.len();
                if chunk.len() > remaining {
                    raw.extend_from_slice(&chunk[..remaining]);
                    cut = true;
                    break;
                }
                raw.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
    }
    if !cut && raw.len() == MAX_ERROR_BYTES {
        cut = true;
    }

    let end = if cut {
        trim_incomplete_utf8_tail(&raw)
    } else {
        raw.len()
    };
    let text = String::from_utf8_lossy(&raw[..end]);
    if has_percent_escape(&text, cut) {
        return String::new();
    }
    // Lossy decoding cannot introduce characters from the printable ASCII key.
    let mut end = before_secret(text.as_bytes(), api_key.as_bytes(), cut)
        .min(before_unescaped_secret(&text, api_key, cut))
        .min(MAX_ERROR_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim().to_owned()
}

fn has_percent_escape(text: &str, cut: bool) -> bool {
    text.match_indices('%')
        .any(|(start, _)| match &text.as_bytes()[start + 1..] {
            [first, second, ..] => first.is_ascii_hexdigit() && second.is_ascii_hexdigit(),
            [first] => cut && first.is_ascii_hexdigit(),
            [] => cut,
        })
}

fn before_secret(bytes: &[u8], secret: &[u8], cut: bool) -> usize {
    if let Some(start) = bytes.windows(secret.len()).position(|part| part == secret) {
        return start;
    }
    if !cut {
        return bytes.len();
    }
    // A cut body can end partway through a reflected key.
    let shared = (1..=bytes.len().min(secret.len() - 1))
        .rev()
        .find(|&len| bytes.ends_with(&secret[..len]))
        .unwrap_or_default();
    bytes.len() - shared
}

fn before_unescaped_secret(text: &str, secret: &str, cut: bool) -> usize {
    if !text.contains('\\') {
        return text.len();
    }
    let mut decoded = String::with_capacity(text.len());
    let mut origins = Vec::with_capacity(text.len());
    let mut chars = text.char_indices().peekable();
    let mut stop_at = text.len();

    while let Some((start, ch)) = chars.next() {
        if ch != '\\' {
            push_mapped(&mut decoded, &mut origins, ch, start);
            continue;
        }
        let Some((_, esc)) = chars.next() else {
            stop_at = start;
            break;
        };
        let value = match esc {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{0008}',
            'f' => '\u{000C}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => {
                let Some(unit) = take_hex4(&mut chars) else {
                    stop_at = start;
                    break;
                };
                if (0xD800..=0xDBFF).contains(&unit) {
                    let paired = chars.next().is_some_and(|(_, c)| c == '\\')
                        && chars.next().is_some_and(|(_, c)| c == 'u');
                    let Some(low) = paired
                        .then(|| take_hex4(&mut chars))
                        .flatten()
                        .filter(|low| (0xDC00..=0xDFFF).contains(low))
                    else {
                        stop_at = start;
                        break;
                    };
                    let code =
                        0x10000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
                    let Some(scalar) = char::from_u32(code) else {
                        stop_at = start;
                        break;
                    };
                    scalar
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    stop_at = start;
                    break;
                } else {
                    let Some(scalar) = char::from_u32(u32::from(unit)) else {
                        stop_at = start;
                        break;
                    };
                    scalar
                }
            }
            _ => {
                stop_at = start;
                break;
            }
        };
        push_mapped(&mut decoded, &mut origins, value, start);
    }

    let truncated = cut || stop_at < text.len();
    if has_percent_escape(&decoded, truncated) {
        return 0;
    }
    if let Some(pos) = decoded.find(secret) {
        return origins[pos];
    }
    if truncated {
        let max = decoded.len().min(secret.len().saturating_sub(1));
        if let Some(len) = (1..=max)
            .rev()
            .find(|&len| decoded.as_bytes().ends_with(&secret.as_bytes()[..len]))
        {
            return origins[decoded.len() - len];
        }
    }
    stop_at
}

fn push_mapped(decoded: &mut String, origins: &mut Vec<usize>, ch: char, start: usize) {
    let mut buf = [0u8; 4];
    let encoded = ch.encode_utf8(&mut buf);
    decoded.push_str(encoded);
    origins.resize(decoded.len(), start);
}

fn take_hex4(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>) -> Option<u16> {
    let mut value = 0u16;
    for _ in 0..4 {
        let (_, ch) = chars.next()?;
        let digit = ch.to_digit(16)?;
        value = (value << 4) | digit as u16;
    }
    Some(value)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> usize {
    let start = bytes.len().saturating_sub(3);
    for idx in (start..bytes.len()).rev() {
        let byte = bytes[idx];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let expected = match byte {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => return bytes.len(),
        };
        return if bytes.len() - idx < expected {
            idx
        } else {
            bytes.len()
        };
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_request_uses_the_production_url_and_five_second_budget() {
        let request = default_client(false)
            .unwrap()
            .transport
            .request(Method::GET, MODELS_PATH)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://opencode.ai/inference/go/v1/models"
        );
        assert_eq!(request.timeout(), Some(&Duration::from_secs(5)));
    }
}
