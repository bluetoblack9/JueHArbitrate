use std::io::{self, IsTerminal};
use std::time::Duration;

use crate::{loop_driver::TerminalInput, markdown::ThemeKind, styles::resolve_theme};

const THEME_DEADLINE: Duration = Duration::from_millis(120);
const INPUT_DEADLINE: Duration = Duration::from_millis(150);
const MAX_RESPONSE: usize = 256;
const PREFIX: &[u8] = b"\x1b]11;";

/// Run on the terminal input thread before initializing the normal event source.
pub fn startup_theme(cli: Option<&str>, env: Option<&str>) -> (ThemeKind, Vec<TerminalInput>) {
    let mut events = Vec::new();
    let theme = resolve_theme(
        cli,
        env,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
        || {
            let (theme, input) = probe_terminal();
            events = decode_keys(&input);
            theme
        },
    );
    (theme, events)
}

/// Read timestamped bytes relative to the query start until a complete OSC 11 reply
/// or the deadline. A late reply is consumed without changing the chosen theme.
pub fn read_response(
    mut next: impl FnMut(Duration) -> io::Result<Option<(Duration, u8)>>,
) -> (Option<ThemeKind>, Vec<u8>) {
    let mut pending = Vec::new();
    let mut keys = Vec::new();
    let mut response = Vec::new();
    let mut in_response = false;
    let mut reply = None;
    let mut deadline = THEME_DEADLINE;
    let mut previous = 0;
    loop {
        let (time, byte) = match next(deadline) {
            Ok(Some(value)) => value,
            Ok(None) if deadline == THEME_DEADLINE => {
                deadline = INPUT_DEADLINE;
                continue;
            }
            Ok(None) => break,
            Err(_) => {
                reply = None;
                break;
            }
        };
        if in_response {
            if response.len() <= MAX_RESPONSE {
                response.push(byte);
            }
            if byte == b'\x07' || (previous == b'\x1b' && byte == b'\\') {
                if time < THEME_DEADLINE && PREFIX.len() + response.len() <= MAX_RESPONSE {
                    let suffix = if byte == b'\x07' { 1 } else { 2 };
                    reply = parse_rgb(&response[..response.len() - suffix]);
                }
                in_response = false;
                response.clear();
                deadline = time;
            }
            previous = byte;
            continue;
        }
        pending.push(byte);
        while !PREFIX.starts_with(&pending) {
            keys.push(pending.remove(0));
        }
        if pending == PREFIX {
            pending.clear();
            in_response = true;
            previous = 0;
        }
        if deadline != THEME_DEADLINE
            && deadline != INPUT_DEADLINE
            && (!pending.is_empty()
                || std::str::from_utf8(&keys).is_err_and(|error| error.error_len().is_none()))
        {
            deadline = INPUT_DEADLINE;
        }
    }
    // Partial OSC prefixes with a recognized command remain probe bytes.
    if pending.len() < 2 {
        keys.extend(pending);
    }
    (reply, keys)
}

fn parse_rgb(raw: &[u8]) -> Option<ThemeKind> {
    let channels = std::str::from_utf8(raw).ok()?.strip_prefix("rgb:")?;
    let mut parts = channels.split('/');
    let mut luminosity = 0.;
    for weight in [0.2126, 0.7152, 0.0722] {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 4 || !part.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let channel = f64::from(u16::from_str_radix(part, 16).ok()?)
            / f64::from((1_u32 << (4 * part.len())) - 1);
        let linear = if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        };
        luminosity += weight * linear;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(if (luminosity + 0.05) / 0.05 > 1.05 / (luminosity + 0.05) {
        ThemeKind::Light
    } else {
        ThemeKind::Dark
    })
}

#[cfg(unix)]
fn probe_terminal() -> (Option<ThemeKind>, Vec<u8>) {
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        termios::{OptionalActions, SpecialCodeIndex, Termios, tcgetattr, tcsetattr},
    };
    use std::{
        io::Write,
        os::fd::{AsFd, BorrowedFd},
        time::Instant,
    };

    struct Restore<'a> {
        fd: BorrowedFd<'a>,
        original: Termios,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            let _ = tcsetattr(self.fd, OptionalActions::Now, &self.original);
        }
    }

    fn ready(fd: BorrowedFd<'_>, duration: Duration) -> io::Result<bool> {
        let mut descriptors = [PollFd::from_borrowed_fd(fd, PollFlags::IN)];
        let timeout = Timespec {
            tv_sec: duration.as_secs() as _,
            tv_nsec: duration.subsec_nanos() as _,
        };
        let events = poll(&mut descriptors, Some(&timeout))?;
        if descriptors[0]
            .revents()
            .intersects(PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL)
        {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(events != 0 && descriptors[0].revents().contains(PollFlags::IN))
    }

    let run = || -> io::Result<_> {
        let input = io::stdin();
        let fd = input.as_fd();
        if ready(fd, Duration::ZERO)? {
            return Ok((None, Vec::new()));
        }
        let original = tcgetattr(fd)?;
        let mut temporary = original.clone();
        temporary.make_raw();
        temporary.special_codes[SpecialCodeIndex::VMIN] = 0;
        temporary.special_codes[SpecialCodeIndex::VTIME] = 0;
        let _restore = Restore { fd, original };
        tcsetattr(fd, OptionalActions::Now, &temporary)?;
        if ready(fd, Duration::ZERO)? {
            return Ok((None, Vec::new()));
        }

        let start = Instant::now();
        {
            let mut output = io::stdout().lock();
            output.write_all(b"\x1b]11;?\x1b\\")?;
            output.flush()?;
        }
        Ok(read_response(|deadline| {
            let now = start.elapsed();
            if now >= INPUT_DEADLINE {
                return Ok(None);
            }
            if !ready(fd, deadline.saturating_sub(now))? {
                return Ok(None);
            }
            let mut byte = [0];
            Ok((rustix::io::read(fd, &mut byte)? == 1).then(|| (start.elapsed(), byte[0])))
        }))
    };
    run().unwrap_or_default()
}

#[cfg(not(unix))]
fn probe_terminal() -> (Option<ThemeKind>, Vec<u8>) {
    (None, Vec::new())
}

fn decode_keys(input: &[u8]) -> Vec<TerminalInput> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let input = String::from_utf8_lossy(input);
    let mut text = input.as_ref();
    let mut events = Vec::new();
    while let Some(mut ch) = text.chars().next() {
        text = &text[ch.len_utf8()..];
        let mut modifiers_from_prefix = KeyModifiers::NONE;
        if ch == '\x1b'
            && let Some(next) = text
                .chars()
                .next()
                .filter(|ch| !matches!(ch, '[' | ']' | '\x1b'))
        {
            ch = next;
            text = &text[ch.len_utf8()..];
            modifiers_from_prefix = KeyModifiers::ALT;
        }
        let (code, modifiers) = match ch {
            '\r' => (KeyCode::Enter, KeyModifiers::NONE),
            '\t' => (KeyCode::Tab, KeyModifiers::NONE),
            '\x7f' | '\x08' => (KeyCode::Backspace, KeyModifiers::NONE),
            '\x1b' => {
                let known = [
                    ("[A", KeyCode::Up),
                    ("[B", KeyCode::Down),
                    ("[C", KeyCode::Right),
                    ("[D", KeyCode::Left),
                    ("[H", KeyCode::Home),
                    ("[F", KeyCode::End),
                    ("[3~", KeyCode::Delete),
                    ("[5~", KeyCode::PageUp),
                    ("[6~", KeyCode::PageDown),
                    ("[Z", KeyCode::BackTab),
                ];
                if let Some((sequence, code)) = known
                    .into_iter()
                    .find(|(sequence, _)| text.starts_with(sequence))
                {
                    text = &text[sequence.len()..];
                    (
                        code,
                        if code == KeyCode::BackTab {
                            KeyModifiers::SHIFT
                        } else {
                            KeyModifiers::NONE
                        },
                    )
                } else {
                    (KeyCode::Esc, KeyModifiers::NONE)
                }
            }
            '\x01'..='\x1a' => (
                KeyCode::Char((ch as u8 + b'a' - 1) as char),
                KeyModifiers::CONTROL,
            ),
            ch if ch.is_control() => continue,
            ch => (
                KeyCode::Char(ch),
                if ch.is_ascii_uppercase() {
                    KeyModifiers::SHIFT
                } else {
                    KeyModifiers::NONE
                },
            ),
        };
        events.push(TerminalInput::Key(KeyEvent::new(
            code,
            modifiers | modifiers_from_prefix,
        )));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::VecDeque;

    #[test]
    fn probe_preserves_alt_enter_and_a_split_arrow() {
        let mut bytes: VecDeque<_> = b"\x1b\r\x1b]11;rgb:f/f/f\x07\x1b[A"
            .iter()
            .copied()
            .enumerate()
            .map(|(index, byte)| {
                let millis = if index >= 19 { 25 } else { 20 };
                (Duration::from_millis(millis), byte)
            })
            .collect();
        let (theme, input) = read_response(|deadline| {
            Ok(bytes
                .front()
                .is_some_and(|(time, _)| *time <= deadline)
                .then(|| bytes.pop_front().unwrap()))
        });
        assert_eq!(theme, Some(ThemeKind::Light));
        let decoded: Vec<_> = decode_keys(&input)
            .into_iter()
            .map(|event| match event {
                TerminalInput::Key(key) => key,
                _ => panic!("expected a key"),
            })
            .collect();
        assert_eq!(
            decoded,
            [
                KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)
            ]
        );
    }
}
