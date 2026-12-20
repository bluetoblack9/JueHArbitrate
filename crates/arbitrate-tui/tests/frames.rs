use std::{path::PathBuf, time::Duration};

use arbitrate_agent::Event;
use arbitrate_tui::{
    elm::{AppModel, CoreMsg},
    filepicker::MenuCommand,
    markdown::ThemeKind,
    model::{Mode, Model, Startup},
    msg::{Effect, Msg},
    ports::Prepared,
    statusbar::Status,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Terminal,
    backend::{Backend, TestBackend},
    layout::Position,
    style::{Color, Modifier},
};

const HEIGHT: u16 = 24;

fn model(theme: ThemeKind) -> Model {
    Model::new(Startup {
        theme: Some(theme),
        cwd: PathBuf::from("/workspace/演示/project"),
        provider: Some("demo".into()),
        version: "0.1.0".into(),
        author: "Arbitrate contributors".into(),
        status: Status {
            model: "deepseek-chat".into(),
            mode: Mode::Analyze,
            ..Status::default()
        },
        commands: vec![
            MenuCommand {
                name: "/help".into(),
                aliases: vec![],
                picker: None,
            },
            MenuCommand {
                name: "/history".into(),
                aliases: vec![],
                picker: None,
            },
        ],
        ..Startup::default()
    })
}

fn key(model: &mut Model, code: KeyCode, modifier: KeyModifiers) -> Vec<Effect> {
    model.update(CoreMsg::Key(KeyEvent::new(code, modifier)).into())
}

fn resize(model: &mut Model, width: u16, height: u16) {
    model.update(CoreMsg::Resize { width, height }.into());
}

fn draw(model: &Model, terminal: &mut Terminal<TestBackend>) -> (Vec<String>, Position) {
    terminal.draw(|frame| model.render(frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut rows = Vec::new();
    for y in 0..buffer.area.height {
        let mut row = String::new();
        let mut extra = 0;
        for x in 0..buffer.area.width {
            if extra > 0 {
                extra -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            row.push_str(symbol);
            extra = unicode_width::UnicodeWidthStr::width(symbol).saturating_sub(1);
        }
        rows.push(row.trim_end().to_owned());
    }
    let cursor = terminal.backend_mut().get_cursor_position().unwrap();
    (rows, cursor)
}

fn begin_turn(model: &mut Model) {
    model.update(CoreMsg::Paste("检查 @src".into()).into());
    let id = key(model, KeyCode::Enter, KeyModifiers::NONE)
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Prepare(id, _) => Some(id),
            _ => None,
        })
        .unwrap();
    model.update(Msg::Prepared(
        id,
        Ok(Prepared {
            text: "检查 @src".into(),
            ..Prepared::default()
        }),
    ));
    assert!(key(model, KeyCode::Null, KeyModifiers::NONE).is_empty());
    assert!(
        model
            .update(Msg::Started(id, Ok("检查 @src".into())))
            .iter()
            .any(|effect| matches!(effect, Effect::Commit(_)))
    );
    for event in [
        Event::AgentStart,
        Event::TurnStart { index: 1 },
        Event::MessageDelta {
            delta: "逐项对照输入边界。".into(),
            reasoning: true,
        },
        Event::MessageDelta {
            delta: "## 内容\n使用 **粗体** 和 `cargo test`。\n".into(),
            reasoning: false,
        },
        Event::ToolExecStart {
            call_id: "t".into(),
            name: "Read".into(),
            args: "src/main.rs".into(),
        },
    ] {
        model.update(CoreMsg::AgentEvent(event).into());
    }
    model.update(Msg::Time(Duration::from_secs(2), 0));
    key(model, KeyCode::Char('r'), KeyModifiers::CONTROL);
    key(model, KeyCode::Char('/'), KeyModifiers::NONE);
    key(model, KeyCode::Char('h'), KeyModifiers::NONE);
}

fn verify_frame(theme: ThemeKind, width: u16) -> String {
    let mut model = model(theme);
    resize(&mut model, width, HEIGHT);
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    for _ in 0..4 {
        model.update(CoreMsg::BannerTick.into());
    }
    let (welcome, welcome_cursor) = draw(&model, &mut terminal);
    assert!(welcome.iter().any(|line| line.contains("0.1.0")));
    assert!(welcome.iter().any(|line| line.contains("demo")));
    assert_eq!(welcome.iter().any(|line| line.contains('█')), width >= 55);
    if width >= 55 {
        assert_eq!(terminal.backend().buffer()[(3, 0)].fg, Color::Indexed(117));
    }
    assert!(welcome[usize::from(welcome_cursor.y)].starts_with('▌'));

    begin_turn(&mut model);
    let (active, cursor) = draw(&model, &mut terminal);
    for fragment in [
        "Read(src/main.rs)",
        "内容",
        "粗体",
        "逐项对照",
        "/help",
        "/history",
        "▌ /h",
        "deepseek-chat",
        "PLAN:ANALYZE",
    ] {
        assert!(
            active.iter().any(|line| line.contains(fragment)),
            "{fragment}: {active:?}"
        );
    }
    assert!(
        !active
            .iter()
            .any(|line| line.contains('█') || line.contains("0.1.0"))
    );
    assert!(active[usize::from(cursor.y)].starts_with("▌ /h"));
    assert_eq!(cursor.x, 4);
    let buffer = terminal.backend().buffer();
    // While streaming the source stays editable. Only committed blocks parse Markdown.
    let lines = arbitrate_tui::render::render_assistant_block(
        "## 内容\n使用 **粗体** 和 `cargo test`。\n\n```diff\n-old\n+new\n```",
        "",
        false,
        width,
        theme,
    );
    let mut committed = Terminal::new(TestBackend::new(width, HEIGHT)).unwrap();
    committed
        .draw(|frame| {
            frame.render_widget(
                ratatui::widgets::Paragraph::new(lines.clone()),
                frame.area(),
            )
        })
        .unwrap();
    assert!(
        committed
            .backend()
            .buffer()
            .content
            .iter()
            .any(|cell| cell.symbol() == "粗"
                && cell.modifier.contains(Modifier::BOLD)
                && cell.fg != Color::Reset)
    );
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "逐"
        && cell.modifier.contains(Modifier::ITALIC)
        && cell.fg != Color::Reset));
    let status_row = usize::from(model.desired_height(width, HEIGHT) - 1);
    assert!(active[status_row].contains("deepseek-chat"));
    assert!(active[status_row + 1..].iter().all(String::is_empty));
    let history = arbitrate_tui::test_driver::buffer_to_string(committed.backend().buffer());
    assert!(history.contains("-old") && history.contains("+new"));
    format!(
        "Welcome (cursor {},{})\n{}\n\nActive (cursor {},{})\n{}\n\nCommitted\n{}",
        welcome_cursor.x,
        welcome_cursor.y,
        welcome.join("\n").trim_end(),
        cursor.x,
        cursor.y,
        active.join("\n").trim_end(),
        history
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end(),
    )
}

macro_rules! frame_case {
    ($name:ident, $theme:ident, $width:literal) => {
        #[test]
        fn $name() {
            insta::assert_snapshot!(verify_frame(ThemeKind::$theme, $width));
        }
    };
}
frame_case!(dark_40, Dark, 40);
frame_case!(dark_80, Dark, 80);
frame_case!(dark_120, Dark, 120);
frame_case!(light_40, Light, 40);
frame_case!(light_80, Light, 80);
frame_case!(light_120, Light, 120);

#[test]
fn narrow_viewports_and_resize_keep_cursor_visible_and_clear_stale_cells() {
    let mut model = model(ThemeKind::Dark);
    model.update(CoreMsg::Paste("中文🙂".into()).into());
    let mut terminal = Terminal::new(TestBackend::new(80, HEIGHT)).unwrap();
    let _ = draw(&model, &mut terminal);
    for (width, height) in [(12, 6), (1, 4), (12, 1), (12, 0), (0, 6), (80, HEIGHT)] {
        resize(&mut model, width, height);
        terminal.backend_mut().resize(width, height);
        let (rows, cursor) = draw(&model, &mut terminal);
        assert!(model.desired_height(width, height) <= height);
        if width > 0 && height > 0 {
            assert!(cursor.x < width && cursor.y < height);
            let mut fresh = Terminal::new(TestBackend::new(width, height)).unwrap();
            let (expected, expected_cursor) = draw(&model, &mut fresh);
            assert_eq!(rows, expected);
            assert_eq!(cursor, expected_cursor);
        }
    }
    assert_eq!(model.editor.text(), "中文🙂");
}

#[test]
fn active_menu_and_matching_path_use_the_session_palette() {
    for (theme, accent, muted) in [(ThemeKind::Dark, 177, 241), (ThemeKind::Light, 134, 245)] {
        let mut m = model(theme);
        let mut t = Terminal::new(TestBackend::new(80, HEIGHT)).unwrap();
        m.update(CoreMsg::Paste("/h".into()).into());
        let (rows, _) = draw(&m, &mut t);
        let y = rows.iter().position(|r| r.contains("› /help")).unwrap() as u16;
        let b = t.backend().buffer();
        assert_eq!(b[(2, y)].fg, Color::Indexed(accent));
        assert!(b[(2, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(b[(2, y + 1)].fg, Color::Indexed(muted));
        assert_eq!(b[(0, y + 2)].fg, Color::Indexed(muted));
        key(&mut m, KeyCode::Esc, KeyModifiers::NONE);
        let fx = m.update(Msg::Start);
        let [Effect::Scan(id, _)] = fx.as_slice() else {
            panic!()
        };
        m.update(Msg::Scanned(*id, vec!["alpha".into(), "atom".into()]));
        m.update(CoreMsg::Paste("@a".into()).into());
        let (rows, _) = draw(&m, &mut t);
        let y = rows.iter().position(|r| r.contains("  atom")).unwrap() as u16;
        let b = t.backend().buffer();
        assert_eq!(b[(2, y)].fg, Color::Indexed(accent));
        assert!(b[(2, y)].modifier.contains(Modifier::BOLD));
        assert_eq!(b[(3, y)].fg, Color::Indexed(muted));
    }
}
