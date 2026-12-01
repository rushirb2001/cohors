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
    /// It cannot be ticked (an agent that is not installed): it is listed, with
    /// its note saying why, and no key or click changes it.
    pub locked: bool,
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
    /// What is being chosen, for the line that asks for at least one.
    noun: &'static str,
}

impl Picker {
    /// Control characters are dropped from what is shown, so nothing in a
    /// folder's name can move the cursor or recolour the terminal.
    pub fn new(mut rows: Vec<Row>) -> Self {
        for row in &mut rows {
            row.label.retain(|c| !c.is_control());
            row.note.retain(|c| !c.is_control());
        }
        // A row that cannot be ticked never starts ticked.
        for row in &mut rows {
            if row.locked {
                row.on = false;
            }
        }
        Self {
            rows,
            cursor: 0,
            noun: "folder",
        }
    }

    /// Say `agent` (not `folder`) in the line that asks for at least one.
    pub fn noun(mut self, noun: &'static str) -> Self {
        self.noun = noun;
        self
    }

    /// Apply one key. Confirming with nothing ticked does nothing: a config
    /// with no folders in it is the empty screen this list exists to prevent.
    pub fn key(&mut self, key: Key) -> Step {
        let last = self.rows.len().saturating_sub(1);
        match key {
            Key::Up => self.cursor = self.cursor.saturating_sub(1),
            Key::Down => self.cursor = (self.cursor + 1).min(last),
            Key::Toggle => {
                if let Some(row) = self.rows.get_mut(self.cursor)
                    && !row.locked
                {
                    row.on = !row.on;
                }
            }
            Key::All => self
                .rows
                .iter_mut()
                .filter(|r| !r.locked)
                .for_each(|r| r.on = true),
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
                let mark = if row.locked {
                    // Listed, but not for ticking.
                    paint("2", "[-]")
                } else if row.on {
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
                    (true, _) if !row.locked => paint("1", &label),
                    (true, _) => paint("2", &label),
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
        let tickable = self.rows.iter().filter(|r| !r.locked).count();
        out.push(String::new());
        out.push(if ticked == 0 {
            format!(
                "  {}",
                paint(
                    "33",
                    &format!("Tick at least one {} to continue.", self.noun)
                )
            )
        } else {
            format!(
                "  {} {}",
                paint(&brand, &ticked.to_string()),
                paint("2", &format!("of {tickable} ticked"))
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

/// The buttons on the full-screen list's band: every key that does something
/// a click can do too (moving is left to the arrows, or a click on a row).
pub const BAND_KEYS: [(&str, &str); 5] = [
    ("space", "tick"),
    ("a", "all"),
    ("n", "none"),
    ("enter", "save"),
    ("q", "cancel"),
];

/// The words on a full-screen list: the frame's title, the title bar and its
/// note, and what the band says it does.
#[derive(Debug, Clone, Copy)]
pub struct Labels {
    pub frame: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    pub band: &'static str,
}

/// `cohors init`'s folder list.
pub const FOLDERS: Labels = Labels {
    frame: "cohors init",
    title: "Choose your folders",
    note: "tick the ones cohors should watch",
    band: "Save and watch",
};

/// The list's rows and count, each `width` wide: on the panel colour, the
/// row under the cursor in plum.
fn rows(picker: &Picker, width: usize) -> Vec<String> {
    use super::{PANEL, PLUM, on_panel};
    picker
        .lines(true)
        .iter()
        .map(|line| {
            if line.starts_with(PLUM) {
                on_panel(line, PLUM, width)
            } else {
                on_panel(line, PANEL, width)
            }
        })
        .collect()
}

/// The list as the full screen draws it, `width` wide: one rounded frame on
/// a raised surface holding the masthead (`head()`, drawn at the inside
/// width), a title bar, the rows, and the band (`lit` or not). Returns the
/// body's lines, the index of the list's first row, and the band with the
/// frame's bottom edge under it.
pub fn screen(
    picker: &Picker,
    head: &dyn Fn() -> String,
    labels: Labels,
    width: usize,
    lit: bool,
) -> (Vec<String>, usize, String) {
    use super::{FRAME_INSET, frame_band, frame_lines, frame_open, frame_side};
    let inner = width - 2 * FRAME_INSET;
    // The masthead and the band size themselves to the look's width.
    let _narrow = super::look::narrow_to(inner);
    let mut body = frame_open(labels.frame, width);
    body.extend(frame_lines(&head(), width));
    body.push(frame_side("", width));
    body.extend(frame_lines(
        &super::title_bar(
            &format!("     \u{25a4} {}", labels.title),
            &format!("{}  ", labels.note),
            "70;44;66",
            "224;154;212",
            inner,
            true,
        ),
        width,
    ));
    let first = body.len();
    for row in rows(picker, inner) {
        body.push(frame_side(&row, width));
    }
    body.push(frame_side("", width));
    let band = super::look::action_band(labels.band, &BAND_KEYS, lit)
        .unwrap_or_else(|| super::key_bar(&BAND_KEYS, true));
    (body, first, frame_band(&band, width))
}

/// [`run`], on the whole screen in the middle of the terminal, in the look of
/// the launch screen: the list in a frame under `head` and a band of buttons
/// that pulses while it waits. `head` gives the masthead at the look's width.
/// Clicks land exactly, because cohors placed every row itself.
pub fn run_full(
    picker: &mut Picker,
    head: &dyn Fn() -> String,
    labels: Labels,
) -> Result<Option<Vec<String>>> {
    use ratatui::crossterm::event::{
        self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
    };

    let width = super::look::get().width.max(40);

    let _guard = super::FullScreen::enter()?;
    let mut lit = true;
    let (mut body, first, band) = screen(picker, head, labels, width, lit);
    // The band's own rows: not the frame's empty row and edge under it.
    let band_rows = band.lines().count().saturating_sub(2) as u16;
    // The frame runs straight on into the band: no gap between them.
    let mut at = super::draw_full(&body, 0, &band)?;
    let step = loop {
        match event::poll(std::time::Duration::from_millis(650)) {
            Ok(true) => {}
            Ok(false) => {
                lit = !lit;
                super::draw_band(&screen(picker, head, labels, width, lit).2, at)?;
                continue;
            }
            Err(_) => break Step::Cancelled,
        }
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
                match at.column(m.column) {
                    Some(col) if at.on_band(m.row, band_rows) => {
                        let _narrow = super::look::narrow_to(width - 2 * super::FRAME_INSET);
                        let col = col.checked_sub(super::FRAME_INSET).unwrap_or(usize::MAX);
                        match super::look::band_button_at(labels.band, &BAND_KEYS, col) {
                            Some(0) => Key::Toggle,
                            Some(1) => Key::All,
                            Some(2) => Key::Nothing,
                            Some(3) => Key::Confirm,
                            Some(4) => Key::Cancel,
                            _ => Key::Other,
                        }
                    }
                    Some(col) if col < width && m.row >= at.top => {
                        let row = usize::from(m.row - at.top);
                        match row.checked_sub(first) {
                            Some(i) if i < picker.len() => {
                                picker.go_to(i);
                                Key::Toggle
                            }
                            _ => Key::Other,
                        }
                    }
                    _ => Key::Other,
                }
            }
            Event::Resize(..) => {
                at = super::draw_full(&body, 0, &screen(picker, head, labels, width, lit).2)?;
                Key::Other
            }
            _ => Key::Other,
        };
        match picker.key(key) {
            Step::Stay => {}
            done => break done,
        }
        if key != Key::Other {
            let (b, _, band) = screen(picker, head, labels, width, lit);
            body = b;
            at = super::draw_full(&body, 0, &band)?;
        }
    };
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
                locked: false,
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
    fn the_full_screen_is_one_frame_of_one_width() {
        let mut p = list();
        p.key(Key::Down);
        let (body, first, band) = screen(&p, &|| "head".to_string(), FOLDERS, 96, true);
        // The frame's edge and an empty row, the head, a gap, the title bar,
        // then the rows.
        assert_eq!(first, 5);
        assert!(body[first].contains("~/code"));
        assert!(
            body[first + 1].contains(super::super::PLUM),
            "the cursor row is plum"
        );
        // Every row of the frame, band included, is the same width.
        for line in body.iter().chain(
            band.lines()
                .collect::<Vec<_>>()
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .iter(),
        ) {
            assert_eq!(super::super::shown_columns(line), 96, "{line:?}");
        }
        // A click on a band button is one of the keys the band names.
        assert_eq!(BAND_KEYS[3], ("enter", "save"));
    }

    /// A row that cannot be ticked (an agent that is not installed) is shown
    /// with its reason and is untouched by every key, a click included.
    #[test]
    fn a_locked_row_is_listed_but_nothing_ticks_it() {
        let mut p = Picker::new(vec![
            Row {
                label: "Claude Code".into(),
                note: "claude mcp add".into(),
                on: true, // starts ticked, but it is locked: it is unticked
                locked: true,
            },
            Row {
                label: "Codex".into(),
                note: "codex mcp add".into(),
                on: false,
                locked: false,
            },
        ])
        .noun("agent");
        assert!(p.chosen().is_empty(), "a locked row is never ticked");
        p.key(Key::Toggle);
        assert!(p.chosen().is_empty());
        p.key(Key::All);
        assert_eq!(p.chosen(), ["Codex"], "all ticks only what can be ticked");
        p.go_to(0);
        p.key(Key::Toggle);
        assert_eq!(p.chosen(), ["Codex"]);
        let lines = p.lines(false);
        assert!(lines[0].contains("[-] Claude Code"), "{lines:?}");
        assert!(lines[1].contains("[x] Codex"), "{lines:?}");
        assert!(lines.last().unwrap().contains("1 of 1 ticked"), "{lines:?}");
        // With nothing ticked the line asks for an agent, not a folder.
        p.key(Key::Nothing);
        assert!(
            p.lines(false)
                .last()
                .unwrap()
                .contains("Tick at least one agent to continue."),
        );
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
