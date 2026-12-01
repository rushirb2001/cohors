//! The leftovers screen: its state, its keys and how it is drawn.
//!
//! Everything here is pure. [`State`] holds what the screen shows and which
//! view is open; [`State::key`] changes it and answers with an [`Effect`] for
//! the event loop to carry out (read a diff, run steps, rescan, leave), so the
//! loop is the only part that touches the terminal, git or the disk. That is
//! what lets every view be snapshot-tested as plain text.
//!
//! The views form a stack, so Esc always goes back to where you came from:
//!
//! ```text
//! List ─ enter ─▶ Changes ─ enter ─▶ Diff
//!   │               │
//!   └── c ──────────┴──▶ Options ─ enter ─▶ Confirm ─ y ─▶ Running ─▶ Done
//!   └── a ─▶ ClearAll ─ y ─▶ Running ─▶ Done
//! ```
//!
//! An option that commits (save, save and remove, commit) offers its message as
//! a choice: the one cohors drafted from the work first, a safe placeholder,
//! and a blank for the person's own. Up and down pick one, `e` edits the
//! highlighted one in place, `y` commits with it. "Clear all" lists the drafted
//! message of every item that will commit, and `e` edits any of them.
//!
//! A hand-back is the one option that is not a run: its confirmation says
//! where it opens, what it runs and what the agent is asked, and `enter` has
//! the loop open a tab in the terminal the person is in (`Effect::HandBack`)
//! and come back to the list with a line saying what happened.
//!
//! It is drawn in the raised frame the launch screen and the folder picker use
//! (`frame_open`, `frame_side`, `frame_band`), at the look's width, so no line
//! can be wider than the frame whatever the terminal.

use std::cell::Cell;

use cohors_core::commit_message::{MessageChoice, MessageKind};
use cohors_core::detail::{CheckoutChanges, FileChange};
use cohors_core::leftovers::{Group, Leftover, Leftovers};
use cohors_core::options::{OptionKind, WorkOption};

use super::exec::{self, ItemResult, Job, Status};
use crate::commands::handback as hand;
use crate::commands::{
    FRAME_INSET, PANEL, PLUM, bold, brand, dim, frame_band, frame_lines, frame_open, frame_side,
    look, on_panel, plural, sgr, title_bar, wrap,
};
use crate::launcher::Launcher;
use crate::ui::text::{cell, cell_right, clip, clip_start, safe};

/// The most rows the said line under the page may take. It is gone at the next
/// key, so a long one (a hand-back's request, said in full because it could
/// not be given to the runner) may take a few rows for a moment.
const NOTICE_ROWS: usize = 6;

/// What one scan found, with where it looked: the screen's data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    pub leftovers: Leftovers,
    /// The folders searched, as shown (`~/code`).
    pub roots: Vec<String>,
    /// How many repositories were read.
    pub repos: usize,
    /// How long the scan took.
    pub took_ms: u128,
}

/// A key, as the screen understands it (the loop translates the terminal's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
    Char(char),
    /// Ctrl-C: leaves from anywhere.
    Interrupt,
}

/// How the screen was left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Go on to the dashboard.
    Dashboard,
    /// Leave cohors.
    Quit,
}

/// What the event loop must do after a key.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    None,
    Exit(Exit),
    /// Read what row `0` holds (commits not pushed, files not committed) and
    /// call [`State::show_changes`].
    LoadChanges(usize),
    /// Read one file's diff and call [`State::show_diff`].
    LoadDiff {
        item: usize,
        file: FileChange,
    },
    /// Run these jobs on the action pool; each finished one comes back
    /// through [`State::record`].
    Run(Vec<Job>),
    /// Look again at everything (after a run) and call [`State::reload`].
    Rescan,
    /// Hand item `item` back to the agent that made it: open its conversation
    /// where the person is, asking it `request` (already cleaned), then call
    /// [`State::handed_back`] with what happened.
    HandBack {
        item: usize,
        request: String,
    },
}

// ── The views ────────────────────────────────────────────────────────────────

/// Commits and files of one item, with a cursor over them (commits first).
#[derive(Debug, Clone)]
pub struct ChangesView {
    pub item: usize,
    pub data: CheckoutChanges,
    pub cursor: usize,
    top: Cell<usize>,
}

impl ChangesView {
    fn new(item: usize, data: CheckoutChanges) -> Self {
        // Start on the first file: that is what Enter opens.
        let cursor = if data.files.is_empty() {
            0
        } else {
            data.commits.len()
        };
        ChangesView {
            item,
            data,
            cursor,
            top: Cell::new(0),
        }
    }

    fn rows(&self) -> usize {
        self.data.commits.len() + self.data.files.len()
    }

    /// The file the cursor is on, if it is on one.
    fn file(&self) -> Option<&FileChange> {
        self.cursor
            .checked_sub(self.data.commits.len())
            .and_then(|i| self.data.files.get(i))
    }
}

/// One file's diff, scrolled.
#[derive(Debug, Clone)]
pub struct DiffView {
    pub item: usize,
    pub file: FileChange,
    pub lines: Vec<String>,
    pub truncated: bool,
    top: Cell<usize>,
}

/// The options menu of one item.
#[derive(Debug, Clone)]
pub struct OptionsView {
    pub item: usize,
    pub cursor: usize,
    top: Cell<usize>,
}

/// An option waiting for a yes: its steps, listed.
#[derive(Debug, Clone)]
pub struct ConfirmView {
    pub item: usize,
    pub option: WorkOption,
    /// For an option that commits: the messages it offers (the drafted one,
    /// the placeholder, a blank for the person's own). Empty for every other
    /// option. Editing changes the text of the highlighted one in place.
    pub messages: Vec<MessageChoice>,
    /// Which message is highlighted: the one a yes commits with.
    pub chosen: usize,
    /// What a hand-back asks the agent; the person can edit it. Empty for
    /// every other option.
    pub request: String,
    pub editing: bool,
    top: Cell<usize>,
}

impl ConfirmView {
    /// The message a yes commits with (empty for an option that does not
    /// commit, or when the person has not typed their own yet).
    pub fn message(&self) -> &str {
        self.messages
            .get(self.chosen)
            .map_or("", |m| m.message.as_str())
    }

    /// The text the keys edit: the highlighted message, or for a hand-back the
    /// request the agent is asked.
    fn text_mut(&mut self) -> Option<&mut String> {
        if self.option.kind == OptionKind::HandBack {
            Some(&mut self.request)
        } else {
            self.messages.get_mut(self.chosen).map(|m| &mut m.message)
        }
    }
}

/// One row of the clear-all confirmation: an item with its recommended
/// option, and why it will not be run in bulk when it will not.
#[derive(Debug, Clone)]
pub struct ClearEntry {
    pub item: usize,
    pub address: String,
    pub option: WorkOption,
    pub message: String,
    pub blocker: Option<&'static str>,
}

/// The clear-all confirmation.
#[derive(Debug, Clone)]
pub struct ClearAllView {
    pub entries: Vec<ClearEntry>,
    /// The entry whose message the keys act on: the first one that will
    /// commit. `None` when nothing in the list commits.
    pub selected: Option<usize>,
    /// The selected entry's message is being typed.
    pub editing: bool,
    top: Cell<usize>,
}

impl ClearAllView {
    /// The entries whose message can be edited: they will run and they commit.
    fn editable(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.blocker.is_none() && exec::needs_message(&e.option))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Steps in flight: one slot per item, filled as each finishes.
#[derive(Debug, Clone)]
pub struct RunningView {
    pub slots: Vec<(String, String, Option<ItemResult>)>,
    /// What is being done, for the heading (`Save: commit and push`, `Clear all`).
    pub what: String,
}

/// What a run came to.
#[derive(Debug, Clone)]
pub struct DoneView {
    pub what: String,
    pub results: Vec<ItemResult>,
    top: Cell<usize>,
}

#[derive(Debug, Clone)]
pub enum View {
    List,
    Changes(ChangesView),
    Diff(DiffView),
    Options(OptionsView),
    Confirm(ConfirmView),
    ClearAll(ClearAllView),
    Running(RunningView),
    Done(DoneView),
}

// ── The state ────────────────────────────────────────────────────────────────

/// Everything the screen shows and which view is open.
#[derive(Debug, Clone)]
pub struct State {
    pub loaded: Loaded,
    /// Which row of the list (behind first, then only-here) the cursor is on.
    pub cursor: usize,
    top: Cell<usize>,
    /// The open views, the list at the bottom. Never empty.
    stack: Vec<View>,
    /// A line said under the content: why a key did nothing, what was left.
    pub notice: Option<String>,
    /// Unix seconds, for ages.
    pub now: i64,
    /// Advances while steps run, for the working indicator.
    pub spinner: usize,
    /// Where a hand-back opens: the terminal the person is in, found by the
    /// loop from the environment (a made-up one in tests).
    pub opens_in: Launcher,
}

/// Rows moved by Page Up and Page Down.
const PAGE: usize = 8;

/// The narrowest frame drawn. The look's own rules and bands never go below 40
/// columns, and a frame's inside is 4 narrower than the frame, so a frame of
/// 44 is the least that holds them. (A terminal this narrow is rare: the look
/// is never narrower than 60 in practice.)
const MIN_WIDTH: usize = 44;

/// The frame's width: the look's, never below [`MIN_WIDTH`].
pub fn frame_width() -> usize {
    look::get().width.max(MIN_WIDTH)
}

impl State {
    pub fn new(loaded: Loaded, now: i64) -> Self {
        State {
            loaded,
            cursor: 0,
            top: Cell::new(0),
            stack: vec![View::List],
            notice: None,
            now,
            spinner: 0,
            opens_in: Launcher::Other,
        }
    }

    /// A hand-back was carried out: back to the list, with `said` (what was
    /// opened or copied, and why) under it.
    pub fn handed_back(&mut self, said: String) {
        self.go_to_list();
        self.notice = Some(said);
    }

    /// The view on top.
    pub fn view(&self) -> &View {
        self.stack.last().unwrap_or(&View::List)
    }

    fn view_mut(&mut self) -> &mut View {
        if self.stack.is_empty() {
            self.stack.push(View::List);
        }
        let last = self.stack.len() - 1;
        &mut self.stack[last]
    }

    /// Go back one view (never past the list).
    fn pop(&mut self) {
        if self.stack.len() > 1 {
            self.stack.pop();
        }
    }

    /// Back to the list, whatever is open.
    fn go_to_list(&mut self) {
        self.stack.truncate(1);
    }

    /// Whether steps are running (the loop polls faster, and ignores keys but
    /// Ctrl-C).
    pub fn running(&self) -> bool {
        matches!(self.view(), View::Running(_))
    }

    /// The item at list position `index`.
    fn item(&self, index: usize) -> Option<&Leftover> {
        self.loaded.leftovers.get(index)
    }

    /// Replace what was found (after a rescan): keeps the cursor in range and
    /// goes back to the list.
    pub fn reload(&mut self, loaded: Loaded, now: i64) {
        self.loaded = loaded;
        self.now = now;
        self.cursor = self
            .cursor
            .min(self.loaded.leftovers.len().saturating_sub(1));
        self.top.set(0);
        self.go_to_list();
    }

    // ── Moving ──

    fn step(cursor: &mut usize, len: usize, key: Key) {
        let last = len.saturating_sub(1);
        *cursor = match key {
            Key::Up | Key::Char('k') => cursor.saturating_sub(1),
            Key::Down | Key::Char('j') => (*cursor + 1).min(last),
            Key::PageUp => cursor.saturating_sub(PAGE),
            Key::PageDown => (*cursor + PAGE).min(last),
            Key::Home => 0,
            Key::End => last,
            _ => *cursor,
        };
    }

    /// Scroll `top` for a view with no cursor (a diff, a long confirmation).
    fn scroll(top: &Cell<usize>, key: Key) {
        let at = top.get();
        top.set(match key {
            Key::Up | Key::Char('k') => at.saturating_sub(1),
            // The renderer clamps to the end.
            Key::Down | Key::Char('j') => at + 1,
            Key::PageUp => at.saturating_sub(PAGE),
            Key::PageDown | Key::Char(' ') => at + PAGE,
            Key::Home => 0,
            Key::End => usize::MAX / 2,
            _ => at,
        });
    }

    fn is_move(key: Key) -> bool {
        matches!(
            key,
            Key::Up
                | Key::Down
                | Key::PageUp
                | Key::PageDown
                | Key::Home
                | Key::End
                | Key::Char('j')
                | Key::Char('k')
        )
    }

    // ── Keys ──

    /// Handle one key; the answer is what the loop must do next.
    pub fn key(&mut self, key: Key) -> Effect {
        // A said line lasts until the next key.
        self.notice = None;
        if key == Key::Interrupt {
            return Effect::Exit(Exit::Quit);
        }
        match self.view() {
            View::List => self.key_list(key),
            View::Changes(_) => self.key_changes(key),
            View::Diff(_) => self.key_diff(key),
            View::Options(_) => self.key_options(key),
            View::Confirm(_) => self.key_confirm(key),
            View::ClearAll(_) => self.key_clear_all(key),
            // Steps are running: nothing here can stop them half way.
            View::Running(_) => Effect::None,
            View::Done(_) => {
                if matches!(
                    key,
                    Key::Up
                        | Key::Down
                        | Key::PageUp
                        | Key::PageDown
                        | Key::Home
                        | Key::End
                        | Key::Char('j' | 'k' | ' ')
                ) {
                    if let View::Done(done) = self.view_mut() {
                        Self::scroll(&done.top, key);
                    }
                    Effect::None
                } else {
                    // Anything else is "continue": look again at everything.
                    Effect::Rescan
                }
            }
        }
    }

    fn key_list(&mut self, key: Key) -> Effect {
        let len = self.loaded.leftovers.len();
        match key {
            _ if Self::is_move(key) => {
                Self::step(&mut self.cursor, len, key);
                Effect::None
            }
            Key::Enter if len > 0 => Effect::LoadChanges(self.cursor),
            Key::Char('c') if len > 0 => {
                self.stack.push(View::Options(OptionsView {
                    item: self.cursor,
                    cursor: 0,
                    top: Cell::new(0),
                }));
                Effect::None
            }
            Key::Char('a') => {
                self.open_clear_all();
                Effect::None
            }
            Key::Char('d') => Effect::Exit(Exit::Dashboard),
            Key::Char('q') | Key::Esc => Effect::Exit(Exit::Quit),
            _ => Effect::None,
        }
    }

    /// "Clear all": the recommended option of every item left behind by agents
    /// (not the ones only on this laptop: those are looked at, not swept up).
    fn open_clear_all(&mut self) {
        let entries: Vec<ClearEntry> = self
            .loaded
            .leftovers
            .behind
            .iter()
            .enumerate()
            .filter_map(|(item, l)| {
                let option = l.recommended()?.clone();
                // Each item commits with its own drafted message (the first
                // choice), listed in this one confirmation; empty for an item
                // that commits nothing.
                let message = l
                    .report
                    .message_choices(&option)
                    .into_iter()
                    .next()
                    .map_or_else(String::new, |m| m.message);
                Some(ClearEntry {
                    item,
                    address: l.report.target.clone(),
                    blocker: exec::bulk_blocker(&option),
                    message,
                    option,
                })
            })
            .collect();
        if entries.is_empty() {
            self.notice = Some("nothing left behind by agents to clear".to_string());
            return;
        }
        let mut view = ClearAllView {
            entries,
            selected: None,
            editing: false,
            top: Cell::new(0),
        };
        view.selected = view.editable().first().copied();
        self.stack.push(View::ClearAll(view));
    }

    fn key_changes(&mut self, key: Key) -> Effect {
        let item = match self.view() {
            View::Changes(v) => v.item,
            _ => return Effect::None,
        };
        match key {
            _ if Self::is_move(key) => {
                if let View::Changes(v) = self.view_mut() {
                    let len = v.rows();
                    Self::step(&mut v.cursor, len, key);
                }
                Effect::None
            }
            Key::Enter => {
                let file = match self.view() {
                    View::Changes(v) => v.file().cloned(),
                    _ => None,
                };
                match file {
                    Some(file) => Effect::LoadDiff { item, file },
                    None => {
                        self.notice = Some("put the cursor on a file to see its diff".to_string());
                        Effect::None
                    }
                }
            }
            Key::Char('c') => {
                self.stack.push(View::Options(OptionsView {
                    item,
                    cursor: 0,
                    top: Cell::new(0),
                }));
                Effect::None
            }
            Key::Esc | Key::Backspace | Key::Char('q') => {
                self.pop();
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn key_diff(&mut self, key: Key) -> Effect {
        match key {
            Key::Esc | Key::Backspace | Key::Char('q') => self.pop(),
            _ => {
                if let View::Diff(v) = self.view_mut() {
                    Self::scroll(&v.top, key);
                }
            }
        }
        Effect::None
    }

    fn key_options(&mut self, key: Key) -> Effect {
        let item = match self.view() {
            View::Options(v) => v.item,
            _ => return Effect::None,
        };
        let options: Vec<WorkOption> = self
            .item(item)
            .map(|l| l.report.options.clone())
            .unwrap_or_default();
        match key {
            _ if Self::is_move(key) => {
                if let View::Options(v) = self.view_mut() {
                    Self::step(&mut v.cursor, options.len(), key);
                }
                Effect::None
            }
            // A digit moves to that option: it asks nothing and runs nothing.
            Key::Char(c @ '1'..='9') => {
                if let View::Options(v) = self.view_mut() {
                    let n = c as usize - '1' as usize;
                    if n < options.len() {
                        v.cursor = n;
                    }
                }
                Effect::None
            }
            Key::Enter => {
                let cursor = match self.view() {
                    View::Options(v) => v.cursor,
                    _ => 0,
                };
                if let (Some(option), Some(l)) = (options.get(cursor), self.item(item)) {
                    // The drafted message first: it is the default.
                    let messages = l.report.message_choices(option);
                    self.stack.push(View::Confirm(ConfirmView {
                        item,
                        request: option.request.clone().unwrap_or_default(),
                        option: option.clone(),
                        messages,
                        chosen: 0,
                        editing: false,
                        top: Cell::new(0),
                    }));
                }
                Effect::None
            }
            Key::Esc | Key::Backspace | Key::Char('q') => {
                self.pop();
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn key_confirm(&mut self, key: Key) -> Effect {
        let (item, option, request, editing, message) = match self.view() {
            View::Confirm(v) => (
                v.item,
                v.option.clone(),
                v.request.clone(),
                v.editing,
                v.message().to_string(),
            ),
            _ => return Effect::None,
        };
        let hand_back = option.kind == OptionKind::HandBack;
        // An option that commits offers its message as a choice.
        let commits = exec::needs_message(&option);
        if editing {
            if let View::Confirm(v) = self.view_mut() {
                // The highlighted message, or for a hand-back the request:
                // one line either way (a control character is not typed in).
                match key {
                    Key::Enter | Key::Esc => v.editing = false,
                    Key::Backspace => {
                        if let Some(text) = v.text_mut() {
                            text.pop();
                        }
                    }
                    Key::Char(c) if !c.is_control() => {
                        if let Some(text) = v.text_mut() {
                            text.push(c);
                        }
                    }
                    _ => {}
                }
            }
            return Effect::None;
        }
        let runs = exec::runs_here(&option);
        match key {
            // Up and down pick among the messages (a digit jumps to one)...
            Key::Up | Key::Down | Key::Char('j' | 'k') if commits => {
                if let View::Confirm(v) = self.view_mut() {
                    let last = v.messages.len().saturating_sub(1);
                    v.chosen = match key {
                        Key::Up | Key::Char('k') => v.chosen.saturating_sub(1),
                        _ => (v.chosen + 1).min(last),
                    };
                }
                Effect::None
            }
            Key::Char(c @ '1'..='9') if commits => {
                if let View::Confirm(v) = self.view_mut() {
                    let n = c as usize - '1' as usize;
                    if n < v.messages.len() {
                        v.chosen = n;
                    }
                }
                Effect::None
            }
            // ...and a confirmation longer than the screen scrolls.
            Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::Home
            | Key::End
            | Key::Char('j' | 'k' | ' ') => {
                if let View::Confirm(v) = self.view_mut() {
                    Self::scroll(&v.top, key);
                }
                Effect::None
            }
            Key::Char('n') | Key::Esc | Key::Backspace => {
                self.pop();
                Effect::None
            }
            // `e` edits the highlighted message (a hand-back's request, for a
            // hand-back). Enter on "Write my own" starts typing too.
            Key::Char('e') if commits || hand_back => {
                if let View::Confirm(v) = self.view_mut() {
                    v.editing = true;
                }
                Effect::None
            }
            Key::Enter if commits => {
                if let View::Confirm(v) = self.view_mut()
                    && v.messages
                        .get(v.chosen)
                        .is_some_and(|m| m.kind == MessageKind::Own)
                {
                    v.editing = true;
                }
                Effect::None
            }
            Key::Enter if hand_back => {
                let Some(l) = self.item(item) else {
                    return Effect::None;
                };
                // The plan is worked out again from what is on screen, so
                // what opens is what was shown: a request edited to nothing,
                // or a conversation that cannot be reopened, says why here.
                match hand::plan_for(&l.report, Some(&request)) {
                    Ok(plan) => Effect::HandBack {
                        item,
                        request: plan.request,
                    },
                    Err(why) => {
                        self.notice = Some(why);
                        Effect::None
                    }
                }
            }
            Key::Char('y') if runs => {
                if commits && message.trim().is_empty() {
                    // Nothing typed yet (their own message, or one edited
                    // away): open the editor rather than run without one.
                    if let View::Confirm(v) = self.view_mut() {
                        v.editing = true;
                    }
                    self.notice =
                        Some("a commit needs a message: type one, then press enter".to_string());
                    return Effect::None;
                }
                let Some(l) = self.item(item) else {
                    return Effect::None;
                };
                let address = l.report.target.clone();
                let label = option.label.clone();
                let job = Job::new(0, l, &option, message.trim());
                self.stack.push(View::Running(RunningView {
                    slots: vec![(address, label.clone(), None)],
                    what: label,
                }));
                Effect::Run(vec![job])
            }
            // Looking first is what the changes view is for.
            Key::Char('y') if option.kind == OptionKind::Open => {
                self.pop();
                Effect::LoadChanges(item)
            }
            Key::Char('y') if option.kind == OptionKind::Wait => {
                self.go_to_list();
                self.notice = Some("left alone for now: nothing was changed".to_string());
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn key_clear_all(&mut self, key: Key) -> Effect {
        let (entries, selected, editing) = match self.view() {
            View::ClearAll(v) => (v.entries.clone(), v.selected, v.editing),
            _ => return Effect::None,
        };
        if editing {
            if let View::ClearAll(v) = self.view_mut() {
                match key {
                    Key::Enter | Key::Esc => v.editing = false,
                    Key::Backspace => {
                        if let Some(entry) = selected.and_then(|i| v.entries.get_mut(i)) {
                            entry.message.pop();
                        }
                    }
                    Key::Char(c) if !c.is_control() => {
                        if let Some(entry) = selected.and_then(|i| v.entries.get_mut(i)) {
                            entry.message.push(c);
                        }
                    }
                    _ => {}
                }
            }
            return Effect::None;
        }
        let any = entries.iter().any(|e| e.blocker.is_none());
        match key {
            Key::Char('n') | Key::Esc | Key::Backspace | Key::Char('q') => {
                self.pop();
                Effect::None
            }
            // `e` edits the message of the selected item, up and down pick
            // which (only items that commit have one).
            Key::Char('e') => {
                match selected {
                    Some(_) => {
                        if let View::ClearAll(v) = self.view_mut() {
                            v.editing = true;
                        }
                    }
                    None => {
                        self.notice = Some(
                            "nothing here commits, so there is no message to edit".to_string(),
                        );
                    }
                }
                Effect::None
            }
            Key::Up | Key::Down | Key::Char('j' | 'k') if selected.is_some() => {
                if let View::ClearAll(v) = self.view_mut() {
                    let editable = v.editable();
                    let at = v
                        .selected
                        .and_then(|sel| editable.iter().position(|&i| i == sel))
                        .unwrap_or(0);
                    let to = match key {
                        Key::Up | Key::Char('k') => at.saturating_sub(1),
                        _ => (at + 1).min(editable.len().saturating_sub(1)),
                    };
                    v.selected = editable.get(to).copied().or(v.selected);
                }
                Effect::None
            }
            Key::Char('y') if any => {
                // A commit with no message does not run: select the item and
                // say which, rather than run the rest and leave it out.
                if let Some(blank) = entries.iter().position(|e| {
                    e.blocker.is_none()
                        && exec::needs_message(&e.option)
                        && e.message.trim().is_empty()
                }) {
                    if let View::ClearAll(v) = self.view_mut() {
                        v.selected = Some(blank);
                        v.editing = true;
                    }
                    self.notice = Some(format!(
                        "{} needs a commit message: type one, then press enter",
                        entries[blank].address
                    ));
                    return Effect::None;
                }
                // One slot per entry. The ones not run in bulk are answered
                // now (skipped, with why); the rest go to the pool.
                let mut slots = Vec::new();
                let mut jobs = Vec::new();
                for (index, entry) in entries.iter().enumerate() {
                    match (entry.blocker, self.item(entry.item)) {
                        (Some(reason), _) => slots.push((
                            entry.address.clone(),
                            entry.option.label.clone(),
                            Some(ItemResult::skipped(
                                &entry.address,
                                &entry.option.label,
                                entry.option.kind.as_str(),
                                reason,
                            )),
                        )),
                        (None, Some(l)) => {
                            jobs.push(Job::new(index, l, &entry.option, entry.message.trim()));
                            slots.push((entry.address.clone(), entry.option.label.clone(), None));
                        }
                        (None, None) => slots.push((
                            entry.address.clone(),
                            entry.option.label.clone(),
                            Some(ItemResult::skipped(
                                &entry.address,
                                &entry.option.label,
                                entry.option.kind.as_str(),
                                "it is no longer on the list",
                            )),
                        )),
                    }
                }
                self.stack.push(View::Running(RunningView {
                    slots,
                    what: "Clear all".to_string(),
                }));
                Effect::Run(jobs)
            }
            Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::Home
            | Key::End
            | Key::Char('j' | 'k' | ' ') => {
                if let View::ClearAll(v) = self.view_mut() {
                    Self::scroll(&v.top, key);
                }
                Effect::None
            }
            _ => Effect::None,
        }
    }

    // ── What the loop reports back ──

    /// The changes of the item at list position `item`, read by the loop.
    pub fn show_changes(&mut self, item: usize, data: CheckoutChanges) {
        // Opened from a confirmation's "look at it": replace nothing, add.
        if let View::Changes(v) = self.view()
            && v.item == item
        {
            self.pop();
        }
        self.stack.push(View::Changes(ChangesView::new(item, data)));
    }

    /// One file's diff, read by the loop.
    pub fn show_diff(&mut self, item: usize, file: FileChange, patch: &str, truncated: bool) {
        // Tabs become spaces BEFORE `safe`: `safe` drops every control
        // character, a tab included, so a tab-indented line (Go, C, a Makefile)
        // would otherwise lose its indentation and misreport its structure.
        let lines = patch
            .lines()
            .map(|line| safe(&line.replace('\t', "    ")))
            .collect();
        self.stack.push(View::Diff(DiffView {
            item,
            file,
            lines,
            truncated,
            top: Cell::new(0),
        }));
    }

    /// One finished item. When the last one arrives the run is over and the
    /// result is shown.
    pub fn record(&mut self, index: usize, result: ItemResult) {
        let done = {
            let View::Running(run) = self.view_mut() else {
                return;
            };
            if let Some(slot) = run.slots.get_mut(index) {
                slot.2 = Some(result);
            }
            run.slots.iter().all(|s| s.2.is_some())
        };
        if done && let Some(View::Running(run)) = self.stack.pop() {
            let results = run.slots.into_iter().filter_map(|s| s.2).collect();
            self.stack.push(View::Done(DoneView {
                what: run.what,
                results,
                top: Cell::new(0),
            }));
        }
    }

    /// A run with nothing to wait for (every item was answered already).
    pub fn finish_if_done(&mut self) {
        let all = match self.view() {
            View::Running(run) => run.slots.iter().all(|s| s.2.is_some()),
            _ => false,
        };
        if all && let Some(View::Running(run)) = self.stack.pop() {
            let results = run.slots.into_iter().filter_map(|s| s.2).collect();
            self.stack.push(View::Done(DoneView {
                what: run.what,
                results,
                top: Cell::new(0),
            }));
        }
    }

    // ── The mouse ──

    /// A click on the content row whose hit is `row` (a list row, an option, a
    /// changes row): the cursor goes there, and a second click on the row the
    /// cursor is already on is Enter.
    pub fn click_row(&mut self, row: usize) -> Effect {
        let same = match self.view_mut() {
            View::List => {
                let same = self.cursor == row;
                self.cursor = row.min(self.loaded.leftovers.len().saturating_sub(1));
                same
            }
            View::Changes(v) => {
                let same = v.cursor == row;
                v.cursor = row.min(v.rows().saturating_sub(1));
                same
            }
            View::Options(v) => {
                let same = v.cursor == row;
                v.cursor = row;
                same
            }
            // A click on one of the messages highlights it; it never commits.
            View::Confirm(v) if !v.messages.is_empty() && !v.editing => {
                if row < v.messages.len() {
                    v.chosen = row;
                }
                return Effect::None;
            }
            View::ClearAll(v) if !v.editing => {
                if v.editable().contains(&row) {
                    v.selected = Some(row);
                }
                return Effect::None;
            }
            _ => return Effect::None,
        };
        if same {
            self.key(Key::Enter)
        } else {
            Effect::None
        }
    }

    /// A click on the band's `index`th button: what that key does.
    pub fn click_band(&mut self, index: usize) -> Effect {
        let keys = self.keys();
        match keys.get(index).and_then(|(key, _)| key_named(key)) {
            Some(key) => self.key(key),
            None => Effect::None,
        }
    }

    // ── Drawing ──

    /// The keys on the band for the view that is open.
    pub fn keys(&self) -> Vec<(&'static str, &'static str)> {
        match self.view() {
            View::List => {
                let l = &self.loaded.leftovers;
                if l.is_empty() {
                    vec![("d", "dashboard"), ("q", "quit")]
                } else if l.behind.is_empty() {
                    vec![
                        ("enter", "see changes"),
                        ("c", "options"),
                        ("d", "dashboard"),
                        ("q", "quit"),
                    ]
                } else {
                    vec![
                        ("enter", "see changes"),
                        ("c", "options"),
                        ("a", "clear all"),
                        ("d", "dashboard"),
                        ("q", "quit"),
                    ]
                }
            }
            View::Changes(_) => vec![("enter", "show diff"), ("c", "options"), ("esc", "back")],
            View::Diff(_) => vec![("esc", "back")],
            View::Options(_) => vec![("enter", "choose"), ("esc", "back")],
            View::Confirm(v) if v.editing => vec![("enter", "done")],
            View::ClearAll(v) if v.editing => vec![("enter", "done")],
            View::Confirm(v) if v.option.kind == OptionKind::HandBack => {
                // Enter opens where it can, and copies where it cannot: the
                // button says which.
                let go = match self.opens_in.way() {
                    crate::launcher::Way::Opens(_) => "open",
                    crate::launcher::Way::Copies(_) => "copy it",
                };
                vec![("enter", go), ("e", "edit the request"), ("esc", "back")]
            }
            View::Confirm(v) => {
                if exec::runs_here(&v.option) {
                    if exec::needs_message(&v.option) {
                        vec![("y", "yes, run it"), ("e", "edit message"), ("n", "no")]
                    } else {
                        vec![("y", "yes, run it"), ("n", "no")]
                    }
                } else {
                    match v.option.kind {
                        OptionKind::Open => vec![("y", "look at it"), ("n", "back")],
                        OptionKind::Wait => vec![("y", "leave it"), ("n", "back")],
                        _ => vec![("esc", "back")],
                    }
                }
            }
            View::ClearAll(v) => {
                if v.entries.iter().any(|e| e.blocker.is_none()) {
                    if v.selected.is_some() {
                        vec![("y", "yes, clear all"), ("e", "edit message"), ("n", "no")]
                    } else {
                        vec![("y", "yes, clear all"), ("n", "no")]
                    }
                } else {
                    vec![("esc", "back")]
                }
            }
            View::Running(_) => Vec::new(),
            View::Done(_) => vec![("enter", "continue")],
        }
    }

    /// The said line under the page, as the rows it takes. Most are one short
    /// row; a hand-back that could not give the runner its request says it in
    /// full, which is longer, so it wraps to a few rows rather than being cut
    /// where the person could no longer read what to say. Past `most` rows
    /// (at most [`NOTICE_ROWS`], and always leaving the page two rows) the last
    /// is cut with an ellipsis.
    fn notice_lines(&self, inner: usize, height: usize) -> Vec<String> {
        let Some(said) = self.notice.as_deref() else {
            return Vec::new();
        };
        let most = NOTICE_ROWS.min(height.saturating_sub(3)).max(1);
        // Two spaces of margin on each side.
        let room = inner.saturating_sub(4).max(10);
        let mut lines = wrap(&safe(said), room);
        if lines.len() > most {
            lines.truncate(most);
            if let Some(last) = lines.last_mut() {
                *last = clip(&format!("{last} \u{2026}"), room, '\u{2026}');
            }
        }
        lines
    }

    /// The whole screen as lines, for a terminal `term_rows` tall: the frame's
    /// body, and the band with the frame's foot under it. `lit` picks the
    /// band's bright or deep colour (it pulses while the screen waits).
    pub fn render(&self, term_rows: usize, lit: bool) -> Screen {
        let width = frame_width();
        let inner = width.saturating_sub(2 * FRAME_INSET);
        // The frame is always one height, so moving between views does not
        // make it jump: the terminal's rows less the frame, the title bar and
        // the band (9), within what reads well.
        let height = term_rows.saturating_sub(9).clamp(6, 24);

        // The said line under the page, wrapped (see `notice_lines`). Rows
        // beyond the first come out of the page's room, so the frame keeps one
        // height whatever is said.
        let notice_lines = self.notice_lines(inner, height);
        let room = height
            .saturating_sub(2 + notice_lines.len().saturating_sub(1))
            .max(1);

        let page = self.page(inner, room);
        let mut body = frame_open("cohors", width);
        let mut hits: Vec<Option<usize>> = vec![None, None];

        let (glyph, name) = (if look::get().ascii { "#" } else { "\u{25a4}" }, page.name);
        let bar = title_bar(
            &format!("  {glyph} {name}"),
            &format!("{}  ", page.right),
            "70;44;66",
            "224;154;212",
            inner,
            true,
        );
        body.extend(frame_lines(bar.trim_end_matches('\n'), width));
        hits.push(None);

        let scratch = Cell::new(0);
        let shown = window(&page.rows, room, page.top.unwrap_or(&scratch));
        let mut painted = 0;
        for row in shown {
            let bg = if row.cursor { PLUM } else { PANEL };
            body.push(frame_side(
                &on_panel(&clip_visible(&row.text, inner), bg, inner),
                width,
            ));
            hits.push(row.hit);
            painted += 1;
        }
        // Rows above or below the window are said, so a menu longer than the
        // terminal never hides a choice without a word.
        let start = page.top.map_or(0, |t| t.get());
        let below = page.rows.len().saturating_sub(start + shown.len());
        let footer = if page.footer.is_empty() && (start > 0 || below > 0) {
            scroll_hint(start, below)
        } else {
            page.footer.clone()
        };
        let blank = || frame_side(&on_panel("", PANEL, inner), width);
        while painted < room {
            body.push(blank());
            hits.push(None);
            painted += 1;
        }
        // The said lines (one blank row when nothing is said), then the footer
        // of the page.
        if notice_lines.is_empty() {
            body.push(blank());
            hits.push(None);
        }
        for line in &notice_lines {
            body.push(frame_side(
                &on_panel(
                    &clip_visible(&amber(&format!("  {line}")), inner),
                    PANEL,
                    inner,
                ),
                width,
            ));
            hits.push(None);
        }
        body.push(frame_side(
            &on_panel(&clip_visible(&footer, inner), PANEL, inner),
            width,
        ));
        hits.push(None);
        body.push(frame_side("", width));
        hits.push(None);

        // The band at the inside width, as the picker draws its own.
        let keys = self.keys();
        let band = {
            let _narrow = look::narrow_to(inner);
            let label = if self.running() {
                "Working\u{2026}"
            } else {
                ""
            };
            match look::action_band(label, &keys, lit) {
                Some(band) => band,
                // Buttons that do not fit the width: the keys as words, in
                // as many lines as they need (the look's own bar is one line
                // and would run past a narrow frame).
                None => flow_band(&keys, inner),
            }
        };
        Screen {
            body,
            band: frame_band(&band, width),
            keys,
            hits,
        }
    }
}

/// What [`State::render`] drew.
#[derive(Debug, Clone)]
pub struct Screen {
    /// The frame from its top edge to the row above the band.
    pub body: Vec<String>,
    /// The band, then an empty row and the frame's bottom edge.
    pub band: String,
    /// The band's buttons, in order (a click's index into them).
    pub keys: Vec<(&'static str, &'static str)>,
    /// For each body row, the row it stands for (a list row, an option, a
    /// changes row), so a click can say which.
    pub hits: Vec<Option<usize>>,
}

impl Screen {
    /// Every line of the screen as plain text (no colour), the band included:
    /// what a person sees, for tests.
    #[cfg(test)]
    pub fn text(&self) -> String {
        let mut out: Vec<String> = self
            .body
            .iter()
            .map(|l| crate::commands::strip_ansi(l))
            .collect();
        out.extend(self.band.lines().map(crate::commands::strip_ansi));
        out.join("\n")
    }
}

/// The band's keys as plain words under a rule, flowed onto as many lines as
/// the width needs, for a width the outlined buttons do not fit.
fn flow_band(keys: &[(&str, &str)], inner: usize) -> String {
    let room = inner.saturating_sub(2);
    let mut lines: Vec<String> = Vec::new();
    let (mut line, mut used) = (String::new(), 0usize);
    for (key, what) in keys {
        let chunk = format!("{} {}", pink(key), faint(what));
        let width = key.chars().count() + 1 + what.chars().count();
        if used > 0 && used + 3 + width > room {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        if used > 0 {
            line.push_str("   ");
            used += 3;
        }
        line.push_str(&chunk);
        used += width;
    }
    if used > 0 {
        lines.push(line);
    }
    let rule = faint(&"\u{2500}".repeat(room));
    let mut out = format!("  {rule}\n");
    for line in lines {
        out.push_str(&format!("  {}\n", clip_visible(&line, room)));
    }
    out
}

/// The key a band button is named by.
pub fn key_named(name: &str) -> Option<Key> {
    match name {
        "enter" => Some(Key::Enter),
        "esc" => Some(Key::Esc),
        n if n.chars().count() == 1 => n.chars().next().map(Key::Char),
        _ => None,
    }
}

// ── Pages: what each view puts in the frame ──────────────────────────────────

/// One content row: styled text (clipped to the frame when drawn), what a
/// click on it means, and whether the cursor is on it.
struct Row {
    text: String,
    hit: Option<usize>,
    cursor: bool,
    /// A heading: it stays with the row under it when the window scrolls up.
    head: bool,
}

impl Row {
    fn text(text: impl Into<String>) -> Self {
        Row {
            text: text.into(),
            hit: None,
            cursor: false,
            head: false,
        }
    }

    fn head(text: impl Into<String>) -> Self {
        Row {
            head: true,
            ..Row::text(text)
        }
    }

    fn blank() -> Self {
        Row::text("")
    }

    fn item(text: impl Into<String>, hit: usize, cursor: bool) -> Self {
        Row {
            hit: Some(hit),
            cursor,
            ..Row::text(text)
        }
    }
}

/// A view's content, ready to be framed.
struct Page<'a> {
    /// The title bar's left words, and its right ones.
    name: &'static str,
    right: String,
    rows: Vec<Row>,
    /// The line under the content (where it looked; where in a long list).
    footer: String,
    /// Where the window starts, kept by the view so it holds still between
    /// draws; `None` for a page that never scrolls.
    top: Option<&'a Cell<usize>>,
}

/// The rows that fit in `height`, scrolled so the cursor row (if any) shows.
/// `top` is the window's start, kept between draws so it does not jump.
fn window<'a>(rows: &'a [Row], height: usize, top: &Cell<usize>) -> &'a [Row] {
    let height = height.max(1);
    let mut start = top.get().min(rows.len().saturating_sub(height));
    if let Some(first) = rows.iter().position(|r| r.cursor) {
        let last = rows.iter().rposition(|r| r.cursor).unwrap_or(first);
        if first < start {
            start = first;
            // A heading belongs to the row under it.
            while start > 0 && rows[start - 1].head {
                start -= 1;
            }
        }
        if last >= start + height {
            start = (last + 1).saturating_sub(height).min(first);
        }
    }
    top.set(start);
    &rows[start..(start + height).min(rows.len())]
}

/// `line` cut to `width` visible columns, colour codes not counted. Every row
/// goes through this before it is drawn, so a long branch name or a
/// surprising path can never push a row past the frame.
fn clip_visible(line: &str, width: usize) -> String {
    let mut out = String::with_capacity(line.len());
    let mut shown = 0;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Keep the whole escape sequence: it takes no columns.
            out.push(c);
            for n in chars.by_ref() {
                out.push(n);
                if n.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        if shown == width {
            out.push_str("\x1b[0m");
            return out;
        }
        out.push(c);
        shown += 1;
    }
    out
}

fn green(s: &str) -> String {
    sgr(true, "38;2;128;206;148", s)
}

fn red(s: &str) -> String {
    sgr(true, "38;2;230;112;102", s)
}

fn amber(s: &str) -> String {
    sgr(true, "38;2;226;176;92", s)
}

fn faint(s: &str) -> String {
    dim(true, s)
}

fn strong(s: &str) -> String {
    bold(true, s)
}

fn pink(s: &str) -> String {
    brand(true, s)
}

/// The cursor mark of a row.
fn mark(on: bool) -> &'static str {
    match (on, look::get().ascii) {
        (false, _) => " ",
        (true, true) => ">",
        (true, false) => "\u{25b8}",
    }
}

/// Who made it, for a row: `Claude`, `git`; nothing for a repository that is
/// only on this laptop (no agent is claimed for it).
fn maker_of_row(l: &Leftover) -> String {
    match (l.group, l.report.maker) {
        (Group::LeftBehind, Some(maker)) => maker.label().to_string(),
        _ => String::new(),
    }
}

/// The branch a row shows: the branch's name, or the worktree's folder in
/// brackets when it is on no branch.
fn place_of_row(l: &Leftover) -> String {
    match (&l.report.branch, &l.report.worktree) {
        (Some(branch), _) => branch.clone(),
        (None, Some(name)) => format!("({name})"),
        (None, None) => "(no branch)".to_string(),
    }
}

/// How old, as the dashboard writes it: `3h`, `2d`, `now`.
fn age_of(l: &Leftover, now: i64) -> String {
    l.age_secs
        .map(|secs| cohors_core::time::relative(now - secs, now))
        .unwrap_or_default()
}

/// The widths of a list row's columns for a frame `inner` wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cols {
    repo: usize,
    /// 0 drops the column (a narrow terminal).
    branch: usize,
    state: usize,
}

/// A row is: two spaces, the cursor mark and a space, the maker (6) and a
/// space, the repository, the branch, the age (4) and two spaces, the state.
const MAKER_W: usize = 6;
const AGE_W: usize = 4;
const ROW_FIXED: usize = 4 + MAKER_W + 1 + AGE_W + 2;

impl Cols {
    fn for_width(inner: usize, leftovers: &Leftovers) -> Cols {
        let longest = |f: &dyn Fn(&Leftover) -> usize| leftovers.items().map(f).max().unwrap_or(0);
        let want_repo = longest(&|l| safe(&l.report.repo).chars().count()).clamp(4, 18);
        let want_branch = longest(&|l| safe(&place_of_row(l)).chars().count()).clamp(4, 24);
        let want_state = longest(&|l| l.short.chars().count()).clamp(10, 22);
        let avail = inner.saturating_sub(ROW_FIXED);
        // The state gives way only when even the repository would not fit.
        let state = want_state
            .min(avail.saturating_sub(want_repo + 1).max(10))
            .min(avail);
        let rest = avail.saturating_sub(state);
        let (repo, branch) = if rest > want_repo + 1 + want_branch {
            (want_repo, want_branch)
        } else if rest > want_repo + 1 + 6 {
            (want_repo, rest - want_repo - 2)
        } else {
            (rest.saturating_sub(1), 0)
        };
        Cols {
            repo,
            branch,
            state,
        }
    }
}

impl State {
    /// The page the open view puts in the frame.
    fn page(&self, inner: usize, rows_h: usize) -> Page<'_> {
        match self.view() {
            View::List => self.page_list(inner),
            View::Changes(v) => self.page_changes(v, inner),
            View::Diff(v) => self.page_diff(v, inner, rows_h),
            View::Options(v) => self.page_options(v, inner),
            View::Confirm(v) => self.page_confirm(v, inner),
            View::ClearAll(v) => self.page_clear_all(v, inner),
            View::Running(v) => self.page_running(v, inner),
            View::Done(v) => self.page_done(v, inner, rows_h),
        }
    }

    /// The title bar's right words: how many places agents left work in.
    fn places_words(&self) -> String {
        match self.loaded.leftovers.places() {
            0 => "nothing left behind by agents".to_string(),
            n => format!("agents left work in {}", plural(n, "place", "places")),
        }
    }

    /// `Looked in ~/code, ~/work: 41 repos, 212 ms`.
    fn looked_in(&self, inner: usize) -> String {
        let roots = if self.loaded.roots.is_empty() {
            "no folder".to_string()
        } else {
            self.loaded.roots.join(", ")
        };
        let text = format!(
            "Looked in {}: {}, {} ms",
            safe(&roots),
            plural(self.loaded.repos, "repo", "repos"),
            self.loaded.took_ms
        );
        faint(&format!(
            "  {}",
            clip(&text, inner.saturating_sub(2), '\u{2026}')
        ))
    }

    fn page_list(&self, inner: usize) -> Page<'_> {
        let l = &self.loaded.leftovers;
        let mut rows = Vec::new();
        if l.is_empty() {
            rows.push(Row::text(strong("  Nothing left behind.")));
            rows.push(Row::blank());
            for line in wrap(
                "Every agent worktree is saved or already gone, and every repository with commits has a remote.",
                inner.saturating_sub(4),
            ) {
                rows.push(Row::text(faint(&format!("  {line}"))));
            }
        } else {
            let cols = Cols::for_width(inner, l);
            let mut at = 0;
            let mut section = |rows: &mut Vec<Row>, heading: &str, items: &[Leftover]| {
                rows.push(Row::head(format!(
                    "  {}  {}",
                    strong(heading),
                    faint(&items.len().to_string())
                )));
                for item in items {
                    rows.push(Row::item(
                        self.row_text(item, cols, at == self.cursor),
                        at,
                        at == self.cursor,
                    ));
                    at += 1;
                }
            };
            if !l.behind.is_empty() {
                section(&mut rows, "Left behind by agents", &l.behind);
            }
            if !l.here.is_empty() {
                if !l.behind.is_empty() {
                    rows.push(Row::blank());
                }
                section(&mut rows, "Only on this laptop", &l.here);
            }
        }
        Page {
            name: "Leftovers",
            right: self.places_words(),
            rows,
            footer: self.looked_in(inner),
            top: Some(&self.top),
        }
    }

    /// One list row, its columns cut to `cols`.
    fn row_text(&self, l: &Leftover, cols: Cols, on: bool) -> String {
        let maker = cell(&maker_of_row(l), MAKER_W, '\u{2026}');
        let repo = cell(&safe(&l.report.repo), cols.repo, '\u{2026}');
        let branch = if cols.branch > 0 {
            format!(
                "{} ",
                cell(&safe(&place_of_row(l)), cols.branch, '\u{2026}')
            )
        } else {
            String::new()
        };
        let age = cell_right(&age_of(l, self.now), AGE_W, '\u{2026}');
        let state = cell(&l.short, cols.state, '\u{2026}');
        // What is stale is quieter than what holds work.
        let state = if l.is_stale() { faint(&state) } else { state };
        format!(
            "  {} {} {} {}{}  {}",
            pink(mark(on)),
            pink(&maker),
            strong(&repo),
            faint(&branch),
            faint(&age),
            state
        )
    }

    /// The two lines every per-item page opens with: who and where, then what
    /// it holds.
    fn item_head(&self, l: &Leftover) -> Vec<Row> {
        let who = maker_of_row(l);
        let who = if who.is_empty() {
            String::new()
        } else {
            format!("{}  ", pink(&who))
        };
        let age = age_of(l, self.now);
        let age = if age.is_empty() {
            String::new()
        } else {
            faint(&format!("  {age}"))
        };
        vec![
            Row::text(format!(
                "  {who}{}  {}{age}",
                strong(&safe(&l.report.target)),
                faint(&safe(&place_of_row(l)))
            )),
            Row::text(faint(&format!("  {}", safe(&l.report.state)))),
            Row::blank(),
        ]
    }

    fn page_changes<'a>(&'a self, v: &'a ChangesView, inner: usize) -> Page<'a> {
        let Some(l) = self.item(v.item) else {
            return self.empty_page("Changes", inner);
        };
        let mut rows = self.item_head(l);
        let heading = if v.data.no_remote {
            "Commits only on this laptop"
        } else {
            "Commits not pushed"
        };
        rows.push(Row::head(format!(
            "  {}  {}",
            strong(heading),
            faint(&count_or_none(
                v.data.commits.len() + v.data.more_commits as usize
            ))
        )));
        let mut at = 0;
        for c in &v.data.commits {
            let on = at == v.cursor;
            let age = cell_right(
                &cohors_core::time::relative(c.timestamp, self.now),
                AGE_W,
                '\u{2026}',
            );
            let subject = cell(
                &safe(&c.summary),
                inner.saturating_sub(4 + 7 + 2 + AGE_W + 2),
                '\u{2026}',
            );
            rows.push(Row::item(
                format!(
                    "  {} {}  {} {}",
                    pink(mark(on)),
                    faint(&safe(&c.short_id)),
                    subject,
                    faint(&age)
                ),
                at,
                on,
            ));
            at += 1;
        }
        if v.data.more_commits > 0 {
            rows.push(Row::text(faint(&format!(
                "      and {} more",
                v.data.more_commits
            ))));
        }
        rows.push(Row::blank());
        rows.push(Row::head(format!(
            "  {}  {}",
            strong("Files not committed"),
            faint(&count_or_none(
                v.data.files.len() + v.data.more_files as usize
            ))
        )));
        for f in &v.data.files {
            let on = at == v.cursor;
            let counts = file_counts(f);
            let room = inner.saturating_sub(4 + 3 + 2 + 12 + 1);
            let path = clip_start(&safe(&f.path), room, '\u{2026}');
            let pad = " ".repeat(room.saturating_sub(path.chars().count()));
            rows.push(Row::item(
                format!(
                    "  {} {}  {}{pad}  {}",
                    pink(mark(on)),
                    status_letter(f),
                    path,
                    counts
                ),
                at,
                on,
            ));
            at += 1;
        }
        if v.data.more_files > 0 {
            rows.push(Row::text(faint(&format!(
                "      and {} more",
                v.data.more_files
            ))));
        }
        Page {
            name: "Changes",
            right: String::new(),
            rows,
            footer: String::new(),
            top: Some(&v.top),
        }
    }

    fn page_diff<'a>(&'a self, v: &'a DiffView, inner: usize, rows_h: usize) -> Page<'a> {
        let mut rows = vec![
            Row::text(format!(
                "  {}  {}",
                status_letter(&v.file),
                strong(&clip_start(
                    &safe(&v.file.path),
                    inner.saturating_sub(6),
                    '\u{2026}'
                ))
            )),
            Row::text(format!("    {}", file_counts(&v.file).trim_start())),
            Row::blank(),
        ];
        if v.file.hidden {
            rows.push(Row::text(faint(
                "  This file looks like a secret, so its contents are not shown.",
            )));
        } else if v.lines.is_empty() {
            rows.push(Row::text(faint("  No lines to show for this file.")));
        }
        for line in &v.lines {
            // (Tabs were already expanded when the patch was stored.)
            let styled = match line.chars().next() {
                Some('+') if !line.starts_with("+++") => green(line),
                Some('-') if !line.starts_with("---") => red(line),
                Some('@') => pink(line),
                _ => faint(line),
            };
            rows.push(Row::text(format!("  {styled}")));
        }
        if v.truncated {
            rows.push(Row::text(amber("  \u{2026} the diff was cut off here")));
        }
        // Where we are in it, in the footer.
        let total = rows.len();
        let top = v.top.get().min(total.saturating_sub(rows_h.max(1)));
        let to = (top + rows_h.max(1)).min(total);
        let footer = if total > rows_h {
            faint(&format!("  lines {}-{} of {}", top + 1, to, total))
        } else {
            String::new()
        };
        Page {
            name: "Diff",
            right: self
                .item(v.item)
                .map(|l| safe(&l.report.target))
                .unwrap_or_default(),
            rows,
            footer,
            top: Some(&v.top),
        }
    }

    fn page_options<'a>(&'a self, v: &'a OptionsView, inner: usize) -> Page<'a> {
        let Some(l) = self.item(v.item) else {
            return self.empty_page("Options", inner);
        };
        // The head without its spacer row: a menu of five choices, two lines
        // each, then fits a 24-row terminal.
        let mut rows: Vec<Row> = self.item_head(l).into_iter().take(2).collect();
        for (i, option) in l.report.options.iter().enumerate() {
            let on = i == v.cursor;
            let recommended = if option.recommended {
                format!("  {}", pink("recommended"))
            } else {
                String::new()
            };
            let first = format!(
                "  {} {}  {}{recommended}",
                pink(mark(on)),
                faint(&(i + 1).to_string()),
                strong(&safe(&option.label))
            );
            rows.push(Row::item(first, i, on));
            // Its why, under it, as much as fits on two lines.
            let room = inner.saturating_sub(7 + 2);
            let lines = wrap(&safe(&option.why), room);
            for (n, line) in lines.iter().take(2).enumerate() {
                let line = if n == 1 && lines.len() > 2 {
                    clip(&format!("{line} \u{2026}"), room, '\u{2026}')
                } else {
                    line.clone()
                };
                rows.push(Row::item(format!("       {}", faint(&line)), i, on));
            }
        }
        Page {
            name: "Options",
            right: plural(l.report.options.len(), "choice", "choices"),
            rows,
            footer: String::new(),
            top: Some(&v.top),
        }
    }

    /// The commit message as a choice: one row per message, the highlighted
    /// one marked, each shown whole (wrapped, never cut: what is committed is
    /// what is read). A tag says which is which when it fits on the row.
    fn message_rows(&self, v: &ConfirmView, inner: usize) -> Vec<Row> {
        let hint = if v.editing {
            "typing: enter when done"
        } else {
            "up/down or 1-3 choose, e edits the highlighted one"
        };
        let mut rows = vec![Row::text(format!(
            "  {}  {}",
            strong("Commit message"),
            faint(hint)
        ))];
        // "  > 1  " in front of the first line of each message.
        const LEAD: usize = 7;
        let room = inner.saturating_sub(LEAD + 1).max(8);
        for (i, choice) in v.messages.iter().enumerate() {
            let on = i == v.chosen;
            let editing_this = on && v.editing;
            let cursor = if editing_this { "\u{258f}" } else { "" };
            let tag = match choice.kind {
                MessageKind::Drafted => "drafted from the work",
                MessageKind::Wip => "safe placeholder",
                MessageKind::Own => "",
            };
            // Their own message, not typed yet, is a label, not a message.
            let text = if choice.kind == MessageKind::Own && choice.message.is_empty() {
                if editing_this {
                    String::new()
                } else {
                    safe(&choice.label)
                }
            } else {
                safe(&choice.message)
            };
            let shown = format!("{text}{cursor}");
            let lines = wrap(&shown, room);
            let lines = if lines.is_empty() {
                vec![String::new()]
            } else {
                lines
            };
            let last = lines.len() - 1;
            for (n, line) in lines.iter().enumerate() {
                let lead = if n == 0 {
                    format!("  {} {}  ", pink(mark(on)), faint(&(i + 1).to_string()))
                } else {
                    " ".repeat(LEAD)
                };
                let styled = if choice.kind == MessageKind::Own
                    && choice.message.is_empty()
                    && !editing_this
                {
                    faint(line)
                } else if on {
                    strong(line)
                } else {
                    line.clone()
                };
                let mut text = format!("{lead}{styled}");
                // The cursor is part of the text; the tag follows the last
                // line when it fits.
                if n == last
                    && !tag.is_empty()
                    && line.chars().count() + 2 + tag.chars().count() <= room
                {
                    text.push_str(&format!("  {}", faint(tag)));
                }
                rows.push(Row::item(text, i, on));
            }
        }
        rows
    }

    fn page_confirm<'a>(&'a self, v: &'a ConfirmView, inner: usize) -> Page<'a> {
        let Some(l) = self.item(v.item) else {
            return self.empty_page("Confirm", inner);
        };
        let option = &v.option;
        if option.kind == OptionKind::HandBack {
            return self.page_hand_back(v, l, inner);
        }
        // What matters most is in the first rows, so it is on screen before
        // anything is scrolled: the option, what it can change, the message,
        // then the steps. The command, which is the same thing in a form to
        // copy, comes last.
        let who = match maker_of_row(l).as_str() {
            "" => String::new(),
            maker => format!("{maker} \u{b7} "),
        };
        let mut rows = vec![
            Row::text(format!(
                "  {}{}",
                strong(&safe(&option.label)),
                if option.recommended {
                    format!("  {}", pink("recommended"))
                } else {
                    String::new()
                }
            )),
            Row::text(faint(&format!(
                "  {who}{} \u{b7} {}",
                safe(&l.report.target),
                safe(&l.report.state)
            ))),
        ];
        // What it can change comes before anything long, so nothing is a
        // surprise even where the page is scrolled: a save that also deletes
        // a folder says so on the first screen.
        let mut flags = Vec::new();
        if option.writes {
            flags.push("changes the repository");
        }
        if option.touches_remote {
            flags.push("talks to the remote");
        }
        if option.removes_files {
            flags.push("deletes a folder");
        }
        if !flags.is_empty() {
            for line in wrap(
                &format!("It {}.", flags.join(", ")),
                inner.saturating_sub(4),
            ) {
                rows.push(Row::text(amber(&format!("  {line}"))));
            }
        }
        if exec::needs_message(option) {
            rows.push(Row::blank());
            rows.extend(self.message_rows(v, inner));
        }
        rows.push(Row::blank());
        rows.push(Row::head(strong("  What happens, in order")));
        let room = inner.saturating_sub(4 + 17 + 1);
        for (n, step) in option.steps.iter().enumerate() {
            let lines = wrap(&safe(&step.touches), room);
            for (i, line) in lines.iter().enumerate() {
                let lead = if i == 0 {
                    format!(
                        "  {} {}",
                        faint(&format!("{}", n + 1)),
                        pink(&cell(&safe(&step.verb), 15, '\u{2026}'))
                    )
                } else {
                    " ".repeat(2 + 1 + 1 + 15)
                };
                rows.push(Row::text(format!("{lead} {line}")));
            }
            if lines.is_empty() {
                rows.push(Row::text(format!(
                    "  {} {}",
                    faint(&format!("{}", n + 1)),
                    pink(&safe(&step.verb))
                )));
            }
        }
        if !exec::runs_here(option) {
            let note = match option.kind {
                OptionKind::HandBack => "This is not run from here:",
                OptionKind::Open => "Nothing changes: y opens what this has, to look at first.",
                OptionKind::Wait => "Nothing changes: y leaves it alone for now.",
                _ => "This is not run from here:",
            };
            for line in wrap(note, inner.saturating_sub(4)) {
                rows.push(Row::text(faint(&format!("  {line}"))));
            }
        }
        rows.push(Row::blank());
        // The command, whole: wrapped between words, never cut.
        rows.push(Row::text(faint("  Command")));
        for line in wrap(&safe(&option.command), inner.saturating_sub(4)) {
            rows.push(Row::text(format!("    {}", pink(&line))));
        }
        Page {
            name: "Confirm",
            right: l.report.target.clone(),
            rows,
            footer: String::new(),
            top: Some(&v.top),
        }
    }

    /// The confirmation of a hand-back. It runs nothing in this process: it
    /// says where it opens, what it runs and what the agent is asked (which
    /// the person can edit), and the exact command that goes with it.
    fn page_hand_back<'a>(&'a self, v: &'a ConfirmView, l: &Leftover, inner: usize) -> Page<'a> {
        let option = &v.option;
        let who = match maker_of_row(l).as_str() {
            "" => String::new(),
            maker => format!("{maker} \u{b7} "),
        };
        let mut rows = vec![
            Row::text(format!(
                "  {}{}",
                strong(&safe(&option.label)),
                if option.recommended {
                    format!("  {}", pink("recommended"))
                } else {
                    String::new()
                }
            )),
            Row::text(faint(&format!(
                "  {who}{} \u{b7} {}",
                safe(&l.report.target),
                safe(&l.report.state)
            ))),
            Row::blank(),
        ];
        // `Opens in`, `Runs` and `Asks it to`, their text in one column.
        const LABEL: usize = 12;
        let room = inner.saturating_sub(2 + LABEL);
        let labelled =
            |rows: &mut Vec<Row>, label: &str, lines: Vec<String>, style: fn(&str) -> String| {
                for (i, line) in lines.iter().enumerate() {
                    let lead = if i == 0 {
                        faint(&cell(label, LABEL, '\u{2026}'))
                    } else {
                        " ".repeat(LABEL)
                    };
                    rows.push(Row::text(format!("  {lead}{}", style(line))));
                }
            };
        let plain = |s: &str| s.to_string();

        let plan = hand::plan_for(&l.report, Some(&v.request));
        let said = plan.as_ref().ok().map(|p| hand::summary(p, self.opens_in));
        // Where it opens does not depend on the request being any good.
        let opens_in = said
            .as_ref()
            .map(|s| s.opens_in.clone())
            .unwrap_or_else(|| self.opens_in.way().say());
        labelled(&mut rows, "Opens in", wrap(&safe(&opens_in), room), plain);
        if let Some(said) = &said {
            labelled(&mut rows, "Runs", wrap(&safe(&said.runs), room), pink);
            for line in wrap(&format!("in {}", safe(&said.folder)), room) {
                rows.push(Row::text(format!(
                    "  {}{}",
                    " ".repeat(LABEL),
                    faint(&line)
                )));
            }
        }
        // What it is asked, as typed so far: wrapped, with the cursor at its
        // end while it is being edited.
        let cursor = if v.editing { "\u{258f}" } else { "" };
        let asked = format!("{}{cursor}", safe(&v.request));
        let mut lines = wrap(&asked, room);
        if lines.is_empty() {
            lines.push(cursor.to_string());
        }
        labelled(&mut rows, "Asks it to", lines, strong);

        // What to know before saying yes: why it cannot be done, or what the
        // runner cannot do from here.
        match (&plan, &said) {
            (Err(why), _) => {
                rows.push(Row::blank());
                for line in wrap(&format!("Not yet: {}.", safe(why)), inner.saturating_sub(4)) {
                    rows.push(Row::text(amber(&format!("  {line}"))));
                }
            }
            (Ok(_), Some(said)) => {
                if let Some(caveat) = &said.caveat {
                    rows.push(Row::blank());
                    for line in wrap(&safe(caveat), inner.saturating_sub(4)) {
                        rows.push(Row::text(faint(&format!("  {line}"))));
                    }
                }
            }
            _ => {}
        }

        // The command, whole: wrapped between words, never cut. With a plan it
        // is the runner's own command, in its folder, the request in place.
        rows.push(Row::blank());
        rows.push(Row::text(faint("  Command")));
        let command = said
            .as_ref()
            .map(|s| s.command.clone())
            .unwrap_or_else(|| option.command.clone());
        for line in wrap(&safe(&command), inner.saturating_sub(4)) {
            rows.push(Row::text(format!("    {}", pink(&line))));
        }
        Page {
            name: "Confirm",
            right: l.report.target.clone(),
            rows,
            footer: String::new(),
            top: Some(&v.top),
        }
    }

    fn page_clear_all<'a>(&'a self, v: &'a ClearAllView, inner: usize) -> Page<'a> {
        let (will, left): (Vec<&ClearEntry>, Vec<&ClearEntry>) =
            v.entries.iter().partition(|e| e.blocker.is_none());
        // One paragraph says what this is, and the one fact a person agrees
        // to without seeing it listed: the commit message.
        let mut intro = format!(
            "{} of {} run. Each runs its recommended option; a step that does not finish stops the rest of that item.",
            will.len(),
            plural(v.entries.len(), "item", "items")
        );
        if will.iter().any(|e| exec::needs_message(&e.option)) {
            intro.push_str(
                " Each save uses the message drafted for it: up and down pick one, e edits it.",
            );
        }
        let mut rows: Vec<Row> = wrap(&intro, inner.saturating_sub(4))
            .into_iter()
            .map(|line| Row::text(faint(&format!("  {line}"))))
            .collect();
        rows.push(Row::blank());
        let room = inner.saturating_sub(4 + 17 + 1);
        let name = |entry: &ClearEntry| {
            format!(
                "  {}  {}",
                strong(&clip(
                    &safe(&entry.address),
                    inner.saturating_sub(4 + 2 + 24),
                    '\u{2026}'
                )),
                faint(&safe(&entry.option.label))
            )
        };
        if !will.is_empty() {
            rows.push(Row::head(strong("  Will run")));
        }
        for entry in &will {
            let index = v
                .entries
                .iter()
                .position(|e| std::ptr::eq(e, *entry))
                .unwrap_or(0);
            rows.push(Row::text(name(entry)));
            // Every step in full: a folder that is deleted is never left to a
            // guess, and a step cut short would hide what it does.
            for (n, step) in entry.option.steps.iter().enumerate() {
                for (i, line) in wrap(&safe(&step.touches), room).iter().enumerate() {
                    let lead = if i == 0 {
                        format!(
                            "    {} {}",
                            faint(&format!("{}", n + 1)),
                            pink(&cell(&safe(&step.verb), 15, '\u{2026}'))
                        )
                    } else {
                        " ".repeat(4 + 1 + 1 + 15)
                    };
                    rows.push(Row::text(format!("{lead} {line}")));
                }
            }
            // The message this item commits with, whole, under its steps. The
            // selected one has the cursor, so the window follows it.
            if exec::needs_message(&entry.option) {
                let on = v.selected == Some(index);
                let cursor = if on && v.editing { "\u{258f}" } else { "" };
                let room = inner.saturating_sub(4 + 17 + 1);
                let shown = format!("{}{cursor}", safe(&entry.message));
                let lines = wrap(&shown, room);
                let lines = if lines.is_empty() {
                    vec![String::new()]
                } else {
                    lines
                };
                for (i, line) in lines.iter().enumerate() {
                    let lead = if i == 0 {
                        format!(
                            "    {} {}",
                            pink(mark(on)),
                            faint(&cell("message", 15, '\u{2026}'))
                        )
                    } else {
                        " ".repeat(4 + 1 + 1 + 15)
                    };
                    let line = if on { strong(line) } else { line.clone() };
                    rows.push(Row::item(format!("{lead} {line}"), index, on));
                }
            }
        }
        if !left.is_empty() {
            if !will.is_empty() {
                rows.push(Row::blank());
            }
            rows.push(Row::head(strong("  Left for you")));
        }
        for entry in &left {
            rows.push(Row::text(name(entry)));
            let reason = entry.blocker.unwrap_or("not run here");
            for line in wrap(reason, inner.saturating_sub(6)) {
                rows.push(Row::text(format!("    {}", amber(&line))));
            }
        }
        Page {
            name: "Clear all",
            right: self.places_words(),
            rows,
            // Empty: the window says what it leaves out.
            footer: String::new(),
            top: Some(&v.top),
        }
    }

    fn page_running(&self, v: &RunningView, inner: usize) -> Page<'_> {
        let frames = ["|", "/", "-", "\\"];
        let spin = frames[self.spinner % frames.len()];
        let done = v.slots.iter().filter(|s| s.2.is_some()).count();
        let mut rows = vec![
            Row::text(format!(
                "  {}  {}",
                strong(&safe(&v.what)),
                faint(&format!("{done} of {} finished", v.slots.len()))
            )),
            Row::blank(),
        ];
        for (address, label, result) in &v.slots {
            let state = match result {
                Some(r) => status_word(r.status),
                None => pink(spin),
            };
            rows.push(Row::text(format!(
                "  {}  {}  {}",
                cell_pad(&state, 7),
                strong(&clip(
                    &safe(address),
                    inner.saturating_sub(4 + 9 + 2 + 24),
                    '\u{2026}'
                )),
                faint(&safe(label))
            )));
        }
        Page {
            name: "Working",
            right: String::new(),
            rows,
            footer: faint("  steps run in order, and one that does not finish stops the rest"),
            top: None,
        }
    }

    fn page_done<'a>(&'a self, v: &'a DoneView, inner: usize, rows_h: usize) -> Page<'a> {
        let ok = v.results.iter().filter(|r| r.status == Status::Ok).count();
        let skipped = v
            .results
            .iter()
            .filter(|r| r.status == Status::Skipped)
            .count();
        let failed = v
            .results
            .iter()
            .filter(|r| r.status == Status::Failed)
            .count();
        let mut rows = vec![
            Row::text(format!(
                "  {}  {}",
                strong(&safe(&v.what)),
                faint(&summary(v.results.len(), ok, skipped, failed))
            )),
            Row::blank(),
        ];
        let room = inner.saturating_sub(4 + 9 + 1);
        for r in &v.results {
            rows.push(Row::text(format!(
                "  {}  {}  {}",
                cell_pad(&status_word(r.status), 7),
                strong(&clip(
                    &safe(&r.address),
                    inner.saturating_sub(4 + 9 + 2 + 24),
                    '\u{2026}'
                )),
                faint(&safe(&r.label))
            )));
            for step in &r.steps {
                let text = format!("{}: {}", step.verb, step.message);
                for (i, line) in wrap(&safe(&text), room).iter().enumerate() {
                    let line = match step.status {
                        Status::Ok => faint(line),
                        Status::Skipped => amber(line),
                        Status::Failed => red(line),
                    };
                    let lead = if i == 0 { "    " } else { "      " };
                    rows.push(Row::text(format!("{}{lead}{line}", " ".repeat(9))));
                }
            }
        }
        let total = rows.len();
        let top = v.top.get().min(total.saturating_sub(rows_h.max(1)));
        let to = (top + rows_h.max(1)).min(total);
        let footer = if total > rows_h {
            faint(&format!("  lines {}-{} of {}", top + 1, to, total))
        } else {
            String::new()
        };
        Page {
            name: "Done",
            right: String::new(),
            rows,
            footer,
            top: Some(&v.top),
        }
    }

    /// A page for an item that is not on the list any more.
    fn empty_page(&self, name: &'static str, _inner: usize) -> Page<'_> {
        Page {
            name,
            right: String::new(),
            rows: vec![Row::text(faint("  That item is no longer on the list."))],
            footer: String::new(),
            top: None,
        }
    }
}

/// `↑ 2 more above   ↓ 1 more below`: what a scrolled window leaves out.
fn scroll_hint(above: usize, below: usize) -> String {
    let (up, down) = if look::get().ascii {
        ("^", "v")
    } else {
        ("\u{2191}", "\u{2193}")
    };
    let mut parts = Vec::new();
    if above > 0 {
        parts.push(format!("{up} {above} more above"));
    }
    if below > 0 {
        parts.push(format!("{down} {below} more below"));
    }
    faint(&format!("  {}", parts.join("   ")))
}

/// `3`, or `none`.
fn count_or_none(n: usize) -> String {
    if n == 0 {
        "none".to_string()
    } else {
        n.to_string()
    }
}

/// A file's status as one coloured letter.
fn status_letter(f: &FileChange) -> String {
    let letter = f.letter().to_string();
    match f.letter() {
        'A' | '?' => green(&letter),
        'D' | 'U' => red(&letter),
        _ => amber(&letter),
    }
}

/// `+42 -3`, `binary`, or a note for a file whose contents are not shown, in a
/// column 12 wide (right-aligned) so the rows line up.
fn file_counts(f: &FileChange) -> String {
    let (plain, styled) = if f.hidden {
        ("secret".to_string(), faint("secret"))
    } else if f.binary {
        ("binary".to_string(), faint("binary"))
    } else {
        let added = format!("+{}", f.added);
        let removed = format!("-{}", f.removed);
        let plain = format!("{added} {removed}");
        let styled = format!("{} {}", green(&added), red(&removed));
        (plain, styled)
    };
    let pad = 12usize.saturating_sub(plain.chars().count());
    format!("{}{styled}", " ".repeat(pad))
}

/// A status as its coloured word.
fn status_word(status: Status) -> String {
    match status {
        Status::Ok => green("ok"),
        Status::Skipped => amber("skipped"),
        Status::Failed => red("failed"),
    }
}

/// `styled` padded on the right to `width` visible columns.
fn cell_pad(styled: &str, width: usize) -> String {
    let shown = crate::commands::strip_ansi(styled).chars().count();
    format!("{styled}{}", " ".repeat(width.saturating_sub(shown)))
}

/// How a run came out, without counting work that was left alone as done.
fn summary(n: usize, ok: usize, skipped: usize, failed: usize) -> String {
    if n == 0 {
        return String::new();
    }
    if ok == 0 && failed == 0 && skipped > 0 {
        return format!("nothing done: {skipped} left alone");
    }
    let mut out = format!("{ok} of {n} ok");
    if skipped > 0 {
        out.push_str(&format!(", {skipped} skipped"));
    }
    if failed > 0 {
        out.push_str(&format!(", {failed} failed"));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests;
