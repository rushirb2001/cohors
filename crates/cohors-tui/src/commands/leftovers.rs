//! `cohors leftovers` — what coding agents left behind, and what to do about
//! each place.
//!
//! cohors never picks one behaviour for you. This screen lists every worktree
//! an agent left work (or nothing) in, and every repository whose commits are
//! only on this laptop; `enter` shows what is in one, `c` lists the options for
//! it (the same list `cohors options` prints, recommended first), and `a`
//! carries out every recommendation after one confirmation that lists each
//! step. A bare `cohors` opens it first when there is something left that
//! nobody is writing in right now, and the dashboard otherwise.
//!
//! The pieces:
//!
//! - [`screen`]: the state, the keys and the drawing, pure and snapshot-tested;
//! - [`exec`]: running an option's steps through the action layer;
//! - this file: the event loop that ties them to the terminal, git and the
//!   disk, and the forms of the command that are not a screen (a text report,
//!   JSON).

pub mod exec;
pub mod screen;

use std::io::IsTerminal;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use cohors_core::leftovers::{Group, Leftover};

use self::exec::ItemResult;
use self::screen::{Effect, Exit, Key, Loaded, State};
use super::{
    FRAME_INSET, FullScreen, bold, brand, dim, draw_band, draw_full, masthead, now_secs, plural,
    report_on_a_pipe, report_requested, wants_color, wants_report,
};
use crate::cli::Cli;
use crate::scan::Scanner;
use crate::ui::text::{cell, cell_right, safe};

/// The most bytes of one file's diff the screen reads: a diff a person reads
/// on a screen is never this long, and a generated file must not stall it.
const DIFF_BYTES: usize = 256 * 1024;

/// Scan, and work out what was left behind: the screen's data, and the
/// snapshots it came from (the dashboard's warm start keeps them).
pub fn load(scanner: &Scanner) -> (Vec<cohors_core::RepoSnapshot>, Loaded) {
    let started = Instant::now();
    let repos = scanner.scan();
    let loaded = loaded_from(scanner, &repos, started);
    (repos, loaded)
}

/// What was left behind among `repos`, which a scan has already read: the
/// screen's data without a scan of its own. The dashboard's fleet watch keeps
/// its snapshots fresh, so `l` builds the screen from them and the event loop
/// is not held up by a second scan. `started` is when the looking began; the
/// footer's "T ms" is the time since.
pub fn loaded_from(
    scanner: &Scanner,
    repos: &[cohors_core::RepoSnapshot],
    started: Instant,
) -> Loaded {
    let user_home = cohors_config::paths::home_dir().ok();
    loaded_with(
        scanner,
        repos,
        started.elapsed().as_millis(),
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    )
}

/// [`loaded_from`] with everything it reads from the machine given: the home
/// folder that holds the agents' session files, the time, and how long the
/// looking took. The launch decision is tested through this, against a made-up
/// home, so a test never reads a real person's agent folders.
fn loaded_with(
    scanner: &Scanner,
    repos: &[cohors_core::RepoSnapshot],
    took_ms: u128,
    user_home: Option<&std::path::Path>,
    now: i64,
) -> Loaded {
    let leftovers = cohors_fleet::leftovers(repos, user_home, now);
    // Each root as shown (`~/code`), not as the path its repos sit under.
    let roots = scanner
        .root_dirs()
        .iter()
        .map(|dir| crate::ui::abbrev_home(dir.as_str()))
        .collect();
    Loaded {
        leftovers,
        roots,
        repos: repos.len(),
        took_ms,
    }
}

/// A key the terminal sent, as the screen understands it. `None` for what
/// the screen has no use for (and for key releases, which some terminals send).
fn key_of(key: ratatui::crossterm::event::KeyEvent) -> Option<Key> {
    use ratatui::crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    if key.kind == KeyEventKind::Release {
        return None;
    }
    Some(match key.code {
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Esc => Key::Esc,
        KeyCode::Backspace => Key::Backspace,
        // Raw mode delivers Ctrl-C as a key, not as a signal.
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => Key::Interrupt,
        KeyCode::Char(c) => Key::Char(c),
        _ => return None,
    })
}

/// Show the screen on the whole terminal and wait. `rescan` looks again at
/// everything (after steps ran, so what is shown is what is there). Returns
/// how it was left, and what was last found.
///
/// The terminal is put back however it ends: [`FullScreen`] restores it when
/// dropped, a panic included.
pub fn run_screen(loaded: Loaded, mut rescan: impl FnMut() -> Loaded) -> Result<(Exit, Loaded)> {
    use ratatui::crossterm::event::{self, Event, MouseButton, MouseEventKind};
    use ratatui::crossterm::terminal::size;

    // A panic must leave the alternate screen and raw mode before its message
    // prints, or the message is lost on a screen that is about to vanish.
    crate::tui::install_panic_hook();
    // This screen pushes (Save, Push, Clear all) while it owns the terminal in
    // raw mode. Without this, git over HTTPS and ssh (a key's passphrase) open
    // /dev/tty themselves and write their question across the screen, then
    // compete with it for keys. `tui::run` does the same, but `cohors
    // leftovers` and the bare-launch path reach this function BEFORE it, so
    // it is set here too. It is idempotent, so every entry point is covered.
    cohors_actions::never_prompt();
    let _guard = FullScreen::enter()?;
    let mut state = State::new(loaded, now_secs());
    // Where a hand-back opens: the terminal this is running in.
    let env = crate::launcher::current_env();
    state.opens_in = crate::launcher::detect(&env);
    let (tx, rx) = mpsc::channel::<(usize, ItemResult)>();
    let mut lit = true;
    // The last draw's rows, to place a click in it.
    let mut drawn: Option<(screen::Screen, super::Place)> = None;
    let mut redraw = true;

    let exit = loop {
        // Steps that finished since the last look.
        while let Ok((index, result)) = rx.try_recv() {
            state.record(index, result);
            redraw = true;
        }
        if redraw {
            let rows = size().map(|(_, rows)| usize::from(rows)).unwrap_or(24);
            let shown = state.render(rows, lit);
            let at = draw_full(&shown.body, 0, &shown.band)?;
            drawn = Some((shown, at));
            redraw = false;
        }
        // Quick while steps run (the indicator turns), slow otherwise (the
        // band pulses, as on the launch screen).
        let wait = if state.running() {
            Duration::from_millis(120)
        } else {
            Duration::from_millis(650)
        };
        if !event::poll(wait)? {
            if state.running() {
                state.spinner = state.spinner.wrapping_add(1);
                redraw = true;
            } else if let Some((_, at)) = &drawn {
                lit = !lit;
                let rows = size().map(|(_, rows)| usize::from(rows)).unwrap_or(24);
                draw_band(&state.render(rows, lit).band, *at)?;
            }
            continue;
        }
        let effect = match event::read()? {
            Event::Key(key) => match key_of(key) {
                Some(key) => state.key(key),
                None => Effect::None,
            },
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => state.key(Key::Up),
                MouseEventKind::ScrollDown => state.key(Key::Down),
                MouseEventKind::Down(MouseButton::Left) => match &drawn {
                    Some((shown, at)) => click(&mut state, shown, *at, m.column, m.row),
                    None => Effect::None,
                },
                _ => Effect::None,
            },
            // The next pass draws at the new size.
            Event::Resize(..) => Effect::None,
            _ => Effect::None,
        };
        redraw = true;
        match effect {
            Effect::None => {}
            Effect::Exit(exit) => break exit,
            Effect::LoadChanges(item) => load_changes(&mut state, item),
            Effect::LoadDiff { item, file } => load_diff(&mut state, item, file),
            Effect::Run(jobs) => {
                exec::spawn(jobs, tx.clone());
                // Every item may have been answered already (none runs in bulk).
                state.finish_if_done();
            }
            Effect::Rescan => state.reload(rescan(), now_secs()),
            Effect::HandBack { item, request } => hand_back(&mut state, item, &request, &env),
        }
    };
    Ok((exit, state.loaded))
}

/// A left click at terminal `(column, row)`: a band button does what its key
/// does; a row of the list, the options or the changes is selected.
fn click(
    state: &mut State,
    shown: &screen::Screen,
    at: super::Place,
    column: u16,
    row: u16,
) -> Effect {
    let inner = screen::frame_width().saturating_sub(2 * FRAME_INSET);
    let band_rows = shown.band.lines().count().saturating_sub(2) as u16;
    if at.on_band(row, band_rows) {
        let Some(col) = at
            .column(column)
            .and_then(|col| col.checked_sub(FRAME_INSET))
        else {
            return Effect::None;
        };
        let _narrow = super::look::narrow_to(inner);
        let label = if state.running() {
            "Working\u{2026}"
        } else {
            ""
        };
        return match super::look::band_button_at(label, &shown.keys, col) {
            Some(index) => state.click_band(index),
            None => Effect::None,
        };
    }
    let Some(line) = row.checked_sub(at.top) else {
        return Effect::None;
    };
    match shown.hits.get(usize::from(line)).copied().flatten() {
        Some(hit) => state.click_row(hit),
        None => Effect::None,
    }
}

/// Hand item `item` back to the agent that made it: open its conversation
/// where the person is (or copy the command where that is not possible), and
/// say on the list what was done. Opening is a process spawn and cannot stall
/// the screen: the launcher waits only for the short command that asks the
/// terminal for a tab.
fn hand_back(state: &mut State, item: usize, request: &str, env: &crate::launcher::Env) {
    let Some(l) = state.loaded.leftovers.get(item) else {
        return;
    };
    let target = l.report.target.clone();
    let plan = match super::handback::plan_for(&l.report, Some(request)) {
        Ok(plan) => plan,
        Err(why) => {
            state.notice = Some(why);
            return;
        }
    };
    let home = cohors_fleet::launchpad::launchpad_home();
    let outcome = super::handback::open(
        &target,
        &plan,
        state.opens_in,
        env,
        home.as_deref(),
        now_secs(),
    );
    state.handed_back(outcome.say(&plan.label));
}

/// Read what item `item` holds and show it.
fn load_changes(state: &mut State, item: usize) {
    let Some(l) = state.loaded.leftovers.get(item) else {
        return;
    };
    let Some(path) = l.report.path.as_deref() else {
        state.notice = Some("it has no folder on this machine".to_string());
        return;
    };
    let data = cohors_fleet::checkout_changes(camino::Utf8Path::new(path), l.has_remote);
    state.show_changes(item, data);
}

/// Read one file's diff and show it.
fn load_diff(state: &mut State, item: usize, file: cohors_core::FileChange) {
    let Some(path) = state
        .loaded
        .leftovers
        .get(item)
        .and_then(|l| l.report.path.clone())
    else {
        return;
    };
    // A secret's contents are never read (the reader refuses it too).
    let (patch, truncated) = if file.hidden {
        (String::new(), false)
    } else {
        cohors_fleet::file_patch(camino::Utf8Path::new(&path), &file.path, DIFF_BYTES)
    };
    state.show_diff(item, file, &patch, truncated);
}

// ── The command, and the launch ──────────────────────────────────────────────

/// `cohors leftovers`: at a terminal, the screen; with `--report` or on NO_COLOR,
/// the same list as text; piped or with `--json`, the list as JSON.
pub fn run(cli: &Cli, json: bool) -> Result<()> {
    let scanner = Arc::new(crate::scan::from_cli(cli)?);
    let (_, loaded) = load(&scanner);
    let human = wants_report(json);
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    // The screen needs a terminal that takes colour; `--report` asks for the
    // text even at one.
    if human && interactive && wants_color(true) && !report_requested() {
        let (exit, last) = run_screen(loaded, || load(&scanner).1)?;
        print!("{}", receipt(&last, true));
        return match exit {
            // The screen's "dashboard" is the dashboard, from here too.
            Exit::Dashboard => crate::tui::run(scanner, cli, !cli.no_cache, cli.watch),
            Exit::Quit => Ok(()),
        };
    }
    if !human {
        println!("{}", serde_json::to_string_pretty(&to_json(&loaded))?);
        return Ok(());
    }
    let color = wants_color(std::io::stdout().is_terminal());
    // A page has a width to fit; a program reading `--report` on a pipe has
    // none and gets each line whole.
    let width = (!report_on_a_pipe()).then(|| super::look::get().width.max(40));
    print!("{}", report(&loaded, now_secs(), width, color));
    Ok(())
}

/// Whether a bare `cohors` may look for leftovers before the dashboard at all:
/// only for a person at a terminal that takes colour, and never for `--watch`.
/// (A pipe, a script and an agent's shell get the dashboard's own refusal to
/// run without a terminal, not a screen they cannot use.)
fn screen_before_dashboard(watch: bool, interactive: bool, color: bool) -> bool {
    !watch && interactive && color
}

/// What a launch finds on the disk as it is now: the snapshots of a fresh scan
/// (the dashboard starts warm from them) and, when agents left something that
/// nobody is writing in right now, the screen's data. `None` means open the
/// dashboard.
///
/// The decision is made from this scan and from nothing else, never from the
/// cache the last run left: work an agent left since that run is the case the
/// screen is for, and a cache cannot know about it. A clean fleet costs the
/// scan the dashboard would have started anyway. `user_home` and `now` are
/// given so a test can pin them (see [`loaded_with`]).
fn look_for_launch(
    scanner: &Scanner,
    user_home: Option<&std::path::Path>,
    now: i64,
) -> (Vec<cohors_core::RepoSnapshot>, Option<Loaded>) {
    let started = Instant::now();
    let repos = scanner.scan();
    let loaded = loaded_with(
        scanner,
        &repos,
        started.elapsed().as_millis(),
        user_home,
        now,
    );
    // `bool::then_some` keeps the data only when the screen is worth opening.
    let open = loaded.leftovers.worth_opening().then_some(loaded);
    (repos, open)
}

/// Show the screen for `loaded`. Returns whether to go on to the dashboard.
fn show(scanner: &Scanner, loaded: Loaded) -> Result<bool> {
    let (exit, last) = run_screen(loaded, || load(scanner).1)?;
    print!("{}", receipt(&last, true));
    Ok(exit == Exit::Dashboard)
}

/// What a bare `cohors` does before the dashboard: when agents left something
/// that nobody is writing in right now, show it. Returns whether to go on to
/// the dashboard.
///
/// It scans the disk fresh (see [`look_for_launch`]), so what an agent left
/// since the last session opens the screen on the very next launch, with a warm
/// or a cold cache alike, `--no-cache` included. The scan is announced on
/// stderr and saved to the cache, so the dashboard that follows opens already
/// populated; a launch with nothing to show goes on to the dashboard.
///
/// Only at a terminal that takes colour, and never for `--watch` (a mode
/// people re-run in a loop, where a screen first is a keypress per run): the
/// dashboard opens as it always has. A first run and `--root` have their own
/// launch screen, which hands its scan to [`open_after_scan`] instead.
pub fn open_at_launch(cli: &Cli, scanner: &Arc<Scanner>) -> Result<bool> {
    let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    if !screen_before_dashboard(cli.watch, interactive, wants_color(true)) {
        return Ok(true);
    }
    // A scan is a beat of silence on a big fleet: say what is happening, then
    // wipe the line, as the launch screen does.
    let announce = std::io::stderr().is_terminal();
    if announce {
        let roots: Vec<String> = scanner
            .root_dirs()
            .iter()
            .map(|dir| crate::ui::abbrev_home(dir.as_str()))
            .collect();
        eprint!("  {} {}\u{2026}", dim(true, "looking"), roots.join(", "));
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    let user_home = cohors_config::paths::home_dir().ok();
    let (repos, found) = look_for_launch(
        scanner,
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );
    if announce {
        eprint!("\r\x1b[2K");
        let _ = std::io::Write::flush(&mut std::io::stderr());
    }
    // The dashboard opens warm from what was just read, whichever way this goes.
    crate::cache::save(&repos);
    match found {
        Some(loaded) => show(scanner, loaded),
        None => Ok(true),
    }
}

/// The same look for a launch that already scanned: the first-run and `--root`
/// launch screen read the fleet to describe it, and once its reader has pressed
/// enter to go on, that scan is what decides whether the leftovers screen comes
/// before the dashboard. `took` is how long that scan took, for the footer.
/// Returns whether to go on to the dashboard.
pub fn open_after_scan(
    scanner: &Scanner,
    repos: &[cohors_core::RepoSnapshot],
    took: Duration,
) -> Result<bool> {
    let user_home = cohors_config::paths::home_dir().ok();
    let loaded = loaded_with(
        scanner,
        repos,
        took.as_millis(),
        user_home.as_deref().map(|h| h.as_std_path()),
        now_secs(),
    );
    if !loaded.leftovers.worth_opening() {
        return Ok(true);
    }
    show(scanner, loaded)
}

/// What the screen leaves in the terminal when it closes: where cohors looked
/// and how many places still hold work. Nothing when nothing does.
pub fn receipt(loaded: &Loaded, color: bool) -> String {
    let places = loaded.leftovers.places();
    if places == 0 {
        return String::new();
    }
    let left = format!(
        "agents left work in {}  {}",
        plural(places, "place", "places"),
        dim(color, "(cohors leftovers)")
    );
    format!(
        "  {} {}  {}\n  {left}\n",
        brand(color, "cohors"),
        dim(color, &format!("v{}", crate::ui::version_str())),
        dim(color, &format!("in {}", loaded.roots.join(", "))),
    )
}

/// The list as JSON: the same rows the screen shows, each with its options.
pub fn to_json(loaded: &Loaded) -> serde_json::Value {
    serde_json::json!({
        "places": loaded.leftovers.places(),
        "behind": loaded.leftovers.behind,
        "only_here": loaded.leftovers.here,
        "roots": loaded.roots,
        "repos": loaded.repos,
        "took_ms": loaded.took_ms,
    })
}

/// The list as a report a person (or an agent's shell) reads: a heading, then
/// each place on a line with what cohors recommends and the command for it.
/// `width` fits a page; `None` leaves each line whole for a program reading.
pub fn report(loaded: &Loaded, now: i64, width: Option<usize>, color: bool) -> String {
    let l = &loaded.leftovers;
    let scanned = match l.places() {
        0 => "Nothing left behind by agents".to_string(),
        n => format!("Agents left work in {}", plural(n, "place", "places")),
    };
    let where_at = format!(
        "looked in {}: {}, {} ms",
        loaded.roots.join(", "),
        plural(loaded.repos, "repo", "repos"),
        loaded.took_ms
    );
    let mut out = masthead(&scanned, &where_at, color);
    if l.is_empty() {
        out.push_str(&format!(
            "  {}\n",
            dim(
                color,
                "every agent worktree is saved or gone, and every repository with commits has a remote"
            )
        ));
        return out;
    }
    let page = width.unwrap_or(usize::MAX);
    let mut number = 0;
    for (heading, items) in [
        ("Left behind by agents", &l.behind),
        ("Only on this laptop", &l.here),
    ] {
        if items.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "  {}  {}\n",
            bold(color, heading),
            dim(color, &items.len().to_string())
        ));
        for item in items {
            number += 1;
            out.push_str(&report_row(item, number, now, page, color));
        }
        out.push('\n');
    }
    out.push_str(&super::key_bar(
        &[
            ("cohors options <target>", "every option for one place"),
            ("--json", "for scripts and agents"),
        ],
        color,
    ));
    out
}

/// One place of the report: its line, then the recommendation and its command.
fn report_row(l: &Leftover, number: usize, now: i64, page: usize, color: bool) -> String {
    let who = match (l.group, l.report.maker) {
        (Group::LeftBehind, Some(maker)) => maker.label(),
        _ => "",
    };
    let age = l
        .age_secs
        .map(|secs| cohors_core::time::relative(now - secs, now))
        .unwrap_or_default();
    let branch = l.report.branch.clone().unwrap_or_else(|| {
        l.report
            .worktree
            .as_ref()
            .map(|w| format!("({w})"))
            .unwrap_or_default()
    });
    let line = format!(
        "  {number:>2}  {}  {}  {}  {}  {}",
        cell(who, 6, '\u{2026}'),
        safe(&l.report.target),
        safe(&branch),
        cell_right(&age, 4, '\u{2026}'),
        l.short
    );
    let line = if page == usize::MAX || line.chars().count() <= page {
        line
    } else {
        let mut cut: String = line.chars().take(page.saturating_sub(1)).collect();
        cut.push('\u{2026}');
        cut
    };
    let mut out = format!("{line}\n");
    if let Some(best) = l.recommended() {
        out.push_str(&format!(
            "      {} {}\n",
            dim(color, "best:"),
            safe(&best.label)
        ));
        // The command is never cut, so it always pastes.
        out.push_str(&format!("      {}\n", brand(color, &safe(&best.command))));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::leftovers::screen::tests::sample_loaded;

    #[test]
    fn the_report_names_each_place_what_is_best_and_its_command() {
        let loaded = sample_loaded();
        let text = report(&loaded, 1_800_000_000, Some(100), false);
        assert!(text.contains("Agents left work in 4 places"), "{text}");
        assert!(text.contains("Left behind by agents"), "{text}");
        assert!(text.contains("Only on this laptop"), "{text}");
        for item in loaded.leftovers.items() {
            assert!(
                text.contains(&item.report.target),
                "{}: {text}",
                item.report.target
            );
            // The recommended option's own label and command, not re-decided.
            let best = item.recommended().unwrap();
            assert!(text.contains(&best.label), "{}", best.label);
            assert!(text.contains(&best.command), "{}", best.command);
        }
        assert!(!text.contains('\x1b'), "{text:?}");
    }

    #[test]
    fn a_page_cuts_a_row_to_its_width_but_a_program_gets_it_whole() {
        let loaded = sample_loaded();
        let narrow = report(&loaded, 1_800_000_000, Some(60), false);
        let first_row = narrow
            .lines()
            .find(|l| l.contains("web-app/cart-drawer"))
            .unwrap();
        assert!(first_row.chars().count() <= 60, "{first_row}");
        let whole = report(&loaded, 1_800_000_000, None, false);
        assert!(whole.contains("4 files  2 commits"), "{whole}");
    }

    #[test]
    fn the_screen_comes_before_the_dashboard_only_for_a_person_at_a_colour_terminal() {
        assert!(screen_before_dashboard(false, true, true));
        // `--watch` is re-run in a loop: a screen first would be a keypress per run.
        assert!(!screen_before_dashboard(true, true, true));
        // A pipe or a script has no use for a screen.
        assert!(!screen_before_dashboard(false, false, true));
        // NO_COLOR: the text report is there for it, the dashboard opens as before.
        assert!(!screen_before_dashboard(false, true, false));
    }

    /// A click at the terminal's own coordinates reaches the row or the band
    /// button the eye sees there: the screen is placed the way `draw_full`
    /// places it, and the click is read against that placement.
    #[test]
    fn a_click_at_terminal_coordinates_lands_on_what_is_drawn_there() {
        use crate::commands::{Place, look, strip_ansi};
        let look = look::Look {
            style: look::Style::Panel,
            ascii: false,
            width: 96,
        };
        look::with(look, || {
            let (cols, rows) = (100u16, 30u16);
            let mut state = State::new(sample_loaded(), 1_800_000_000);
            let shown = state.render(usize::from(rows), true);
            let at = Place::centred(
                shown.body.len(),
                0,
                shown.band.lines().count() as u16,
                cols,
                rows,
            );

            // The second item's row: found by what the screen drew in it.
            let line = shown
                .hits
                .iter()
                .position(|h| *h == Some(1))
                .expect("the second item is on screen");
            assert!(strip_ansi(&shown.body[line]).contains("cursor/ui-polish"));
            let effect = click(&mut state, &shown, at, at.left + 10, at.top + line as u16);
            assert_eq!(effect, Effect::None);
            assert_eq!(state.cursor, 1);
            // A second click on the row the cursor is on opens it.
            let effect = click(&mut state, &shown, at, at.left + 10, at.top + line as u16);
            assert_eq!(effect, Effect::LoadChanges(1));

            // The "c  options" button, found in the band's text row.
            let text_row = strip_ansi(shown.band.lines().nth(1).unwrap());
            let at_col = text_row
                .find("c  options")
                .map(|b| text_row[..b].chars().count())
                .unwrap();
            let effect = click(
                &mut state,
                &shown,
                at,
                at.left + at_col as u16 + 2,
                at.band + 1,
            );
            assert_eq!(effect, Effect::None);
            assert!(
                matches!(state.view(), screen::View::Options(_)),
                "{:?}",
                state.view()
            );

            // Nothing happens for a click beside the screen or above it.
            assert_eq!(
                click(
                    &mut state,
                    &shown,
                    at,
                    at.left.saturating_sub(1),
                    at.band + 1
                ),
                Effect::None
            );
        });
    }

    #[test]
    fn an_empty_list_says_so() {
        let mut loaded = sample_loaded();
        loaded.leftovers = Default::default();
        let text = report(&loaded, 1_800_000_000, Some(100), false);
        assert!(text.contains("Nothing left behind by agents"), "{text}");
        assert!(receipt(&loaded, false).is_empty());
    }

    #[test]
    fn the_json_carries_the_rows_with_their_options() {
        let loaded = sample_loaded();
        let json = to_json(&loaded);
        assert_eq!(json["places"], loaded.leftovers.places());
        assert_eq!(
            json["behind"][0]["report"]["options"][0]["recommended"],
            true
        );
        assert_eq!(
            json["only_here"].as_array().unwrap().len(),
            loaded.leftovers.here.len()
        );
        assert_eq!(json["repos"], loaded.repos);
    }

    #[test]
    fn the_receipt_says_where_it_looked_and_how_many_places() {
        let loaded = sample_loaded();
        let text = receipt(&loaded, false);
        assert!(text.contains("agents left work in 4 places"), "{text}");
        assert!(text.contains("in ~/code"), "{text}");
    }

    // ── The launch decision, against real repositories on disk ───────────────

    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Dev")
            .env("GIT_AUTHOR_EMAIL", "dev@example.com")
            .env("GIT_COMMITTER_NAME", "Dev")
            .env("GIT_COMMITTER_EMAIL", "dev@example.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A made-up repository `api` pushed to a bare remote, and a scanner that
    /// looks only at the folder `api` sits in. The remote is kept OUTSIDE that
    /// folder, so the scan sees one repository and not two.
    struct Launch {
        _tmp: tempfile::TempDir,
        main: PathBuf,
        scanner: Scanner,
    }

    fn launch_fixture() -> Launch {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let remote = base.join("origin.git");
        let code = base.join("code");
        let main = code.join("api");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        git(
            &remote,
            &["-c", "init.defaultBranch=main", "init", "-q", "--bare"],
        );
        git(&main, &["-c", "init.defaultBranch=main", "init", "-q"]);
        std::fs::write(main.join("a.txt"), "1\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-q", "-m", "init"]);
        git(
            &main,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git(&main, &["push", "-q", "-u", "origin", "main"]);
        // No config file (so a person's own is never read), no known-repos file
        // (so a scan never writes into a person's cache folder).
        let config = base.join("config.toml");
        let scanner = Scanner::new_allowing_missing_config(
            Some(camino::Utf8Path::from_path(&config).unwrap()),
            &[code.to_str().unwrap().to_string()],
        )
        .unwrap()
        .with_known_file(None);
        Launch {
            _tmp: tmp,
            main,
            scanner,
        }
    }

    impl Launch {
        /// What an agent does: a worktree of `api` with a file nobody saved.
        fn agent_leaves_work(&self) {
            git(
                &self.main,
                &[
                    "worktree",
                    "add",
                    "-q",
                    ".claude/worktrees/agent-a",
                    "-b",
                    "worktree-agent-a",
                ],
            );
            std::fs::write(
                self.main.join(".claude/worktrees/agent-a/new.txt"),
                "work\n",
            )
            .unwrap();
        }
    }

    /// A day on from now: nothing in a fixture made a moment ago counts as
    /// "an agent may still be writing" then.
    fn a_day_on() -> i64 {
        now_secs() + 24 * 3600
    }

    #[test]
    fn work_left_since_the_last_run_opens_the_screen_and_a_clean_fleet_opens_the_dashboard() {
        let f = launch_fixture();
        let day = a_day_on();

        // A clean fleet: nothing left, so the launch goes on to the dashboard.
        let (before, found) = look_for_launch(&f.scanner, None, day);
        assert!(found.is_none(), "a clean fleet opens the dashboard");
        assert_eq!(before.len(), 1);

        // An agent leaves work after that run. The snapshots that run cached
        // cannot know of it (this is what the launch used to decide from)...
        f.agent_leaves_work();
        assert!(
            !cohors_fleet::leftovers(&before, None, day).worth_opening(),
            "a cache of the clean fleet says nothing waits"
        );
        // ...but the launch reads the disk, so the screen opens on it.
        let (_, found) = look_for_launch(&f.scanner, None, day);
        let loaded = found.expect("work left since the last run opens the screen");
        assert_eq!(loaded.leftovers.places(), 1);
        assert_eq!(loaded.leftovers.behind[0].report.target, "api/agent-a");
    }

    #[test]
    fn work_an_agent_may_still_be_writing_does_not_open_the_screen_at_launch() {
        let f = launch_fixture();
        f.agent_leaves_work();
        // Its file was written a moment ago: someone may be in the middle of it.
        let (_, found) = look_for_launch(&f.scanner, None, now_secs());
        assert!(found.is_none());
    }
}
