use arbitrate_core::i18n::{self, Arg, Bundle};
use ratatui::{
    style::{Color, Style},
    text::Line,
};

use crate::render::truncate_line;

pub const FINAL_FRAME: usize = 4;
pub const FRAME_INTERVAL: std::time::Duration = std::time::Duration::from_millis(150);

const A: [&str; 7] = [
    " ### ", "#   #", "#   #", "#####", "#   #", "#   #", "#   #",
];
const R: [&str; 7] = [
    "#### ", "#   #", "#   #", "#### ", "# #  ", "#  # ", "#   #",
];
const B: [&str; 7] = [
    "#### ", "#   #", "#   #", "#### ", "#   #", "#   #", "#### ",
];
const I: [&str; 7] = [
    "#####", "  #  ", "  #  ", "  #  ", "  #  ", "  #  ", "#####",
];
const T: [&str; 7] = [
    "#####", "  #  ", "  #  ", "  #  ", "  #  ", "  #  ", "  #  ",
];
const E: [&str; 7] = [
    "#####", "#    ", "#    ", "#### ", "#    ", "#    ", "#####",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub version: String,
    pub author: String,
    pub cwd: String,
    pub provider: Option<String>,
}

impl Banner {
    pub fn lines(&self, width: u16, height: u16, frame: usize) -> Vec<Line<'static>> {
        self.localized_lines(width, height, frame, &i18n::default_bundle())
    }

    pub fn localized_lines(
        &self,
        width: u16,
        height: u16,
        frame: usize,
        bundle: &Bundle,
    ) -> Vec<Line<'static>> {
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let provider = self.provider.as_ref().filter(|name| !name.is_empty());
        let extra = u16::from(provider.is_some());
        let tall = width >= 55 && height >= 8 + extra;
        let mut lines = Vec::new();
        if tall {
            let visible = [0, 2, 4, 6, 9][frame.min(FINAL_FRAME)];
            for row in 0..7 {
                let mut wordmark = String::from("  ");
                for (index, glyph) in [A, R, B, I, T, R, A, T, E].iter().enumerate() {
                    if index != 0 {
                        wordmark.push(' ');
                    }
                    wordmark.push_str(if index < visible { glyph[row] } else { "     " });
                }
                let color = match row {
                    0..=2 => 117,
                    3 => 80,
                    _ => 38,
                };
                lines.push(Line::styled(
                    wordmark.replace('#', "█"),
                    Style::default().fg(Color::Indexed(color)),
                ));
            }
        }
        let title = if tall { "" } else { "arbitrate · " };
        let version = if self.version.is_empty() {
            "dev"
        } else {
            &self.version
        };
        let mut metadata = format!("{title}{version}");
        for field in [&self.author, &self.cwd] {
            if !field.is_empty() {
                metadata.push_str(" · ");
                metadata.push_str(field);
            }
        }
        if frame < FINAL_FRAME {
            metadata.push_str(" · ");
            metadata.push_str(&bundle.t("view.starting", &[]));
        }
        lines.push(truncate_line(&metadata, width, Style::default()));
        if let Some(provider) = provider.filter(|_| lines.len() < usize::from(height)) {
            let label = bundle.t("view.provider_banner", &[Arg::Str(provider.clone())]);
            lines.push(truncate_line(&label, width, Style::default()));
        }
        lines
    }
}
