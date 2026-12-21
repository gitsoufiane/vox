use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::os::fd::AsRawFd;

use anyhow::{Context, Result};

const ROWS: usize = 10;

pub fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Show a filterable list on the terminal. Returns the index into `items`; None when cancelled.
pub fn select(title: &str, items: &[String], initial: usize) -> Result<Option<usize>> {
    if items.is_empty() || !is_interactive() {
        return Ok(None);
    }
    // Read from the tty directly: stdin's buffer would swallow the rest of an arrow-key burst,
    // so the narrow poll for a lone Esc in `read_escape` would see nothing.
    let mut tty = File::open("/dev/tty").context("cannot open the terminal")?;
    let _guard = RawMode::enter(tty.as_raw_fd())?;
    let mut out = io::stdout();
    write!(out, "\x1b[?25l")?;
    let mut state = State::new(items.to_vec(), initial);
    let mut lines = 0usize;
    // A lone Esc has no byte after it. Poll stdin: on macOS poll() on a separate /dev/tty
    // open returns POLLNVAL.
    let mut more = || {
        let mut pfd = libc::pollfd {
            fd: libc::STDIN_FILENO,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, 100 ms timeout.
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        ready > 0
    };
    let result = (|| -> Result<Option<usize>> {
        loop {
            let frame = state.render(title, terminal_width());
            if lines > 0 {
                move_to_top(&mut out, lines)?;
            }
            write!(out, "{frame}")?;
            out.flush()?;
            lines = frame.lines().count();
            match read_key(&mut tty, &mut more)? {
                Key::Up => state.move_by(-1),
                Key::Down => state.move_by(1),
                Key::Enter => return Ok(state.current()),
                Key::Cancel => return Ok(None),
                Key::Backspace => state.backspace(),
                Key::Char(c) => state.push_char(c),
                Key::Other => {}
            }
        }
    })();
    if lines > 0 {
        move_to_top(&mut out, lines)?;
    }
    write!(out, "\x1b[?25h")?;
    out.flush()?;
    result
}

/// Put the cursor on the first line of a frame of `lines` lines and clear from there down.
fn move_to_top(out: &mut impl Write, lines: usize) -> io::Result<()> {
    write!(out, "\r")?;
    if lines > 1 {
        write!(out, "\x1b[{}A", lines - 1)?;
    }
    write!(out, "\x1b[J")
}

fn terminal_width() -> usize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ fills `ws`; on failure it stays zeroed and we use 80.
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
    if ok && ws.ws_col > 0 {
        ws.ws_col as usize
    } else {
        80
    }
}

/// Cut `s` to `width` characters, so no line wraps: wrapped lines break the redraw.
fn fit(s: &str, width: usize) -> String {
    s.chars().take(width.saturating_sub(1)).collect()
}

struct RawMode {
    saved: libc::termios,
    fd: i32,
}

impl RawMode {
    fn enter(fd: i32) -> Result<Self> {
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Err(std::io::Error::last_os_error()).context("cannot read terminal settings");
        }
        let mut raw = saved;
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) } != 0 {
            return Err(std::io::Error::last_os_error()).context("cannot set terminal mode");
        }
        Ok(Self { saved, fd })
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved) };
    }
}

enum Key {
    Up,
    Down,
    Enter,
    Cancel,
    Backspace,
    Char(char),
    Other,
}

/// `more` says whether another byte is ready right now; it tells a lone Esc from Esc [ A.
fn read_key(r: &mut impl Read, more: &mut impl FnMut() -> bool) -> Result<Key> {
    let mut b = [0u8; 1];
    if r.read(&mut b)? == 0 {
        return Ok(Key::Cancel);
    }
    Ok(match b[0] {
        b'\r' | b'\n' => Key::Enter,
        0x03 => Key::Cancel,
        0x7f | 0x08 => Key::Backspace,
        0x10 => Key::Up,
        0x0e => Key::Down,
        0x1b => read_escape(r, more)?,
        c if c < 0x20 => Key::Other,
        c if c < 0x80 => Key::Char(c as char),
        first => Key::Char(read_utf8(first, r)?),
    })
}

/// After Esc: arrow keys send `[A`/`[B` (or `OA`/`OB`); Delete and PageUp send `[3~`, `[5~`.
/// Read the whole sequence, up to its final byte (0x40..=0x7e), so no byte leaks into the filter.
fn read_escape(r: &mut impl Read, more: &mut impl FnMut() -> bool) -> Result<Key> {
    if !more() {
        return Ok(Key::Cancel);
    }
    let mut b = [0u8; 1];
    if r.read(&mut b)? == 0 || !matches!(b[0], b'[' | b'O') {
        return Ok(Key::Other);
    }
    loop {
        if r.read(&mut b)? == 0 {
            return Ok(Key::Other);
        }
        if (0x40..=0x7e).contains(&b[0]) {
            return Ok(match b[0] {
                b'A' => Key::Up,
                b'B' => Key::Down,
                _ => Key::Other,
            });
        }
    }
}

fn read_utf8(first: u8, r: &mut impl Read) -> Result<char> {
    let extra = if first & 0xE0 == 0xC0 {
        1
    } else if first & 0xF0 == 0xE0 {
        2
    } else {
        3
    };
    let mut buf = vec![first];
    for _ in 0..extra {
        let mut b = [0u8; 1];
        r.read_exact(&mut b)?;
        buf.push(b[0]);
    }
    Ok(String::from_utf8_lossy(&buf)
        .chars()
        .next()
        .unwrap_or('\u{fffd}'))
}

struct State {
    items: Vec<String>,
    matches: Vec<usize>,
    selected: usize,
    offset: usize,
    query: String,
}

impl State {
    fn new(items: Vec<String>, initial: usize) -> Self {
        let mut s = Self {
            items,
            matches: Vec::new(),
            selected: 0,
            offset: 0,
            query: String::new(),
        };
        let keep = initial.min(s.items.len().saturating_sub(1));
        s.refilter(keep);
        s
    }

    fn current(&self) -> Option<usize> {
        self.matches.get(self.selected).copied()
    }

    fn refilter(&mut self, keep: usize) {
        let q = self.query.to_lowercase();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, label)| label.to_lowercase().contains(&q))
            .map(|(i, _)| i)
            .collect();
        self.selected = self.matches.iter().position(|&i| i == keep).unwrap_or(0);
        self.scroll();
    }

    fn move_by(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let n = self.matches.len() as isize;
        self.selected = (self.selected as isize + delta).clamp(0, n - 1) as usize;
        self.scroll();
    }

    fn scroll(&mut self) {
        if self.selected < self.offset {
            self.offset = self.selected;
        }
        if self.selected >= self.offset + ROWS {
            self.offset = self.selected + 1 - ROWS;
        }
    }

    fn push_char(&mut self, c: char) {
        let keep = self.current().unwrap_or(0);
        self.query.push(c);
        self.refilter(keep);
    }

    fn backspace(&mut self) {
        let keep = self.current().unwrap_or(0);
        self.query.pop();
        self.refilter(keep);
    }

    fn render(&self, title: &str, width: usize) -> String {
        let mut lines = vec![
            fit(
                &format!("{title}  (↑↓ move · type to filter · Enter select · Esc cancel)"),
                width,
            ),
            fit(&format!("filter: {}", self.query), width),
        ];
        if self.matches.is_empty() {
            lines.push("  (no match)".to_string());
            return lines.join("\n");
        }
        let end = (self.offset + ROWS).min(self.matches.len());
        for (pos, &idx) in self.matches[self.offset..end].iter().enumerate() {
            let label = fit(&self.items[idx], width.saturating_sub(2));
            if self.offset + pos == self.selected {
                lines.push(format!("❯ \x1b[7m{label}\x1b[0m"));
            } else {
                lines.push(format!("  {label}"));
            }
        }
        if self.matches.len() > ROWS {
            lines.push(format!("  {}/{}", self.selected + 1, self.matches.len()));
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> Vec<String> {
        ["af_alloy", "af_bella", "af_heart", "Zoey"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn filters_by_case_insensitive_substring() {
        let mut s = State::new(items(), 1);
        for c in "HEART".chars() {
            s.push_char(c);
        }
        assert_eq!(s.current(), Some(2));
        assert_eq!(s.matches, vec![2]);
    }

    #[test]
    fn backspace_widens_the_filter_again() {
        let mut s = State::new(items(), 0);
        for c in "zo".chars() {
            s.push_char(c);
        }
        assert_eq!(s.current(), Some(3));
        s.backspace();
        s.backspace();
        assert_eq!(s.current(), Some(3));
        assert_eq!(s.matches.len(), 4);
    }

    #[test]
    fn missing_query_has_no_current_and_keeps_moving_safe() {
        let mut s = State::new(items(), 0);
        s.push_char('x');
        assert_eq!(s.current(), None);
        s.move_by(1);
        assert_eq!(s.current(), None);
        s.backspace();
        assert_eq!(s.current(), Some(0));
    }

    #[test]
    fn moves_clamp_and_scroll_keeps_selection_visible() {
        let many: Vec<String> = (0..25).map(|i| format!("v{i}")).collect();
        let mut s = State::new(many, 0);
        s.move_by(-1);
        assert_eq!(s.current(), Some(0));
        for _ in 0..14 {
            s.move_by(1);
        }
        assert_eq!(s.current(), Some(14));
        assert!(s.offset <= 14 && 14 < s.offset + ROWS);
        let frame = s.render("Voice", 80);
        assert!(frame.contains("❯ \x1b[7mv14"));
        assert!(frame.contains("15/25"));
    }

    #[test]
    fn long_labels_are_cut_so_no_line_wraps() {
        let s = State::new(vec!["x".repeat(200)], 0);
        for line in s.render("Model", 40).lines() {
            let visible = line.replace("\x1b[7m", "").replace("\x1b[0m", "");
            assert!(visible.chars().count() < 40, "{visible}");
        }
    }

    fn keys(bytes: &[u8], more: bool) -> Vec<String> {
        let mut r = bytes;
        let mut out = Vec::new();
        while !r.is_empty() {
            out.push(match read_key(&mut r, &mut || more).unwrap() {
                Key::Up => "up".into(),
                Key::Down => "down".into(),
                Key::Enter => "enter".into(),
                Key::Cancel => "cancel".into(),
                Key::Backspace => "bs".into(),
                Key::Char(c) => c.to_string(),
                Key::Other => "other".into(),
            });
        }
        out
    }

    #[test]
    fn escape_sequences_are_read_whole() {
        assert_eq!(
            keys(b"\x1b[A\x1b[B\x1bOA\r", true),
            ["up", "down", "up", "enter"]
        );
        // Delete and PageUp end in '~', which must not reach the filter.
        assert_eq!(keys(b"\x1b[3~\x1b[5~x", true), ["other", "other", "x"]);
        assert_eq!(keys(b"\x1b", false), ["cancel"]);
        assert_eq!(keys("é\x7f\x03".as_bytes(), true), ["é", "bs", "cancel"]);
    }
}
