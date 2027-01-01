use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, write::GzEncoder};
use http::{HeaderMap, HeaderValue, header};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::OnceLock;

pub(super) const PAGE: &[u8] = include_bytes!("../../../../assets/webfrontend.html");

pub(super) fn csp() -> &'static str {
    static CSP: OnceLock<String> = OnceLock::new();
    CSP.get_or_init(|| {
        let mut policy = String::from("default-src 'self'");
        for tag in ["script", "style"] {
            let mut blocks = inline_blocks(tag);
            if let Some(first) = blocks.next() {
                write!(policy, "; {tag}-src 'self'").expect("write CSP directive");
                for content in std::iter::once(first).chain(blocks) {
                    let hash = STANDARD.encode(Sha256::digest(content));
                    write!(policy, " 'sha256-{hash}'").expect("write CSP hash");
                }
            }
        }
        policy
    })
}

fn inline_blocks(tag: &'static str) -> impl Iterator<Item = &'static [u8]> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut remaining = std::str::from_utf8(PAGE).expect("frozen HTML is UTF-8");
    std::iter::from_fn(move || {
        while let Some((_, after_open)) = remaining.split_once(&open) {
            remaining = after_open;
            if after_open.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let (_, after_attrs) = after_open.split_once('>')?;
            let (content, after_close) = after_attrs.split_once(&close)?;
            remaining = after_close;
            return Some(content.as_bytes());
        }
        None
    })
}

/// Apply negotiation headers even when a streaming body must bypass compression.
pub(super) fn prepare_headers(headers: &mut HeaderMap, accept_encoding: &str, head: bool) -> bool {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(csp()),
    );
    if head
        || !accept_encoding
            .split(',')
            .any(|item| field(item).eq_ignore_ascii_case("gzip"))
    {
        return false;
    }

    let vary = headers
        .entry(header::VARY)
        .or_insert(HeaderValue::from_static("Accept-Encoding"));
    if vary.is_empty() {
        *vary = HeaderValue::from_static("Accept-Encoding");
    }
    true
}

pub(super) fn decorate(
    headers: &mut HeaderMap,
    body: &mut Vec<u8>,
    accept_encoding: &str,
    head: bool,
) {
    if !prepare_headers(headers, accept_encoding, head) {
        return;
    }
    let already_encoded = headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|value| !value.is_empty());
    let compressible = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            matches!(
                field(value).to_ascii_lowercase().as_str(),
                "text/html"
                    | "text/css"
                    | "text/plain"
                    | "application/javascript"
                    | "application/json"
            )
        });
    if compressible && !already_encoded {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        if let Ok(encoded) = encoder.write_all(body).and_then(|()| encoder.finish()) {
            *body = encoded;
            headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            headers.remove(header::CONTENT_LENGTH);
        }
    }
}

fn field(value: &str) -> &str {
    value.split(';').next().unwrap_or_default().trim()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::GzDecoder;
    use http::{HeaderMap, HeaderValue, header};
    use std::io::Read;

    #[test]
    fn csp_pins_only_the_inline_script_and_style_of_the_frozen_page() {
        assert_eq!(
            csp(),
            concat!(
                "default-src 'self'; script-src 'self' ",
                "'sha256-i1BOlKP6fuHQV/yZgdrBDZkVJAK+4vjXATD4Ke8/0Hw='; style-src 'self' ",
                "'sha256-g7wlLi6f/WnTH2LRrYAHQs9ydViyPHDAfh+Q3SveFS8='"
            )
        );
    }

    #[test]
    fn frozen_page_loads_no_external_assets() {
        let page = std::str::from_utf8(PAGE).unwrap().to_ascii_lowercase();
        assert!(!page.contains("@import"));
        assert!(!page.contains("url("));
        for (before, after) in page.split('=').zip(page.split('=').skip(1)) {
            let attribute = before.split_whitespace().next_back();
            if matches!(attribute, Some("src" | "href")) {
                let target = after
                    .trim_start()
                    .trim_start_matches(['\'', '"'])
                    .trim_start();
                assert!(
                    !["//", "http://", "https://"]
                        .iter()
                        .any(|prefix| target.starts_with(prefix)),
                    "external asset: {target}"
                );
            }
        }
    }

    #[test]
    fn frozen_page_creates_code_blocks_without_html_parsing_sinks() {
        let page = std::str::from_utf8(PAGE).unwrap();
        for sink in ["innerHTML", "insertAdjacentHTML", "document.write"] {
            assert!(!page.contains(sink), "{sink}");
        }
        assert!(page.contains("document.createElement('pre')"));
    }

    #[test]
    fn negotiated_gzip_roundtrips_html_and_json() {
        for (content_type, original, vary) in [
            ("text/html; charset=utf-8", PAGE, None),
            (
                "Application/JSON",
                b"{\"ok\":true}".as_slice(),
                Some("Origin"),
            ),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(original.len()));
            if let Some(vary) = vary {
                headers.insert(header::VARY, HeaderValue::from_static(vary));
            }
            let mut body = original.to_vec();
            decorate(&mut headers, &mut body, "br, GZIP ;q=0", false);
            assert_eq!(headers[header::CONTENT_ENCODING], "gzip");
            assert!(!headers.contains_key(header::CONTENT_LENGTH));
            assert_eq!(headers[header::VARY], vary.unwrap_or("Accept-Encoding"));
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], csp());
            let mut decoded = Vec::new();
            GzDecoder::new(body.as_slice())
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, original);
        }
    }

    #[test]
    fn head_sse_preencoded_and_identity_have_no_gzip_body() {
        for (head, content_type, coding, accept, vary) in [
            (true, "text/html", None, "gzip", None),
            (
                false,
                "text/event-stream",
                None,
                "gzip",
                Some("Accept-Encoding"),
            ),
            (
                false,
                "application/json",
                Some("br"),
                "gzip",
                Some("Accept-Encoding"),
            ),
            (false, "text/plain", None, "br, gzipx", None),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(coding) = coding {
                headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static(coding));
            }
            headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            let mut body = b"response".to_vec();
            decorate(&mut headers, &mut body, accept, head);
            assert_eq!(body, b"response");
            assert_eq!(
                headers
                    .get(header::CONTENT_ENCODING)
                    .map(|head| head.to_str().unwrap()),
                coding
            );
            assert_eq!(
                headers.get(header::VARY).map(|head| head.to_str().unwrap()),
                vary
            );
        }
    }
}
