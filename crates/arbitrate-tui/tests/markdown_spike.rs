//! Specification-first acceptance tests for Task 3 (S2): Markdown rendering,
//! pure-Rust lightweight syntax highlighting (Scheme A), narrow-width cell bounds,
//! dual-theme contrast styles, resize convergence, `unclosed_fence`, and snapshots.

use arbitrate_tui::markdown::{
    MarkdownPalette, ThemeKind, line_display_width, render_markdown, unclosed_fence,
};
use arbitrate_tui::test_driver::{buffer_to_lines, line_to_plain_string};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

const WIDTH_MATRIX: [u16; 6] = [0, 1, 12, 40, 80, 120];
const THEMES: [ThemeKind; 2] = [ThemeKind::Dark, ThemeKind::Light];

// Synthetic 9-class sample corpus (zero Go source files; `go` is a synthetic language tag only).
const SAMPLE_HEADINGS: &str = "# Title One\n\n## Section Two\n\n### Detail Three\n";
const SAMPLE_LISTS: &str = "- Outer bullet item with enough words to wrap cleanly\n  - Nested bullet item\n    1. Ordered leaf one\n    2. Ordered leaf two\n";
const SAMPLE_QUOTE: &str = "> Quoted rationale spanning multiple words for wrapping check.\n";
const SAMPLE_CODE_BLOCKS: &str = "\
```rust
fn compute(limit: usize) -> usize {
    // rust comment
    let label = \"rust-value\";
    limit + 42
}
```

```go
func greet(name string) string {
    // go comment
    return \"hello\"
}
```

```json
{\"enabled\": true, \"count\": 7, \"label\": \"ok\"}
```

```bash
# bash comment
export MODE=\"fast\"
echo 123
```
";
const SAMPLE_DIFF: &str = "\
```diff
@@ -1,3 +1,3 @@
 context line
-removed_value = 1
+added_value = 2
```
";
const SAMPLE_LONG_URL: &str = "Reference: https://example.invalid/very/long/unbroken/path/segment/alpha/beta/gamma/delta/epsilon?token=1234567890abcdef\n";
const SAMPLE_CJK_EMOJI: &str = "中文全角与ASCII混排，标点测试！组合字符 cafe\u{0301} 与家庭表情 \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466} 结束。\n";
const SAMPLE_NESTED_FENCE: &str = "\
````markdown
```rust
let nested = 99;
```
````
";
const SAMPLE_TABLE: &str = "\
| Module | Status | Notes |
| --- | --- | --- |
| core | ready | pure std |
| tui | spike | inline viewport and markdown |
";

fn all_nine_samples() -> [(&'static str, &'static str); 9] {
    [
        ("headings", SAMPLE_HEADINGS),
        ("lists", SAMPLE_LISTS),
        ("quote", SAMPLE_QUOTE),
        ("code_blocks", SAMPLE_CODE_BLOCKS),
        ("diff", SAMPLE_DIFF),
        ("long_url", SAMPLE_LONG_URL),
        ("cjk_emoji", SAMPLE_CJK_EMOJI),
        ("nested_fence", SAMPLE_NESTED_FENCE),
        ("table", SAMPLE_TABLE),
    ]
}

fn plain_joined(lines: &[Line<'_>]) -> String {
    lines
        .iter()
        .map(line_to_plain_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_to_backend(lines: &[Line<'static>], width: u16, height: u16) -> TestBackend {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            frame.render_widget(Paragraph::new(lines.to_vec()), frame.area());
        })
        .unwrap();
    terminal.backend().clone()
}

fn find_span_style(lines: &[Line<'_>], needle: &str) -> Option<Style> {
    for line in lines {
        for span in &line.spans {
            if span.content.contains(needle) {
                return Some(span.style);
            }
        }
    }
    None
}

#[test]
fn markdown_matrix_respects_width_and_content() {
    for theme in THEMES {
        let palette = MarkdownPalette::for_theme(theme);
        for width in WIDTH_MATRIX {
            for (name, sample) in all_nine_samples() {
                let lines = render_markdown(sample, width, theme);
                if width == 0 {
                    assert!(lines.is_empty(), "{name} at width=0 must return empty vec");
                    continue;
                }
                assert!(
                    !lines.is_empty(),
                    "{name} at width={width} theme={theme:?} produced no lines"
                );
                for (idx, line) in lines.iter().enumerate() {
                    let w = line_display_width(line);
                    assert!(
                        w <= usize::from(width),
                        "{name} width={width} theme={theme:?} row {idx} overflowed: got {w} > {width} ({:?})",
                        line_to_plain_string(line)
                    );
                }
            }
        }

        // Heading hierarchy: no raw `#`, distinct H1/H2/H3 styles.
        let h_lines = render_markdown(SAMPLE_HEADINGS, 80, theme);
        let h_text = plain_joined(&h_lines);
        assert!(!h_text.contains('#'), "raw # leaked into heading: {h_text}");
        assert!(h_text.contains("Title One"));
        assert!(h_text.contains("Section Two"));
        assert!(h_text.contains("Detail Three"));
        assert_eq!(find_span_style(&h_lines, "Title One"), Some(palette.h1));
        assert_eq!(find_span_style(&h_lines, "Section Two"), Some(palette.h2));
        assert_eq!(find_span_style(&h_lines, "Detail Three"), Some(palette.h3));
        assert_ne!(palette.h1, palette.h2);
        assert_ne!(palette.h2, palette.h3);

        // Nested lists preserve indentation & hanging wrap alignment.
        let list_lines = render_markdown(SAMPLE_LISTS, 40, theme);
        let list_plain: Vec<String> = list_lines.iter().map(line_to_plain_string).collect();
        assert!(list_plain.iter().any(|l| l.starts_with("• Outer")));
        assert!(list_plain.iter().any(|l| l.starts_with("  • Nested")));
        assert!(list_plain.iter().any(|l| l.contains("1. Ordered")));

        // Blockquote prefix & muted style.
        let q_lines = render_markdown(SAMPLE_QUOTE, 40, theme);
        assert!(
            q_lines
                .iter()
                .all(|l| line_to_plain_string(l).starts_with("│ "))
        );
        assert_eq!(find_span_style(&q_lines, "│ "), Some(palette.quote_bar));
        assert_eq!(
            find_span_style(&q_lines, "Quoted"),
            Some(palette.quote_text)
        );

        // Table: wide fits compactly; narrow (width=12) expands into ordered Header: Value lines
        // preserving column names and cell values.
        let table_wide = render_markdown(SAMPLE_TABLE, 80, theme);
        let wide_text = plain_joined(&table_wide);
        assert!(wide_text.contains("Module") && wide_text.contains("inline viewport and markdown"));
        let table_narrow = render_markdown(SAMPLE_TABLE, 12, theme);
        let narrow_flat: String = table_narrow
            .iter()
            .map(line_to_plain_string)
            .collect::<Vec<_>>()
            .join("");
        assert!(narrow_flat.contains("Module: core"));
        assert!(narrow_flat.contains("Status: ready"));
        assert!(narrow_flat.contains("Module: tui"));
        assert!(narrow_flat.contains("Notes: inline viewport"));

        // Width=1 single-cluster fallback (`?`) for wide CJK/emoji, restored losslessly at width=40.
        let cjk_w1 = render_markdown("中文A", 1, theme);
        let w1_chars: Vec<String> = cjk_w1.iter().map(line_to_plain_string).collect();
        assert_eq!(w1_chars, vec!["?", "?", "A"]);
        let cjk_w40 = render_markdown("中文A", 40, theme);
        assert_eq!(plain_joined(&cjk_w40), "中文A");

        // Nested backtick fence keeps inner ```rust intact as literal content.
        let nested = render_markdown(SAMPLE_NESTED_FENCE, 80, theme);
        let nested_text = plain_joined(&nested);
        assert!(nested_text.contains("```rust"));
        assert!(nested_text.contains("let nested = 99;"));

        // Real TestBackend cell, color, wide-char placement & resize no-residual verification.
        let doc = format!("{SAMPLE_HEADINGS}\n{SAMPLE_DIFF}\n{SAMPLE_CJK_EMOJI}");
        let lines_80 = render_markdown(&doc, 80, theme);
        let h80 = (lines_80.len() as u16).max(1);
        let backend = TestBackend::new(80, h80);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| f.render_widget(Paragraph::new(lines_80.clone()), f.area()))
            .unwrap();
        // Verify heading cell color and diff add color landed in actual TestBackend cells.
        let buf80 = term.backend().buffer().clone();
        assert_eq!(buf80[(0, 0)].style().fg, palette.h1.fg);
        let add_row = buffer_to_lines(&buf80)
            .iter()
            .position(|row| row.contains("+added_value"))
            .expect("diff add row rendered in TestBackend");
        let add_col = buffer_to_lines(&buf80)[add_row]
            .find('+')
            .expect("+ symbol present") as u16;
        assert_eq!(
            buf80[(add_col, add_row as u16)].style().fg,
            palette.diff_add.fg
        );

        // Resize 80 -> 40 and compare cell-for-cell against a brand-new 40-col render.
        let lines_40 = render_markdown(&doc, 40, theme);
        let h40 = (lines_40.len() as u16).max(1);
        term.backend_mut().resize(40, h40);
        term.autoresize().unwrap();
        term.draw(|f| f.render_widget(Paragraph::new(lines_40.clone()), f.area()))
            .unwrap();
        let resized_buf = term.backend().buffer().clone();
        let fresh_buf = render_to_backend(&lines_40, 40, h40).buffer().clone();
        assert_eq!(
            resized_buf, fresh_buf,
            "resized buffer must match fresh render with zero residual artifacts"
        );
    }

    // Dark and Light themes must produce distinct styling.
    let dark_h1 = find_span_style(&render_markdown("# Hello", 80, ThemeKind::Dark), "Hello");
    let light_h1 = find_span_style(&render_markdown("# Hello", 80, ThemeKind::Light), "Hello");
    assert_ne!(dark_h1, light_h1);
}

#[test]
fn diff_block_applies_add_and_remove_styles() {
    for theme in THEMES {
        let p = MarkdownPalette::for_theme(theme);
        let diff_lines = render_markdown(SAMPLE_DIFF, 80, theme);
        assert_eq!(find_span_style(&diff_lines, "@@"), Some(p.diff_hunk));
        assert_eq!(
            find_span_style(&diff_lines, "-removed_value"),
            Some(p.diff_remove)
        );
        assert_eq!(
            find_span_style(&diff_lines, "+added_value"),
            Some(p.diff_add)
        );
        assert_ne!(p.diff_add, p.diff_remove);

        // Verify every supported language highlights its applicable tokens, and unknown
        // language degrades cleanly to plain code style.
        let lang_cases: &[(
            &str,
            &str,
            Option<&str>,
            Option<&str>,
            Option<&str>,
            Option<&str>,
        )] = &[
            (
                "rust",
                "fn run() { let s = \"hi\"; // note\n  let n = 42; }",
                Some("fn"),
                Some("\"hi\""),
                Some("// note"),
                Some("42"),
            ),
            (
                "go",
                "func run() { s := \"hi\" // note\n  n := 99 }",
                Some("func"),
                Some("\"hi\""),
                Some("// note"),
                Some("99"),
            ),
            (
                "json",
                "{\"k\": \"val\", \"n\": 12, \"ok\": true}",
                Some("true"),
                Some("\"val\""),
                None,
                Some("12"),
            ),
            (
                "bash",
                "export X=\"ok\" # comment\necho 7",
                Some("export"),
                Some("\"ok\""),
                Some("# comment"),
                Some("7"),
            ),
            (
                "toml",
                "[section]\nname = \"arb\" # comment\nport = 8080\nenabled = true",
                Some("[section]"),
                Some("\"arb\""),
                Some("# comment"),
                Some("8080"),
            ),
            (
                "python",
                "def f(): # py\n    return \"s\", 3",
                Some("def"),
                Some("\"s\""),
                Some("# py"),
                Some("3"),
            ),
            (
                "js",
                "const msg = \"js\"; // note\nlet n = 5;",
                Some("const"),
                Some("\"js\""),
                Some("// note"),
                Some("5"),
            ),
            (
                "ts",
                "interface X { count: number } // ts\nconst s = \"ts\"; const n = 8;",
                Some("interface"),
                Some("\"ts\""),
                Some("// ts"),
                Some("8"),
            ),
        ];

        for &(lang, body, kw, lit, cmt, num) in lang_cases {
            let md = format!("```{lang}\n{body}\n```\n");
            let rendered = render_markdown(&md, 80, theme);
            if let Some(tok) = kw {
                assert_eq!(
                    find_span_style(&rendered, tok),
                    Some(p.code_keyword),
                    "lang={lang} theme={theme:?} keyword {tok:?}"
                );
            }
            if let Some(tok) = lit {
                assert_eq!(
                    find_span_style(&rendered, tok),
                    Some(p.code_string),
                    "lang={lang} theme={theme:?} string {tok:?}"
                );
            }
            if let Some(tok) = cmt {
                assert_eq!(
                    find_span_style(&rendered, tok),
                    Some(p.code_comment),
                    "lang={lang} theme={theme:?} comment {tok:?}"
                );
            }
            if let Some(tok) = num {
                assert_eq!(
                    find_span_style(&rendered, tok),
                    Some(p.code_number),
                    "lang={lang} theme={theme:?} number {tok:?}"
                );
            }
        }

        // Unknown language degrades to plain code style.
        let unknown = render_markdown(
            "```unknownlang\nfn keep_plain = \"x\" 123\n```\n",
            80,
            theme,
        );
        assert_eq!(
            find_span_style(&unknown, "fn keep_plain"),
            Some(p.code_plain)
        );
    }
}

#[test]
fn cjk_and_long_url_wrap_cleanly_on_resize() {
    let doc = format!("{SAMPLE_CJK_EMOJI}\n{SAMPLE_LONG_URL}");
    let r120 = render_markdown(&doc, 120, ThemeKind::Dark);
    let r40 = render_markdown(&doc, 40, ThemeKind::Dark);
    let r80_after = render_markdown(&doc, 80, ThemeKind::Dark);
    let r80_fresh = render_markdown(&doc, 80, ThemeKind::Dark);

    assert!(r120.iter().all(|l| line_display_width(l) <= 120));
    assert!(r40.iter().all(|l| line_display_width(l) <= 40));
    assert!(r80_after.iter().all(|l| line_display_width(l) <= 80));
    assert!(
        r40.len() > r120.len(),
        "narrower width should wrap into more rows"
    );
    assert_eq!(r80_after, r80_fresh);

    // Rejoining wrapped URL without newlines preserves the exact original URL characters.
    let url_40: String = render_markdown(SAMPLE_LONG_URL, 40, ThemeKind::Dark)
        .iter()
        .map(line_to_plain_string)
        .collect::<Vec<_>>()
        .join("");
    assert!(url_40.contains("https://example.invalid/very/long/unbroken/path/segment/alpha/beta/gamma/delta/epsilon?token=1234567890abcdef"));
}

#[test]
fn unclosed_fence_handles_backticks_tildes_and_nested_lengths() {
    assert!(!unclosed_fence("plain text without fences"));
    assert!(!unclosed_fence("inline `code` and ``double`` backticks"));
    assert!(!unclosed_fence("```rust\nlet x = 1;\n```\n"));
    assert!(unclosed_fence("```rust\nlet x = 1;\n"));
    assert!(unclosed_fence("   ```rust\nlet x = 1;\n"));
    // 4 leading spaces is an indented code block, NOT a fenced code block.
    assert!(!unclosed_fence("    ```rust\nlet x = 1;\n"));
    // Tilde fences and mismatched close markers.
    assert!(unclosed_fence("~~~bash\necho hi\n```\n"));
    assert!(!unclosed_fence("~~~bash\necho hi\n~~~\n"));
    assert!(unclosed_fence("```\ncode\n~~~\n"));
    // 4-backtick outer fence is NOT closed by inner 3-backtick fence.
    assert!(unclosed_fence("````md\n```rust\nlet x = 1;\n```\n"));
    assert!(!unclosed_fence("````md\n```rust\nlet x = 1;\n```\n````\n"));
    // Inline triple backticks mid-line (not at line start) do not open a fence.
    assert!(!unclosed_fence("text with ``` mid-line"));
}

#[test]
fn markdown_sanitizes_tabs_multiline_html_narrow_indent_and_literal_edge_cases() {
    for theme in THEMES {
        let p = MarkdownPalette::for_theme(theme);

        // 1. Go tab-indented code + multi-line HTML block: ZERO raw `\t`, `\r`, `\n` in any Span,
        //    and strict width compliance across narrow widths including width=1 and width=4.
        let tricky = "```go\nfunc main() {\n\tfmt.Println(\"tab\")\n}\n```\n\n<div>\nline one\nline two\n</div>\n";
        for width in [1u16, 4, 12, 40, 80] {
            let lines = render_markdown(tricky, width, theme);
            assert!(!lines.is_empty());
            for (idx, line) in lines.iter().enumerate() {
                assert!(
                    line_display_width(line) <= usize::from(width),
                    "width={width} row {idx} overflowed"
                );
                for span in &line.spans {
                    assert!(
                        !span.content.contains(['\t', '\r', '\n']),
                        "control char leaked in span at width={width}: {:?}",
                        span.content
                    );
                }
            }
        }

        // 2. Narrow width=2 with leading-indented code must NOT emit a spurious blank first line.
        let indented = "```rust\n    let x = 1;\n```\n";
        let narrow_code = render_markdown(indented, 2, theme);
        assert!(
            !line_to_plain_string(&narrow_code[0]).trim().is_empty(),
            "leading blank line emitted for narrow indented code: {:?}",
            narrow_code
                .iter()
                .map(line_to_plain_string)
                .collect::<Vec<_>>()
        );

        // 3. Rust char literal `b'"'`, raw string `r#"C:\"#`, and Bash/TOML single-quoted `'C:\'`
        //    must NOT swallow trailing comments!
        let rust_edge = "```rust\nif b == b'\"' { let p = r#\"C:\\\"#; } // rust-tail\n```\n";
        let rust_lines = render_markdown(rust_edge, 120, theme);
        assert_eq!(
            find_span_style(&rust_lines, "// rust-tail"),
            Some(p.code_comment),
            "Rust char/raw literal must not swallow trailing comment"
        );

        let bash_edge = "```bash\necho 'C:\\' # bash-tail\n```\n";
        let bash_lines = render_markdown(bash_edge, 120, theme);
        assert_eq!(
            find_span_style(&bash_lines, "# bash-tail"),
            Some(p.code_comment),
            "Bash single-quoted string must not treat backslash as escape"
        );

        let toml_edge = "```toml\npath = 'C:\\' # toml-tail\n```\n";
        let toml_lines = render_markdown(toml_edge, 120, theme);
        assert_eq!(
            find_span_style(&toml_lines, "# toml-tail"),
            Some(p.code_comment),
            "TOML literal string must not treat backslash as escape"
        );
    }
}

#[test]
fn markdown_snapshot_dark_80_composite() {
    let composite = format!(
        "{SAMPLE_HEADINGS}\n{SAMPLE_LISTS}\n{SAMPLE_QUOTE}\n{SAMPLE_DIFF}\n{SAMPLE_TABLE}\n{SAMPLE_CJK_EMOJI}"
    );
    let rendered = render_markdown(&composite, 80, ThemeKind::Dark);
    let view = plain_joined(&rendered);
    insta::assert_snapshot!("dark_80_composite", view);
}

#[test]
fn markdown_snapshot_narrow_40_wrap() {
    let narrow_doc =
        format!("{SAMPLE_LISTS}\n{SAMPLE_LONG_URL}\n{SAMPLE_TABLE}\n{SAMPLE_CJK_EMOJI}");
    let rendered = render_markdown(&narrow_doc, 40, ThemeKind::Light);
    let view = plain_joined(&rendered);
    insta::assert_snapshot!("light_40_narrow_wrap", view);
}
