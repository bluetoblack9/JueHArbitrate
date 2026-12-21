//! core::imgrefs — 用户输入中图片文件引用检测。
//! 规格：上游 internal/imgrefs（只读参考）。带空格的选择器路径使用 JSON 字符串。
//! stat 门是承重正确性守卫：代码/URL/错误消息里的 ".png" 子串不是文件，
//! 不得触发图片附件。cleanToken 与 filerefs 故意重复（上游 D-F2 裁决，不共享）。

/// Go filepath.Ext 镜像（D4-6）：末元素最后点起含点后缀（含位置 0 dotfile）。
/// '/' 与 '\\' 均视为分隔符（跨平台确定；Go-on-Linux 仅对含反斜杠 exotic token 有别）。
fn go_ext(p: &str) -> &str {
    let start = p.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
    let elem = &p[start..];
    match elem.rfind('.') {
        Some(i) => &elem[i..],
        None => "",
    }
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext.to_lowercase().as_str(),
        ".png" | ".jpg" | ".jpeg" | ".webp" | ".tiff" | ".bmp" | ".heic" | ".gif"
    )
}

/// 剥 @ 前缀、两端引号/反引号/括号、尾句标点——循环至稳定。
fn clean_token(mut tok: &str) -> String {
    loop {
        let prev = tok;
        tok = tok.trim_matches(['"', '\'', '`', '(', ')', '[', ']', '<', '>']);
        tok = tok.trim_end_matches(['.', ',', ';', ':', '!', '?']);
        tok = tok.strip_prefix('@').unwrap_or(tok);
        if tok == prev {
            return tok.to_string();
        }
    }
}

pub(crate) enum ReferenceToken<'a> {
    Plain(&'a str),
    Quoted { decoded: String, raw: &'a str },
}

fn is_leading_wrapper(c: char) -> bool {
    matches!(c, '(' | '[' | '<' | '\'' | '`')
}

fn is_trailing_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'.' | b',' | b';' | b':' | b'!' | b'?' | b')' | b']' | b'>' | b'\'' | b'`'
    )
}

/// Picker references use an @ followed by a JSON string to preserve the exact path.
pub(crate) fn reference_tokens(mut text: &str) -> impl Iterator<Item = ReferenceToken<'_>> {
    std::iter::from_fn(move || {
        text = text.trim_start();
        if text.is_empty() {
            return None;
        }
        let stripped = text.trim_start_matches(is_leading_wrapper);
        if let Some(quoted) = stripped.strip_prefix('@').filter(|s| s.starts_with('"')) {
            let mut value = serde_json::Deserializer::from_str(quoted).into_iter::<String>();
            if let Some(Ok(decoded)) = value.next() {
                let consumed = value.byte_offset();
                let raw = &quoted[..consumed];
                let after = &quoted[consumed..];
                let trailing = after
                    .bytes()
                    .take_while(|&b| is_trailing_delimiter(b))
                    .count();
                let rest = &after[trailing..];
                let boundary = rest.is_empty()
                    || rest.starts_with(char::is_whitespace)
                    || (trailing > 0
                        && rest
                            .trim_start_matches(is_leading_wrapper)
                            .starts_with("@\""));
                if boundary {
                    text = rest;
                    return Some(ReferenceToken::Quoted { decoded, raw });
                }
            }
        }
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let (token, rest) = text.split_at(end);
        text = rest;
        Some(ReferenceToken::Plain(token))
    })
}

/// 有序去重返回 text 中引用现存 regular 图片文件的 token。@ 前缀剥离。
pub fn detect(text: &str) -> Vec<String> {
    detect_with(text, |p| std::path::Path::new(p).is_file())
}

/// Detect references relative to the host's project directory.
pub fn detect_with(text: &str, mut is_file: impl FnMut(&str) -> bool) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for token in reference_tokens(text) {
        let p = match token {
            ReferenceToken::Plain(token) => clean_token(token),
            ReferenceToken::Quoted { decoded, raw } => {
                if !decoded.is_empty() && is_image_ext(go_ext(&decoded)) && is_file(&decoded) {
                    decoded
                } else {
                    let unquoted = raw.trim_matches('"');
                    if unquoted != decoded
                        && !unquoted.is_empty()
                        && is_image_ext(go_ext(unquoted))
                        && is_file(unquoted)
                    {
                        unquoted.to_owned()
                    } else {
                        continue;
                    }
                }
            }
        };
        if p.is_empty() || seen.contains(&p) {
            continue;
        }
        if !is_image_ext(go_ext(&p)) {
            continue;
        }
        // stat 门：不是真实 regular 文件 → 不是图片引用
        if !is_file(&p) {
            continue;
        }
        seen.insert(p.clone());
        out.push(p);
    }
    out
}

#[test]
fn image_references_use_callers_directory() {
    let found = detect_with("@pic.png pic.png x.gif not.txt", |p| p == "pic.png");
    assert_eq!(found, ["pic.png"]);
}

#[test]
fn quoted_image_references_handle_wrappers_adjacent_commas_and_windows_backslashes() {
    let files = [
        "pic.png",
        "a.png",
        "b.png",
        r"C:\temp\pic.png",
        "my pic.png",
    ];
    let is_file = |p: &str| files.contains(&p);
    assert_eq!(detect_with(r#"see @"pic.png")"#, is_file), ["pic.png"]);
    assert_eq!(
        detect_with(r#"@"a.png",@"b.png""#, is_file),
        ["a.png", "b.png"]
    );
    assert_eq!(
        detect_with(r#"@"C:\temp\pic.png""#, is_file),
        [r"C:\temp\pic.png"]
    );
    assert_eq!(detect_with(r#"(@"my pic.png")"#, is_file), ["my pic.png"]);
}
