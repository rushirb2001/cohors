//! A tick-box list at the terminal: `cohors init` shows the folders it found
//! and the user ticks the ones cohors should watch.
//!
//! The list itself ([`Picker`]) is plain data with no terminal in it, so its
//! behaviour is unit-tested; [`run`] is the thin part that reads keys and
//! redraws. It draws in place under the prompt (no alternate screen), and a
//! guard puts the terminal back to normal on every way out, a panic included.

use std::io::Write;

use anyhow::{Context, Result};

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// What is being chosen, e.g. `~/work/clients`.
    pub label: String,
    /// A short fact beside it, e.g. `12 repositories`.
    pub note: String,
    /// Whether it is ticked.
    pub on: bool,
}

/// A key, already reduced to what the list understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Toggle,
    All,
    Nothing,
    Confirm,
    Cancel,
    Other,
}

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Stay,
    Done,
    Cancelled,
}

/// The list and where the cursor is.
#[derive(Debug, Clone)]
pub struct Picker {
    rows: Vec<Row>,
    cursor: usize,
}

impl Picker {
    /// Control characters are dropped from what is shown, so nothing in a
    /// folder's name can move the cursor or recolour the terminal.
    pub fn new(mut rows: Vec<Row>) -> Self {
        for row in &mut rows {
            row.label.retain(|c| !c.is_control());
            row.note.retain(|c| !c.is_control());
        }
        Self { rows, cursor: 0 }
    }

    /// Apply one key. Confirming with nothing ticked does nothing: a config
    /// with no folders in it is the empty screen this list exists to prevent.
    pub fn key(&mut self, key: Key) -> Step {
        let last = self.rows.len().saturating_sub(1);
        match key {
            Key::Up => self.cursor = self.cursor.saturating_sub(1),
            Key::Down => self.cursor = (self.cursor + 1).min(last),
            Key::Toggle => {
                if let Some(row) = self.rows.get_mut(self.cursor) {
                    row.on = !row.on;
                }
            }
            Key::All => self.rows.iter_mut().for_each(|r| r.on = true),
            Key::Nothing => self.rows.iter_mut().for_each(|r| r.on = false),
            Key::Confirm if self.rows.iter().any(|r| r.on) => return Step::Done,
            Key::Cancel => return Step::Cancelled,
            Key::Confirm | Key::Other => {}
        }
        Step::Stay
    }

    /// How many rows the list has.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Put the cursor on row `row` (a click on it); past the end is ignored.
    pub fn go_to(&mut self, row: usize) {
        if row < self.rows.len() {
            self.cursor = row;
        }
    }

    /// The labels that are ticked, in list order.
    pub fn chosen(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter(|r| r.on)
            .map(|r| r.label.clone())
            .collect()
    }

    /// The list as lines of text: a marker on the cursor's row, a box per row,
    /// then a count of what is ticked.
    ///
    /// With `color` the boxes hold a real tick in cohors's purple and the
    /// cursor is the dashboard's own arrow. Without it (`NO_COLOR`, a plain
    /// terminal) they are `[x]` and `>`, which read the same in every font.
    pub fn lines(&self, color: bool) -> Vec<String> {
        let width = self
            .rows
            .iter()
            .map(|r| r.label.chars().count())
            .max()
            .unwrap_or(0);
        let note_width = self
            .rows
            .iter()
            .map(|r| r.note.chars().count())
            .max()
            .unwrap_or(0);
        let (r, g, b) = crate::ui::SPIDER_PURPLE_RGB;
        let brand = format!("1;38;2;{r};{g};{b}");
        let paint = |code: &str, text: &str| {
            if color {
                format!("\x1b[{code}m{text}\x1b[0m")
            } else {
                text.to_string()
            }
        };
        let (tick, arrow) = if color {
            ("\u{2713}", "\u{25b8}")
        } else {
            ("x", ">")
        };
        let mut out: Vec<String> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                let here = i == self.cursor;
                let mark = if row.on {
                    format!(
                        "{}{}{}",
                        paint("2", "["),
                        paint(&brand, tick),
                        paint("2", "]")
                    )
                } else {
                    paint("2", "[ ]")
                };
                let label = format!("{:<width$}", row.label);
                let label = match (here, row.on) {
                    (true, _) => paint("1", &label),
                    (false, true) => label,
                    (false, false) => paint("2", &label),
                };
                let line = format!(
                    "  {} {mark} {label}   {}",
                    if here {
                        paint(&brand, arrow)
                    } else {
                        " ".into()
                    },
                    paint("2", &row.note)
                );
                if here && color {
                    // The whole row under the cursor sits on the masthead's
                    // plum band, out to the end of the longest row.
                    let pad = note_width - row.note.chars().count() + 2;
                    format!(
                        "\x1b[48;2;58;34;54m{}{}\x1b[0m",
                        line.replace("\x1b[0m", "\x1b[0m\x1b[48;2;58;34;54m"),
                        " ".repeat(pad)
                    )
                } else {
                    line
                }
            })
            .collect();
        let ticked = self.rows.iter().filter(|r| r.on).count();
        out.push(String::new());
        out.push(if ticked == 0 {
            format!("  {}", paint("33", "Tick at least one folder to continue."))
        } else {
            format!(
                "  {} {}",
                paint(&brand, &ticked.to_string()),
                paint("2", &format!("of {} ticked", self.rows.len()))
            )
        });
        out
    }
}

/// Puts the terminal back to normal when dropped, so no way out of [`run`]
/// (an error, a panic) leaves the shell in raw mode or holding the mouse.
struct Raw;

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = ratatui::crossterm::execute!(
            std::io::stdout(),
            ratatui::crossterm::event::DisableMouseCapture
        );
        let _ = ratatui::crossterm::terminal::disable_raw_mode();
    }
}

/// The list's buttons, in the order they are drawn under it.
pub const KEYS: [(&str, &str); 6] = [
    ("\u{2191}\u{2193}", "move"),
    ("space", "tick"),
    ("a", "all"),
    ("n", "none"),
    ("enter", "save"),
    ("q", "cancel"),
];

/// Show the list and let the user tick rows. `Some(labels)` when they confirm,
/// `None` when they leave with q, Esc or Ctrl-C. `heading` is drawn over the
/// list and the key bar under it; both are cleared with it.
///
/// The mouse works too: a click on a row ticks or unticks it, and a click on
/// one of the key bar's buttons does what that key does.
pub fn run(picker: &mut Picker, color: bool, heading: &str) -> Result<Option<Vec<String>>> {
    use ratatui::crossterm::cursor::MoveUp;
    use ratatui::crossterm::event::{
        self, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton,
        MouseEventKind,
    };
    use ratatui::crossterm::terminal::{Clear, ClearType, enable_raw_mode};
    use ratatui::crossterm::{execute, queue};

    let mut out = std::io::stdout();
    enable_raw_mode().context("entering raw mode for the folder list")?;
    let _raw = Raw;
    let _ = execute!(out, EnableMouseCapture);
    let footer = format!("\n{}", super::key_bar(&KEYS, color));
    let above = heading.lines().count();
    let mut drawn = 0u16;
    let step = loop {
        if drawn > 0 {
            queue!(out, MoveUp(drawn), Clear(ClearType::FromCursorDown))?;
        }
        let mut lines: Vec<String> = heading.lines().map(str::to_owned).collect();
        lines.extend(picker.lines(color));
        lines.extend(footer.lines().map(str::to_owned));
        for line in &lines {
            // Raw mode does not turn a newline into a return to column one.
            write!(out, "{line}\r\n")?;
        }
        out.flush()?;
        drawn = lines.len() as u16;
        // Where the block starts on screen, to place a click in it.
        let top = ratatui::crossterm::cursor::position()
            .ok()
            .map(|(_, row)| row.saturating_sub(drawn));

        let key = match event::read().context("reading a key")? {
            Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Up | KeyCode::Char('k') => Key::Up,
                KeyCode::Down | KeyCode::Char('j') => Key::Down,
                KeyCode::Char(' ') | KeyCode::Char('x') => Key::Toggle,
                KeyCode::Char('a') => Key::All,
                KeyCode::Char('n') => Key::Nothing,
                KeyCode::Enter => Key::Confirm,
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => Key::Cancel,
                KeyCode::Char('q') | KeyCode::Esc => Key::Cancel,
                _ => Key::Other,
            },
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let line = top.and_then(|top| m.row.checked_sub(top)).map(usize::from);
                match line {
                    // A row of the list: go there and tick or untick it.
                    Some(line) if line >= above && line < above + picker.len() => {
                        picker.go_to(line - above);
                        Key::Toggle
                    }
                    // The key bar's three rows are the last of the block.
                    Some(line) if line + 3 >= usize::from(drawn) && line < usize::from(drawn) => {
                        match super::look::band_button_at("", &KEYS, usize::from(m.column)) {
                            Some(1) => Key::Toggle,
                            Some(2) => Key::All,
                            Some(3) => Key::Nothing,
                            Some(4) => Key::Confirm,
                            Some(5) => Key::Cancel,
                            _ => Key::Other,
                        }
                    }
                    _ => Key::Other,
                }
            }
            _ => Key::Other,
        };
        match picker.key(key) {
            Step::Stay => {}
            done => break done,
        }
    };
    execute!(out, MoveUp(drawn), Clear(ClearType::FromCursorDown))?;
    Ok((step == Step::Done).then(|| picker.chosen()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Picker {
        Picker::new(
            [
                ("~/code", "12 repositories"),
                ("~/work/clients", "2 repositories"),
            ]
            .into_iter()
            .map(|(label, note)| Row {
                label: label.into(),
                note: note.into(),
                on: true,
            })
            .collect(),
        )
    }

    #[test]
    fn rows_are_ticked_and_unticked_where_the_cursor_is() {
        let mut p = list();
        assert_eq!(p.chosen(), ["~/code", "~/work/clients"]);
        p.key(Key::Down);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["~/code"]);
        // The cursor stops at the ends instead of wrapping.
        p.key(Key::Down);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["~/code", "~/work/clients"]);
        p.key(Key::Up);
        p.key(Key::Up);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["~/work/clients"]);
    }

    #[test]
    fn a_click_on_a_row_goes_there_and_ticks_it() {
        let mut p = list();
        p.go_to(1);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["~/code"]);
        // A click below the list changes nothing.
        p.go_to(9);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["~/code", "~/work/clients"]);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn nothing_ticked_cannot_be_confirmed() {
        let mut p = list();
        assert_eq!(p.key(Key::Nothing), Step::Stay);
        assert!(p.chosen().is_empty());
        assert_eq!(p.key(Key::Confirm), Step::Stay);
        assert!(p.lines(false).last().unwrap().contains("Tick at least one"));
        assert_eq!(p.key(Key::All), Step::Stay);
        assert_eq!(p.key(Key::Confirm), Step::Done);
        assert_eq!(list().key(Key::Cancel), Step::Cancelled);
    }

    #[test]
    fn the_list_reads_as_boxes_with_the_cursor_marked() {
        let mut p = list();
        p.key(Key::Down);
        p.key(Key::Toggle);
        let lines = p.lines(false);
        assert_eq!(lines[0], "    [x] ~/code           12 repositories");
        assert_eq!(lines[1], "  > [ ] ~/work/clients   2 repositories");
        assert_eq!(lines[3], "  1 of 2 ticked");
        // In colour the box holds a real tick and the cursor is the dashboard's arrow.
        let fancy = p.lines(true).join("\n");
        assert!(
            fancy.contains('\u{2713}') && fancy.contains('\u{25b8}'),
            "{fancy}"
        );
        // Without colour there is not one escape code in it.
        assert!(lines.iter().all(|l| !l.contains('\x1b')));
    }
}
