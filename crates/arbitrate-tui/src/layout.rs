use crate::{
    banner::Banner,
    model::Model,
    msg::Target,
    placeholder,
    render::{sanitize, truncate_line},
    styles::Palette,
};
use arbitrate_core::{
    i18n::{self, Arg},
    pricing::current_tier,
};
use ratatui::text::Line;

impl Model {
    pub(crate) fn layout(&self, width: u16, height: u16) -> (Vec<Line<'static>>, u16, u16) {
        if width == 0 || height == 0 {
            return (vec![], 0, 0);
        }
        let theme = self.theme();
        let palette = Palette::for_theme(theme);
        let status = &self.start.status;
        let (mut input, x, y) = self.editor.layout(width);
        let target = self.target();
        if self.ui.target() == Some(target) && !self.panels.contains_key(&target) {
            let panel_height = height.saturating_sub(2).max(1);
            let mut lines = self.overlay(width, panel_height);
            lines.truncate(panel_height.into());
            for line in &mut lines {
                for span in &mut line.spans {
                    if span.content.chars().any(char::is_control) {
                        span.content = sanitize(&span.content).replace('\n', " ").into();
                    }
                }
            }
            let cy = lines.len() as u16;
            let inline_picker = target == Target::Picker && self.ui.inline();
            if height >= 3 {
                lines.push(if inline_picker {
                    input.get(usize::from(y)).cloned().unwrap_or_default()
                } else {
                    Line::styled("─".repeat(width.into()), palette.muted)
                });
            }
            if height >= 2 {
                lines.push(status.render(width, theme, self.start.usage, &self.stream, self.now))
            }
            let (cx, cursor_y) = if inline_picker {
                (x, cy)
            } else if let Some(pos) = self.ui.overlay_cursor(target, width, lines.len() as u16) {
                pos
            } else {
                (0, cy)
            };
            return (lines, cx, cursor_y);
        }
        if self.editor.text().is_empty() && target == Target::Chat {
            let hint = placeholder::select(
                status.mode,
                current_tier(status.unix_seconds),
                self.stream.stats.turns,
                self.start.usage.cumulative,
            );
            input[0] = truncate_line(&format!("▌ {hint}"), width, palette.muted);
        }
        if matches!(target, Target::Secret | Target::Branch | Target::Memory) {
            input = vec![Line::from("▌ ")];
        }
        let y = usize::from(y).min(input.len() - 1);
        let available = usize::from(height);
        let reserved = usize::from(height > 1);
        let interaction =
            self.panels.contains_key(&target) || self.paths.open || self.commands.open;
        let menu_min = usize::from(interaction && height >= 3);
        let count = input.len().min(available - reserved - menu_min);
        let skip = (y + 1).saturating_sub(count);
        let mut remaining = available - reserved - count;
        let mut bottom = vec![];
        if remaining > menu_min
            && let Some(s) = self.steer.as_ref().or(self.queue.as_ref())
        {
            let key = if self.steer.is_some() {
                "view.queue.steering"
            } else {
                "view.queue.queued"
            };
            bottom.push(truncate_line(
                &(i18n::t(key, &[]) + &crate::key_handler::preview(&s.text)),
                width,
                palette.muted,
            ));
        }
        let menu_height = (remaining - bottom.len()).saturating_sub(1).max(menu_min) as u16;
        if let Some(panel) = self.panels.get(&target) {
            bottom.extend(panel.clone())
        } else if self.paths.open {
            bottom.extend(self.paths.themed_lines(menu_height, palette))
        } else {
            bottom.extend(self.commands.themed_lines(menu_height, palette))
        }
        if bottom.len() < remaining {
            bottom.push(Line::styled("─".repeat(width.into()), palette.muted))
        }
        if let Some(s) = &self.suggestion
            && target == Target::Chat
            && !self.paths.open
            && !self.commands.open
            && self.editor.text().is_empty()
        {
            bottom.push(truncate_line(
                &format!(
                    "↳ tab: {}",
                    s.split_whitespace().collect::<Vec<_>>().join(" ")
                ),
                width,
                palette.muted,
            ));
        }
        bottom.truncate(remaining);
        remaining -= bottom.len();
        let mut rows = vec![];
        if self.welcome() {
            rows.extend(
                Banner {
                    version: self.start.version.clone(),
                    author: self.start.author.clone(),
                    cwd: self.start.cwd.to_string_lossy().into_owned(),
                    provider: self.start.provider.clone(),
                }
                .lines(width, remaining as u16, self.frame),
            );
        } else if let Some(p) = &self.start.provider
            && !p.is_empty()
        {
            rows.push(truncate_line(
                &i18n::t("view.provider_banner", &[Arg::Str(p.clone())]),
                width,
                palette.muted,
            ));
        }
        rows.extend(self.plan_panel.clone());
        if status.mode == crate::model::Mode::Execute && self.plan_panel.is_empty() {
            use arbitrate_tools::tools::plan::Status;
            for (idx, step) in self.stream.plan_steps.iter().enumerate() {
                let marker = match step.status {
                    Status::Pending => "○",
                    Status::InProgress => "◉",
                    Status::Completed => "✓",
                    Status::Skipped => "–",
                };
                let active = self.stream.plan_current == idx as isize;
                let arrow = if active { "›" } else { " " };
                rows.push(truncate_line(
                    &format!("{arrow} {marker} {}. {}", idx + 1, step.text),
                    width,
                    if active {
                        Default::default()
                    } else {
                        palette.muted
                    },
                ));
            }
        }
        let mut view = self.view();
        view.width = width;
        rows.extend(self.stream.preview(self.now, view));
        if rows.len() > remaining {
            rows.drain(..rows.len() - remaining);
        }
        rows.extend(bottom);
        let cy = (rows.len() + y - skip) as u16;
        rows.extend(input.into_iter().skip(skip).take(count));
        if height > 1 {
            rows.push(status.render(width, theme, self.start.usage, &self.stream, self.now))
        }
        for line in &mut rows {
            for span in &mut line.spans {
                if span.content.chars().any(char::is_control) {
                    span.content = sanitize(&span.content).replace('\n', " ").into()
                }
            }
        }
        (rows, x, cy)
    }
}
