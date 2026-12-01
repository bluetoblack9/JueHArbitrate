use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::Error;
use crate::client::{Client, decode_success};
use crate::wire::{EncodeError, WireObject};

const ENDPOINT_SEARCH: &str = "/v1/tools/search";
pub const SEARCH_QUERY_MAX_CHARS: usize = 128;
pub const SEARCH_COUNT_MAX: i64 = 50;

#[derive(Debug, Clone, Default)]
pub struct SearchRequest {
    pub query: String,
    /// Zero leaves the result count to the server.
    pub count: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct SearchResult {
    pub rerank_score: f64,
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub summary: String,
    /// Always empty in standalone search responses.
    #[serde(skip_deserializing)]
    pub content: String,
    pub site_name: Option<String>,
    pub site_icon: Option<String>,
    /// Original RFC 3339 timestamp, including its offset when present.
    #[serde(default, deserialize_with = "deserialize_search_date")]
    pub date: Option<String>,
    pub authority: i64,
}

#[derive(Debug, Default)]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
}

#[derive(Serialize)]
struct OutboundSearch<'a> {
    query: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<i64>,
}

#[derive(Deserialize)]
struct InboundSearch {
    results: Option<Vec<WireObject<SearchResult>>>,
}

fn deserialize_search_date<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let date = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    if date
        .as_deref()
        .is_some_and(|value| validate_search_timestamp(value.as_bytes()).is_none())
    {
        return Err(serde::de::Error::custom(
            "date must be an RFC 3339 timestamp",
        ));
    }
    Ok(date)
}

fn validate_search_timestamp(bytes: &[u8]) -> Option<()> {
    fn decimal(digits: &[u8]) -> Option<u16> {
        digits.iter().try_fold(0, |value, &digit| match digit {
            b'0'..=b'9' => Some(value * 10 + u16::from(digit - b'0')),
            _ => None,
        })
    }

    let (date_time, suffix) = bytes.split_at_checked(19)?;
    if date_time[4] != b'-'
        || date_time[7] != b'-'
        || !matches!(date_time[10], b'T' | b't')
        || date_time[13] != b':'
        || date_time[16] != b':'
    {
        return None;
    }

    let year = decimal(&date_time[..4])?;
    let month = decimal(&date_time[5..7])?;
    let day = decimal(&date_time[8..10])?;
    let hour = decimal(&date_time[11..13])?;
    let minute = decimal(&date_time[14..16])?;
    let second = decimal(&date_time[17..19])?;

    let leap_year =
        year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let month_days = match month {
        2 if leap_year => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    // Accept the leap-second notation without consulting a leap-second table.
    if !(1..=month_days).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let offset = if let Some(fraction) = suffix.strip_prefix(b".") {
        let digit_count = fraction
            .iter()
            .take_while(|digit| digit.is_ascii_digit())
            .count();
        if digit_count == 0 {
            return None;
        }
        &fraction[digit_count..]
    } else {
        suffix
    };

    match offset {
        [b'Z' | b'z'] => Some(()),
        [b'+' | b'-', _, _, b':', _, _]
            if decimal(&offset[1..3])? <= 23 && decimal(&offset[4..6])? <= 59 =>
        {
            Some(())
        }
        _ => None,
    }
}

fn decode_search(body: &[u8]) -> Result<SearchResponse, serde_json::Error> {
    let WireObject(response): WireObject<InboundSearch> = serde_json::from_slice(body)?;
    Ok(SearchResponse {
        results: response
            .results
            .unwrap_or_default()
            .into_iter()
            .map(|WireObject(result)| result)
            .collect(),
    })
}

impl Client {
    pub async fn search(
        &self,
        request: &SearchRequest,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<SearchResponse, Error> {
        let chars = request.query.chars().count();
        if !(1..=SEARCH_QUERY_MAX_CHARS).contains(&chars) {
            return Err(Error::RequestConfig(format!(
                "search query must be 1..={SEARCH_QUERY_MAX_CHARS} characters, got {chars}"
            )));
        }
        if !(0..=SEARCH_COUNT_MAX).contains(&request.count) {
            return Err(Error::RequestConfig(format!(
                "search count must be 0..={SEARCH_COUNT_MAX}, got {}",
                request.count
            )));
        }
        let outbound = OutboundSearch {
            query: &request.query,
            count: (request.count != 0).then_some(request.count),
        };
        let body = serde_json::to_vec(&outbound)
            .map_err(|error| Error::Encode(EncodeError::Json(error)))?;
        self.retry(cancel, || async {
            let response = self
                .send_json_once(ENDPOINT_SEARCH, body.clone().into())
                .await?;
            decode_success(response, decode_search).await
        })
        .await
    }
}
