use arbitrate_tui::{
    markdown::{ThemeKind, line_display_width},
    render::Block,
    styles::resolve_theme,
};

#[test]
fn probe_respects_explicit_overrides_and_terminal_gate() {
    let probe = || panic!("queried an ineligible terminal");
    assert_eq!(
        resolve_theme(Some("light"), Some("dark"), true, true, probe),
        ThemeKind::Light
    );
    assert_eq!(
        resolve_theme(None, Some("invalid"), true, true, probe),
        ThemeKind::Dark
    );
    assert_eq!(
        resolve_theme(None, None, true, false, probe),
        ThemeKind::Dark
    );
}

#[test]
fn user_lines_preserve_width_and_strip_terminal_sequences() {
    let block = Block::User("中🙂 \x1b]0;bad\x07 @path".into());
    assert!(block.lines(0, ThemeKind::Dark).is_empty());
    let lines = block.lines(4, ThemeKind::Dark);
    assert!(lines.iter().all(|line| line_display_width(line) <= 4));
    let text: String = lines.iter().map(ToString::to_string).collect();
    assert!(!text.contains("bad"));
    assert!(text.contains("中"));
}

#[test]
fn response_detection_keeps_adjacent_utf8_and_ignores_late_color() {
    use arbitrate_tui::probe::read_response;
    use std::{collections::VecDeque, time::Duration};

    for (time, expected) in [(119, Some(ThemeKind::Light)), (120, None)] {
        let mut bytes: VecDeque<_> = "a\x1b]11;rgb:f/ff/ffff\x1b\\中"
            .bytes()
            .enumerate()
            .map(|(index, byte)| {
                (
                    Duration::from_millis(if index < 8 { 5 } else { time }),
                    byte,
                )
            })
            .collect();
        let (theme, keys) = read_response(|deadline| {
            Ok(bytes
                .front()
                .is_some_and(|(time, _)| *time <= deadline)
                .then(|| bytes.pop_front().unwrap()))
        });
        assert_eq!(theme, expected);
        assert_eq!(keys, b"a\xe4\xb8\xad");
    }
}

#[test]
fn theme_contrast_follows_upstream_grayscale_roles() {
    use arbitrate_tui::styles::Palette;
    use ratatui::style::Color;

    fn contrast(index: u8, white: bool) -> f64 {
        let channel = f64::from(8 + 10 * (index - 232)) / 255.0;
        let lum = ((channel + 0.055) / 1.055).powf(2.4);
        if white {
            1.05 / (lum + 0.05)
        } else {
            (lum + 0.05) / 0.05
        }
    }

    for (theme, indices) in [
        (ThemeKind::Dark, [250, 241, 242]),
        (ThemeKind::Light, [235, 245, 243]),
    ] {
        let palette = Palette::for_theme(theme);
        assert_eq!(
            [palette.text.fg, palette.muted.fg, palette.reasoning.fg],
            indices.map(|index| Some(Color::Indexed(index)))
        );
        let [text, muted, reasoning] =
            indices.map(|index| contrast(index, theme == ThemeKind::Light));
        assert!(text >= 3.0 * muted);
        assert!(reasoning > muted);
    }
    let (dark, light) = (contrast(241, false), contrast(245, true));
    assert!(dark.max(light) / dark.min(light) <= 1.5);
}

#[test]
fn banner_reveals_letters_in_five_frames_at_55_columns() {
    use arbitrate_tui::banner::Banner;

    let banner = Banner {
        version: "dev".into(),
        author: String::new(),
        cwd: "工作区".repeat(50),
        provider: None,
    };
    for (frame, last_column) in [0, 13, 25, 37, 55].into_iter().enumerate() {
        let lines = banner.lines(55, 8, frame);
        assert_eq!(lines.len(), 8);
        assert_eq!(line_display_width(&lines[0]), 55);
        let revealed = lines[..7]
            .iter()
            .map(|line| {
                line.to_string()
                    .chars()
                    .enumerate()
                    .filter_map(|(index, ch)| (ch == '█').then_some(index))
                    .last()
                    .map_or(0, |end| end + 1)
            })
            .max()
            .unwrap();
        assert_eq!(revealed, last_column);
    }
    assert_eq!(banner.lines(54, 8, 4).len(), 1);
    assert_eq!(banner.lines(55, 7, 4).len(), 1);
}

#[test]
fn provider_and_starting_text_follow_language() {
    use arbitrate_core::i18n::{Arg, Bundle};
    use arbitrate_tui::banner::Banner;
    let banner = Banner {
        version: "dev".into(),
        author: String::new(),
        cwd: String::new(),
        provider: Some("x".into()),
    };
    for language in ["en", "zh"] {
        let bundle = Bundle::new(language);
        let lines = banner.localized_lines(80, 15, 0, &bundle);
        assert!(
            lines[7]
                .to_string()
                .contains(&bundle.t("view.starting", &[]))
        );
        assert!(
            lines[8]
                .to_string()
                .contains(&bundle.t("view.provider_banner", &[Arg::Str("x".into())]))
        );
    }
}

#[test]
fn absent_response_waits_for_both_budgets() {
    use arbitrate_tui::probe::read_response;
    use std::time::Duration;
    let mut deadlines = Vec::new();
    let (theme, keys) = read_response(|deadline| {
        deadlines.push(deadline);
        Ok(None)
    });
    assert_eq!(theme, None);
    assert!(keys.is_empty());
    assert_eq!(
        deadlines,
        [Duration::from_millis(120), Duration::from_millis(150)]
    );
}

#[test]
fn reasoning_tail_preserves_latest_rows_and_bounds_width() {
    use arbitrate_tui::render::render_reasoning;
    let text = (0..50)
        .map(|index| format!("row {index} 人人"))
        .collect::<Vec<_>>()
        .join("\n");
    let lines = render_reasoning(&text, 25, ThemeKind::Dark, Some(8));
    assert_eq!(lines.len(), 5);
    assert!(lines[1].to_string().contains("earlier"));
    assert!(lines[4].to_string().contains("row 49"));
    assert!(lines.iter().all(|line| line_display_width(line) <= 25));
}

#[test]
fn skill_failures_keep_multiple_diffs_and_style_additions() {
    use arbitrate_tui::styles::Palette;
    let block = Block::Tool {
        streamed_bytes: 0,
        name: "Skill".into(),
        args: "broken".into(),
        result: String::new(),
        error: Some("denied\n```diff\n+one\n-two\n```\n```diff\n+three\n-four\n```".into()),
        elapsed: None,
        tokens: None,
    };
    let lines = block.lines(80, ThemeKind::Dark);
    assert!(lines[0].to_string().contains("✦ skill: ?"));
    let added: Vec<_> = lines
        .iter()
        .filter(|line| line.to_string().starts_with('+'))
        .collect();
    assert_eq!(added.len(), 2);
    assert!(
        added
            .iter()
            .all(|line| line.spans[0].style == Palette::for_theme(ThemeKind::Dark).success)
    );
}

#[test]
fn probe_read_error_falls_back_without_losing_complete_input() {
    use arbitrate_tui::probe::read_response;
    use std::{io, time::Duration};

    let mut bytes = b"A\x1b]11;rgb:".iter().copied();
    let (theme, keys) = read_response(|_| {
        bytes
            .next()
            .map(|byte| Some((Duration::ZERO, byte)))
            .ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))
    });
    assert_eq!(theme, None);
    assert_eq!(keys, b"A");
}

#[test]
fn error_reason_mentioning_diff_does_not_hide_result_diffs() {
    let block = Block::Tool {
        streamed_bytes: 0,
        name: "Edit".into(),
        args: "{}".into(),
        result: "```diff\n+change\n-old\n```\n~~~diff\n+another\n~~~".into(),
        error: Some("diff rejected".into()),
        elapsed: None,
        tokens: None,
    };
    let rows: Vec<_> = block
        .lines(80, ThemeKind::Dark)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(rows[0].contains("ERROR: diff rejected"));
    assert_eq!(&rows[1..], ["+change", "-old", "+another"]);
}
