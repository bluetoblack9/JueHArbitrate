use std::fmt::{self, Write};
use std::sync::Arc;

use arbitrate_core::pricing::search_cost;
use arbitrate_deepseek::{
    Client, Error, SEARCH_COUNT_MAX, SEARCH_QUERY_MAX_CHARS, SearchRequest, SearchResponse,
};
use serde::Deserialize;

use crate::callbacks::CostSink;
use crate::cancel::ExecContext;
use crate::registry::{
    PlanAnalyzeDecision, Tool, ToolError, ToolFuture, floor_char_boundary, missing_field,
    truncate_args, unmarshal_strict,
};

use super::deepseek_request::RequestCancel;
use super::file_query::check_cancelled;

const NAME: &str = "web_search";
const FIELDS: &[&str] = &["query", "count"];
const SCHEMA: &str = r#"{
    "type":"object","additionalProperties":false,"required":["query"],
    "properties":{"query":{"type":"string","minLength":1,"maxLength":128},
        "count":{"type":"integer","minimum":0,"maximum":50,"default":10}}
}"#;
const DEFAULT_COUNT: i64 = 10;
const SUMMARY_CHARS: usize = 1200;
const OUTPUT_BYTES: usize = 64 * 1024;
const OMITTED: &str = "\n… [additional result data omitted]";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Args {
    query: String,
    count: i64,
}

pub struct WebSearch {
    client: Arc<Client>,
    cost: Option<Arc<dyn CostSink>>,
}

impl WebSearch {
    pub fn new(client: Arc<Client>, cost: Option<Arc<dyn CostSink>>) -> Self {
        Self { client, cost }
    }
}

impl Tool for WebSearch {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self) -> &str {
        "Search the web with DeepSeek. Returns ranked titles, links and summaries. Queries support site:, -site: and quoted phrases. A flat search fee applies per successful call."
    }

    fn schema_json(&self) -> &str {
        SCHEMA
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn plan_analyze_check(&self, _: &str) -> PlanAnalyzeDecision {
        PlanAnalyzeDecision::Allow
    }

    fn execute<'a>(&'a self, ctx: &'a ExecContext, raw: &'a str) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: Args = unmarshal_strict(NAME, raw, FIELDS)?;
            if args.query.trim().is_empty() {
                return Err(missing_field(NAME, "query", raw, FIELDS));
            }
            if args.query.chars().count() > SEARCH_QUERY_MAX_CHARS {
                return Err(ToolError::InvalidArgs(format!(
                    "{NAME}: query must be at most {SEARCH_QUERY_MAX_CHARS} characters"
                )));
            }
            let count = match args.count {
                0 => DEFAULT_COUNT,
                n @ 1..=SEARCH_COUNT_MAX => n,
                _ => {
                    return Err(ToolError::InvalidArgs(format!(
                        "{NAME}: count must be between 1 and {SEARCH_COUNT_MAX}"
                    )));
                }
            };
            check_cancelled(ctx)?;
            let cancel = RequestCancel::new(ctx);
            let request = SearchRequest {
                query: args.query,
                count,
            };
            match self.client.search(&request, &mut cancel.receiver()).await {
                Ok(response) => {
                    if let Some(cost) = &self.cost {
                        cost.record_flat_cost(search_cost(1));
                    }
                    Ok(render(&request, &response))
                }
                Err(Error::Cancelled) => Err(ToolError::Cancelled(NAME.into())),
                Err(error) => {
                    check_cancelled(ctx)?;
                    Ok(format!(
                        "[{NAME}: {}] Query: {}\n{}",
                        category(&error),
                        request.query,
                        truncate_args(&error.to_string(), 512),
                    ))
                }
            }
        })
    }
}

fn category(error: &Error) -> String {
    match error {
        Error::Api(error) => match error.status {
            401 | 403 => "auth error".into(),
            429 => "rate limited".into(),
            other => format!("http {other}"),
        },
        Error::Transport(error) if error.is_timeout() => "timeout".into(),
        Error::Exhausted { source, .. } => category(source),
        _ => "search error".into(),
    }
}

#[derive(Default)]
struct Output {
    text: String,
    truncated: bool,
}

impl Write for Output {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if !self.truncated {
            let remaining = OUTPUT_BYTES - self.text.len();
            self.text
                .push_str(&text[..floor_char_boundary(text, remaining)]);
            self.truncated = text.len() > remaining;
        }
        Ok(())
    }
}

fn render(request: &SearchRequest, response: &SearchResponse) -> String {
    if response.results.is_empty() {
        return format!(
            "[{NAME}: no results] Query: {}\nTry broader search terms.",
            request.query
        );
    }
    let count = response.results.len().min(request.count as usize);
    let mut output = Output::default();
    let _ = writeln!(output, "Query: {}\nResults: {count}", request.query);
    for (index, item) in response.results.iter().take(count).enumerate() {
        let title = if item.title.trim().is_empty() {
            "(untitled)"
        } else {
            &item.title
        };
        let date = item.date.as_deref().map(|date| &date[..10]);
        let site = item.site_name.as_deref().filter(|site| !site.is_empty());

        let _ = write!(output, "\n{}. {title}", index + 1);
        match (site, date) {
            (Some(site), Some(date)) => {
                let _ = write!(output, " ({site}, {date})");
            }
            (Some(value), None) | (None, Some(value)) => {
                let _ = write!(output, " ({value})");
            }
            (None, None) => {}
        }
        let _ = writeln!(output);
        if !item.url.is_empty() {
            let _ = writeln!(output, "   {}", item.url);
        }
        let summary = if item.summary.trim().is_empty() {
            &item.snippet
        } else {
            &item.summary
        };
        if let Some((end, _)) = summary.char_indices().nth(SUMMARY_CHARS) {
            let _ = writeln!(output, "   {}…", &summary[..end]);
        } else if !summary.is_empty() {
            let _ = writeln!(output, "   {summary}");
        }
        if output.truncated {
            break;
        }
    }
    let mut text = output.text;
    let end = text.trim_end_matches('\n').len();
    text.truncate(end);
    if output.truncated || response.results.len() > count {
        text.truncate(floor_char_boundary(&text, OUTPUT_BYTES - OMITTED.len()));
        text.push_str(OMITTED);
    }
    text
}
