use std::cell::RefCell;
use std::str;

use html5ever::LocalName;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer};

pub(super) fn supported_type(content_type: &str) -> Option<String> {
    let media = content_type.split(';').next()?.trim().to_ascii_lowercase();
    matches!(
        media.as_str(),
        "text/html"
            | "text/plain"
            | "text/markdown"
            | "text/xml"
            | "text/csv"
            | "text/javascript"
            | "application/json"
            | "application/xml"
            | "application/rss+xml"
            | "application/atom+xml"
            | "application/ld+json"
            | "application/xhtml+xml"
            | "application/javascript"
    )
    .then_some(media)
}

pub(super) fn body_as_text(bytes: &[u8], truncated: bool) -> std::borrow::Cow<'_, str> {
    let mut bytes = bytes;
    if truncated {
        // Drop an incomplete final source character after the byte cap. Earlier
        // invalid sequences are still rendered as replacement characters.
        let mut remaining = bytes;
        while let Err(error) = str::from_utf8(remaining) {
            let Some(invalid_length) = error.error_len() else {
                bytes = &bytes[..bytes.len() - remaining.len() + error.valid_up_to()];
                break;
            };
            remaining = &remaining[error.valid_up_to() + invalid_length..];
        }
    }
    String::from_utf8_lossy(bytes)
}

pub(super) fn simplify(media: &str, text: &str) -> String {
    if !matches!(media, "text/html" | "application/xhtml+xml") {
        return text.to_owned();
    }
    let input = BufferQueue::default();
    input.push_back(StrTendril::from(text));
    let tokenizer = Tokenizer::new(TextSink::default(), Default::default());
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.0.into_inner().text
}

#[derive(Default)]
struct TextSink(RefCell<Text>);

#[derive(Default)]
struct Text {
    text: String,
    blocked: Vec<LocalName>,
    newlines: usize,
    space: bool,
}

impl Text {
    fn push(&mut self, text: &str) {
        for character in text.chars() {
            match character {
                '\r' | '\n' => {
                    self.newlines = (self.newlines + 1).min(2);
                    self.space = false;
                }
                ch if ch.is_whitespace() => self.space = true,
                ch => {
                    if !self.text.is_empty() {
                        if self.newlines == 2 {
                            self.text.push_str("\n\n");
                        } else if self.newlines == 1 {
                            self.text.push('\n');
                        } else if self.space {
                            self.text.push(' ');
                        }
                    }
                    self.newlines = 0;
                    self.space = false;
                    self.text.push(ch);
                }
            }
        }
    }
}

impl TokenSink for TextSink {
    type Handle = ();

    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<Self::Handle> {
        let mut text = self.0.borrow_mut();
        match token {
            Token::TagToken(tag) => {
                let name = tag.name.as_ref();
                if tag.kind == TagKind::EndTag {
                    if let Some(index) = text
                        .blocked
                        .iter()
                        .rposition(|current| current == &tag.name)
                    {
                        text.blocked.truncate(index);
                    } else if text.blocked.is_empty() && is_block(name) {
                        text.newlines = 2;
                    }
                } else if matches!(
                    name,
                    "script"
                        | "style"
                        | "noscript"
                        | "template"
                        | "iframe"
                        | "object"
                        | "xmp"
                        | "noembed"
                        | "noframes"
                ) {
                    let mode = match name {
                        "script" => TokenSinkResult::RawData(RawKind::ScriptData),
                        "style" | "noscript" | "iframe" | "xmp" | "noembed" | "noframes" => {
                            TokenSinkResult::RawData(RawKind::Rawtext)
                        }
                        _ => TokenSinkResult::Continue,
                    };
                    text.blocked.push(tag.name);
                    return mode;
                } else if matches!(name, "title" | "textarea") {
                    return TokenSinkResult::RawData(RawKind::Rcdata);
                } else if name == "plaintext" {
                    return TokenSinkResult::Plaintext;
                } else if text.blocked.is_empty() && is_block(name) {
                    text.newlines = 2;
                }
            }
            Token::CharacterTokens(characters) if text.blocked.is_empty() => text.push(&characters),
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn is_block(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "aside"
            | "li"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "pre"
            | "tr"
            | "table"
            | "thead"
            | "tbody"
            | "hr"
            | "br"
    )
}
