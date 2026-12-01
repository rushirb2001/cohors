//! Rendering tests. A text snapshot is what the screen would show, drawn on
//! ratatui's in-memory `TestBackend`; the `.snap` files under `snapshots/` are
//! the reviewed, expected output. Colours are not part of a text snapshot, so
//! the few things only colour or style can show are asserted on the buffer
//! directly.

use super::*;
use crate::app::{App, Card, Mode, Pane, Screen};
use cohors_core::launchpad::Board;
use cohors_core::{
    Branch, BranchInfo, CiStatus, CommitMeta, RemoteInfo, RepoId, RepoSnapshot, Upstream,
    WorktreeStatus,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// Fixed "now" so relative commit ages render deterministically.
const NOW: i64 = 1_700_000_000;

#[allow(clippy::too_many_arguments)]
fn snap(
    name: &str,
    branch: Branch,
    upstream: Option<(&str, u32, u32)>,
    worktree: (u32, u32, u32),
    stash: u32,
    commit: Option<(i64, &str)>,
    error: Option<&str>,
) -> RepoSnapshot {
    RepoSnapshot {
        id: RepoId(name.to_string()),
        name: name.to_string(),
        path: Some(camino::Utf8PathBuf::from(format!("/repos/{name}"))),
        branch,
        upstream: upstream.map(|(n, a, b)| Upstream {
            name: n.to_string(),
            ahead: a,
            behind: b,
        }),
        worktree: WorktreeStatus {
            staged: worktree.0,
            modified: worktree.1,
            untracked: worktree.2,
            conflicted: 0,
        },
        stash_count: stash,
        stash_latest: None,
        remote_url: None,
        operation: None,
        default_branch: None,
        last_fetch: None,
        latest_tag: None,
        remote: None,
        last_commit: commit.map(|(ts, summary)| CommitMeta {
            short_id: "a1b2c3d".to_string(),
            author: "Dev".to_string(),
            timestamp: ts,
            summary: summary.to_string(),
        }),
        error: error.map(str::to_string),
        activity: Vec::new(),
        groups: Vec::new(),
        branches: Vec::new(),
        worktrees: Vec::new(),
        linked: None,
        local_commits: 0,
    }
}

/// Give `app` the overview of its own snapshots, as the event loop would
/// after a scan (here without any launchpad files).
fn with_overview(mut app: App) -> App {
    let overview = cohors_core::overview(&app.repos, &[], &Board::default(), NOW);
    app.set_overview(overview, Vec::new());
    app.scanned_at = Some(NOW - 120);
    app
}

/// A small hand-built fleet: five repositories in clearly different states.
/// The overlay tests draw on top of it.
fn small_app() -> App {
    let mut app = App::new(
        vec!["~/projects".to_string(), "~/work".to_string()],
        "~/.config/cohors/config.toml".to_string(),
    );
    let remote = |open_prs: u32, ci: CiStatus| {
        Some(RemoteInfo {
            host: "github.com".to_string(),
            owner: "demo".to_string(),
            repo: "demo".to_string(),
            default_branch: "main".to_string(),
            open_prs,
            open_prs_by_base: std::collections::HashMap::from([("main".to_string(), open_prs)]),
            prs_awaiting_review: 0,
            ci,
            ci_by_branch: std::collections::HashMap::new(),
            description: None,
            topics: Vec::new(),
            stars: 0,
            forks: 0,
            watchers: 0,
        })
    };
    let mut payments = snap(
        "payments",
        Branch::Named("main".into()),
        Some(("origin/main", 2, 0)),
        (0, 3, 1),
        1,
        Some((NOW - 7200, "fix: retry on 5xx")),
        None,
    );
    payments.remote = remote(2, CiStatus::Passing);
    // Two local branches, so the "push which branch?" picker has a choice.
    payments.branches = vec![
        BranchInfo {
            name: "main".into(),
            ahead: 2,
            behind: 0,
            has_upstream: true,
            is_current: true,
            last_commit: Some(CommitMeta {
                short_id: "a1b2c3d".into(),
                author: "Dev".into(),
                timestamp: NOW - 7200,
                summary: "fix: retry on 5xx".into(),
            }),
        },
        BranchInfo {
            name: "feat/checkout-rework".into(),
            ahead: 5,
            behind: 1,
            has_upstream: true,
            is_current: false,
            last_commit: Some(CommitMeta {
                short_id: "e5f6a7b".into(),
                author: "Dev".into(),
                timestamp: NOW - 86_400,
                summary: "wip: checkout".into(),
            }),
        },
    ];
    let mut web_app = snap(
        "web-app",
        Branch::Named("feat/checkout".into()),
        Some(("origin/feat", 0, 5)),
        (0, 7, 0),
        0,
        Some((NOW - 1200, "wip: cart drawer")),
        None,
    );
    web_app.remote = remote(0, CiStatus::Failing);
    let mut auth_service = snap(
        "auth-service",
        Branch::Named("main".into()),
        None,
        (0, 0, 0),
        0,
        Some((NOW - 259_200, "chore: bump deps")),
        None,
    );
    auth_service.remote = remote(1, CiStatus::Pending);
    app.set_repos(vec![
        payments,
        web_app,
        auth_service,
        snap(
            "infra",
            Branch::Detached("a1b2c3d".into()),
            None,
            (0, 0, 4),
            0,
            Some((NOW - 604_800, "build: pin ci image")),
            None,
        ),
        snap(
            "legacy-billing",
            Branch::Unborn,
            None,
            (0, 0, 0),
            0,
            None,
            Some("could not read .git (permission denied)"),
        ),
    ]);
    with_overview(app)
}

/// The built-in sample fleet with its launchpad: what `cohors demo` shows.
fn fleet_app() -> App {
    let mut app = App::new(
        vec!["~/code".to_string()],
        "~/.config/cohors/config.toml".to_string(),
    );
    crate::tui::seed_demo(&mut app, NOW);
    app.scanned_at = Some(NOW - 120);
    app
}

/// The buffer as text, one line per row.
fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in buf.area.top()..buf.area.bottom() {
        for x in buf.area.left()..buf.area.right() {
            if let Some(cell) = buf.cell((x, y)) {
                out.push_str(cell.symbol());
            }
        }
        out.push('\n');
    }
    // Normalize the version so a bump doesn't churn every snapshot — these
    // tests assert layout, not the version number.
    out.replace(&format!("v{}", env!("CARGO_PKG_VERSION")), "vX.Y.Z")
}

/// Draw `app` with an explicit colour setting and return the terminal.
fn draw(app: &App, w: u16, h: u16, color: bool) -> Terminal<TestBackend> {
    let theme = Theme::new(app.icons, app.dark, color);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| render_with(f, app, NOW, &theme)).unwrap();
    terminal
}

/// The screen in colour (colour itself is not part of the text).
fn render_to_string(app: &App, w: u16, h: u16) -> String {
    buffer_text(&draw(app, w, h, true))
}

/// The screen as a `NO_COLOR` terminal shows it: the plain-text glyph tier.
fn render_plain(app: &App, w: u16, h: u16) -> String {
    buffer_text(&draw(app, w, h, false))
}

// ── The overview ─────────────────────────────────────────────────────────────

/// The screen cohors opens on, with the sample fleet.
#[test]
fn snapshot_overview() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 120, 45));
}

/// The size the design was drawn at: 119 columns by 53 rows.
#[test]
fn snapshot_overview_designed_size() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 119, 53));
}

/// A classic 80 by 24 terminal: one-line header, the figures as one line, and
/// all five cards still present.
#[test]
fn snapshot_overview_80x24() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 80, 24));
}

/// Narrow and tall: cards 3 and 4 stack, and columns drop from the tables.
#[test]
fn snapshot_overview_narrow() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 60, 50));
}

/// Too narrow for six figure cards in a row but tall: they wrap three by two.
#[test]
fn snapshot_overview_figure_grid() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 96, 60));
}

/// No colour and the plain-text glyph tier: severity is a character, the
/// focused card has a heavier frame, and nothing outside ASCII is drawn.
#[test]
fn snapshot_overview_no_color_ascii() {
    let app = fleet_app();
    let screen = render_plain(&app, 120, 45);
    assert!(screen.is_ascii(), "the plain tier must be pure ASCII");
    insta::assert_snapshot!(screen);
}

/// An empty fleet says what is missing and how to add a root.
#[test]
fn snapshot_overview_empty() {
    let app = with_overview(App::new(
        vec!["~/projects".to_string()],
        "~/.config/cohors/config.toml".to_string(),
    ));
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// Empty fleet, but repositories were detected elsewhere: the one-key rescue.
#[test]
fn snapshot_overview_empty_picker() {
    let mut app = App::new(
        vec!["~/projects".to_string()],
        "~/.config/cohors/config.toml".to_string(),
    );
    app.suggested_roots = vec!["~/code".to_string(), "~/work".to_string()];
    insta::assert_snapshot!(render_to_string(&app, 100, 30));
}

/// The first moments of a run: scanning, nothing to show yet.
#[test]
fn snapshot_overview_scanning() {
    let mut app = App::new(vec!["~/projects".to_string()], "cfg".to_string());
    app.scanning = true;
    insta::assert_snapshot!(render_to_string(&app, 100, 20));
}

/// Repositories but no launchpad files: the tasks card explains what would
/// make tasks appear, and the open-tasks figure says there is no launchpad.
#[test]
fn snapshot_overview_without_launchpad() {
    insta::assert_snapshot!(render_to_string(&small_app(), 120, 45));
}

/// Snapshots painted from the cache before the overview has been computed:
/// the table already lists the repositories, the cards say they are waiting.
#[test]
fn snapshot_overview_before_it_is_computed() {
    let mut app = small_app();
    app.overview = None;
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// A machine with VS Code and Claude Code where nothing of cohors is set up:
/// the tips in the order they are offered.
fn setup_tips() -> Vec<cohors_core::suggest::Suggestion> {
    use cohors_core::suggest::{ClaudeFacts, EditorFacts, SetupFacts};
    cohors_core::suggest::setup_tips(&SetupFacts {
        web_opened: false,
        editors: vec![EditorFacts {
            name: "VS Code".into(),
            cli: "code".into(),
            has_extension: false,
        }],
        claude: Some(ClaudeFacts {
            cli: "claude".into(),
            has_cohors: Some(false),
        }),
        cohors_path: Some("/opt/homebrew/bin/cohors".into()),
    })
}

/// Until a repository has a launchpad file the dashboard leaves out the
/// open-tasks card, the tasks figure and the key to the board, and the commits
/// card has the row to itself; once one has, all three are back.
#[test]
fn the_launchpads_parts_appear_only_once_a_repository_has_a_launchpad_file() {
    let with = render_to_string(&fleet_app(), 120, 45);
    assert!(with.contains("Open tasks"), "{with}");
    assert!(with.contains("t  tasks"), "{with}");

    let without = render_to_string(&small_app(), 120, 45);
    for gone in [
        "Open tasks",
        "No launchpad files yet",
        "no launchpad",
        "t  tasks",
    ] {
        assert!(
            !without.contains(gone),
            "`{gone}` is still there:\n{without}"
        );
    }
    // Five figures, not six, and the commits card runs the whole width.
    let tiles = without
        .lines()
        .find(|l| l.contains("Not backed up"))
        .expect("the figures");
    assert_eq!(tiles.matches('\u{2502}').count(), 10, "{tiles}");
    let commits = without
        .lines()
        .find(|l| l.contains("Commits, last 7 days"))
        .expect("the commits card");
    assert!(commits.starts_with("\u{256d}\u{2500}  4"), "{commits}");
    // The same fleet at 80 by 24 and stacked at 60 wide: nothing is drawn
    // over or cut short, and the card is still not there.
    for (w, h) in [(80, 24), (60, 30), (50, 14)] {
        let text = render_to_string(&small_app(), w, h);
        assert!(!text.contains("Open tasks"), "{w}x{h}:\n{text}");
    }
}

/// A setup tip: one line right under the header band, with the command to
/// run and its keys.
#[test]
fn snapshot_overview_with_a_tip() {
    let mut app = fleet_app();
    app.tips = setup_tips();
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// The same on a classic 80 by 24 terminal: under the one-line header.
#[test]
fn snapshot_overview_with_a_tip_80x24() {
    let mut app = fleet_app();
    app.tips = setup_tips();
    app.tips.remove(0);
    insta::assert_snapshot!(render_to_string(&app, 80, 24));
}

/// At any width the tip is one line under the header: the title gives way
/// first, the command stays whole while it can, the keys show while there is
/// room, and nothing below it is pushed off or wrapped.
#[test]
fn the_tip_is_one_line_under_the_header_at_any_width() {
    let mut app = fleet_app();
    for first in 0..3 {
        app.tips = setup_tips().split_off(first);
        let tip = app.tips[0].clone();
        for (width, height) in [(200, 50), (120, 45), (80, 24), (60, 40), (48, 13)] {
            let screen = render_to_string(&app, width, height);
            let lines: Vec<&str> = screen.lines().collect();
            let at = lines
                .iter()
                .position(|l| l.trim_start().starts_with("Tip  "))
                .unwrap_or_else(|| panic!("no tip at {width}x{height}:\n{screen}"));
            // Directly under the header: the card (its text on row 2) or,
            // on a short screen, the one-line header.
            let header = if at == 1 { lines[0] } else { lines[1] };
            assert!(at == 1 || at == 5, "tip on row {at}:\n{screen}");
            assert!(header.contains("cohors"), "{screen}");
            let line = lines[at];
            // The command always shows: whole on a wide screen, else clipped.
            assert!(line.contains(&tip.command[..10]), "{width}: {line}");
            if width >= 120 {
                assert!(line.contains(&tip.command), "{width}: {line}");
            }
            if width >= 60 {
                assert!(line.contains("i copy") && line.contains("x hide"), "{line}");
            }
            assert!(screen.contains("Do next"), "{width}x{height}:\n{screen}");
        }
        // The plain tier draws it in ASCII.
        let plain = render_plain(&app, 120, 45);
        let line = plain.lines().find(|l| l.contains("Tip  ")).unwrap();
        assert!(line.is_ascii(), "{line}");
    }
    // No tip, no line: the screen is as it always was.
    app.tips.clear();
    assert!(!render_to_string(&app, 120, 45).contains("Tip  "));
}

/// Each card focused once. The cursor mark in the gutter shows which card has
/// the focus (the accent border is colour, so it is asserted separately).
#[test]
fn snapshot_focus_do_next() {
    let mut app = fleet_app();
    app.focus = Card::DoNext;
    app.cursors.next = 1;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

#[test]
fn snapshot_focus_at_risk() {
    let mut app = fleet_app();
    app.focus = Card::AtRisk;
    app.cursors.risk = 1;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

#[test]
fn snapshot_focus_tasks() {
    let mut app = fleet_app();
    app.focus = Card::Tasks;
    app.cursors.tasks = 1;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

#[test]
fn snapshot_focus_commits() {
    let mut app = fleet_app();
    app.focus = Card::Commits;
    app.cursors.commits = 2;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// The table focused, with the cursor far enough down that it has scrolled.
#[test]
fn snapshot_focus_repos() {
    let mut app = fleet_app();
    app.focus = Card::Repos;
    app.selected = app.visible_len() - 1;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// Marked repositories show a dot in the gutter and a count in the title.
#[test]
fn snapshot_repos_marked() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.selection.insert(RepoId("payments".to_string()));
    app.selection.insert(RepoId("web-app".to_string()));
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// Typing a filter narrows the table and shows the query in its title.
#[test]
fn snapshot_repos_filtered() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.mode = Mode::Filter;
    app.filter = "pay".to_string();
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// A filter that matches nothing says so, and how to clear it.
#[test]
fn snapshot_repos_filter_matches_nothing() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.filter = "zzz".to_string();
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// A "Do next" step that needs a person narrows the table to its repositories.
#[test]
fn snapshot_repos_narrowed_to_a_step() {
    let mut app = fleet_app();
    app.focus = Card::DoNext;
    let step = app
        .actions()
        .iter()
        .position(|action| action.verb.is_none())
        .expect("the sample fleet has a step that needs a look");
    app.cursors.next = step;
    app.on_key(ratatui::crossterm::event::KeyEvent::from(
        ratatui::crossterm::event::KeyCode::Enter,
    ));
    assert_eq!(app.focus, Card::Repos);
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// A filter that was just opened: the title shows the empty prompt and the
/// key bar says what typing does.
#[test]
fn snapshot_repos_filter_just_opened() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.mode = Mode::Filter;
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// `:dirty` keeps only the repositories that need attention, and the title
/// says the table is narrowed.
#[test]
fn snapshot_repos_needs_attention_only() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.dirty_only = true;
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// A sort other than the default is named in the title.
#[test]
fn snapshot_repos_sorted_by_name() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.sort = cohors_core::SortMode::Name;
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// While an action runs on a repository its gutter shows a spinner.
#[test]
fn snapshot_repos_busy() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.busy.insert(RepoId("payments".to_string()));
    app.busy.insert(RepoId("web-app".to_string()));
    app.status = Some("fetching 2 repos…".to_string());
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// Scrolled to the middle of a table that does not fit: the last line counts
/// what is hidden both below and above.
#[test]
fn snapshot_repos_scrolled_to_the_middle() {
    let mut app = fleet_app();
    app.focus = Card::Repos;
    // Walk down one row at a time, as the arrow key would, drawing each frame
    // so the table scrolls only when the cursor reaches its edge.
    for _ in 0..7 {
        app.selected += 1;
        render_to_string(&app, 120, 45);
    }
    let screen = render_to_string(&app, 120, 45);
    assert!(screen.contains("more") && screen.contains("above"));
    insta::assert_snapshot!(screen);
}

/// The plain-text tier marks a repository for a bulk action with `*`.
#[test]
fn snapshot_repos_marked_no_color_ascii() {
    let mut app = small_app();
    app.focus = Card::Repos;
    app.selection.insert(RepoId("payments".to_string()));
    let screen = render_plain(&app, 120, 40);
    assert!(screen.is_ascii(), "the plain tier must be pure ASCII");
    insta::assert_snapshot!(screen);
}

/// An action's result is shown at the right end of the key bar.
#[test]
fn snapshot_toast() {
    let mut app = small_app();
    app.status = Some("pushed 3 repos".to_string());
    insta::assert_snapshot!(render_to_string(&app, 120, 40));
}

/// Below the size floor the dashboard is replaced by a short message.
#[test]
fn snapshot_too_small() {
    insta::assert_snapshot!(render_to_string(&fleet_app(), 40, 10));
}

// ── The detail view ──────────────────────────────────────────────────────────

/// The detail view of the sample fleet with a repository that has tasks
/// selected, so all three cards have something to show.
fn detail_app() -> App {
    let mut app = fleet_app();
    app.screen = Screen::Repos;
    app.focus = Card::Repos;
    app.selected = app
        .view()
        .iter()
        .position(|row| app.repos[row.index].name == "payments")
        .expect("the sample fleet has a payments repository");
    app
}

#[test]
fn snapshot_detail_view() {
    insta::assert_snapshot!(render_to_string(&detail_app(), 120, 45));
}

/// The size the design was drawn at.
#[test]
fn snapshot_detail_view_designed_size() {
    insta::assert_snapshot!(render_to_string(&detail_app(), 119, 30));
}

/// No repository holds a launchpad file yet: the detail view draws the state
/// and signals cards only (they share the row), and the list has no `tasks`
/// column, so a first run shows nothing that is only about the launchpad.
#[test]
fn snapshot_detail_view_without_launchpad() {
    let mut app = small_app();
    app.screen = Screen::Repos;
    app.focus = Card::Repos;
    assert!(!app.launchpad_in_use());
    let screen = render_to_string(&app, 120, 45);
    assert!(!screen.contains("tasks"), "no tasks card or column");
    assert!(!screen.contains("No launchpad file"));
    insta::assert_snapshot!(screen);
}

/// The same on a narrow screen, where one card shows at a time: Tab moves
/// between the two that exist.
#[test]
fn snapshot_detail_view_without_launchpad_narrow() {
    let mut app = small_app();
    app.screen = Screen::Repos;
    app.focus = Card::Repos;
    app.pane = Pane::Signals;
    let screen = render_to_string(&app, 80, 30);
    assert!(!screen.contains("tasks"), "no tasks card or column");
    insta::assert_snapshot!(screen);
}

/// One of the three cards focused: it gets the frame, the list keeps its
/// cursor.
#[test]
fn snapshot_detail_view_tasks_focused() {
    let mut app = detail_app();
    app.pane = Pane::Tasks;
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

/// A narrow screen drops list columns and shows two of the three cards.
#[test]
fn snapshot_detail_view_narrow() {
    insta::assert_snapshot!(render_to_string(&detail_app(), 80, 30));
}

/// The cursor on the last repository: the list has scrolled with it, and the
/// note at the bottom counts the entries above.
#[test]
fn snapshot_detail_view_scrolled_to_the_end() {
    let mut app = detail_app();
    app.selected = app.visible_len() - 1;
    insta::assert_snapshot!(render_to_string(&app, 120, 30));
}

/// A screen too short for the three cards keeps the list and the key bar.
#[test]
fn snapshot_detail_view_short() {
    insta::assert_snapshot!(render_to_string(&detail_app(), 100, 16));
}

/// The unreadable repository: no state to show, only why it could not be read.
#[test]
fn snapshot_detail_view_unreadable() {
    let mut app = detail_app();
    app.selected = app
        .view()
        .iter()
        .position(|row| app.repos[row.index].has_error())
        .expect("the sample fleet has an unreadable repository");
    insta::assert_snapshot!(render_to_string(&app, 120, 45));
}

#[test]
fn snapshot_detail_view_no_color_ascii() {
    let screen = render_plain(&detail_app(), 120, 45);
    assert!(screen.is_ascii(), "the plain tier must be pure ASCII");
    insta::assert_snapshot!(screen);
}

// ── Geometry: the approved frames, measured ──────────────────────────────────
//
// The approved design is a text file drawn at 119 columns. These tests pin the
// column each element starts at to the column it has in that file, so a layout
// change that drifts from the design fails here rather than being noticed (or
// not) by eye in a snapshot.

/// The screen as rows of characters, so a column number means a terminal
/// column (not a byte offset).
fn rows_of(screen: &str) -> Vec<Vec<char>> {
    screen.lines().map(|line| line.chars().collect()).collect()
}

/// The first row that contains every one of `words`.
fn row_with<'a>(rows: &'a [Vec<char>], words: &[&str]) -> &'a Vec<char> {
    rows.iter()
        .find(|row| {
            let text: String = row.iter().collect();
            words.iter().all(|word| text.contains(word))
        })
        .unwrap_or_else(|| panic!("no row with {words:?}"))
}

/// The column `word` starts at in `row`.
fn column_of(row: &[char], word: &str) -> usize {
    let text: String = row.iter().collect();
    let byte = text
        .find(word)
        .unwrap_or_else(|| panic!("{word:?} not in {text:?}"));
    text[..byte].chars().count()
}

/// Every column in `row` holding one of the card-frame characters.
fn frame_columns(row: &[char]) -> Vec<usize> {
    row.iter()
        .enumerate()
        .filter(|(_, c)| ['│', '╭', '╮', '╰', '╯'].contains(c))
        .map(|(i, _)| i)
        .collect()
}

#[test]
fn the_overview_at_119_columns_matches_the_approved_frame() {
    let rows = rows_of(&render_to_string(&fleet_app(), 119, 53));

    // Header: the mark, the wordmark, and the right-hand block.
    let top = row_with(&rows, &["cohors", "your git fleet"]);
    assert_eq!(column_of(top, "▜"), 2);
    assert_eq!(column_of(top, "cohors"), 14);
    // The right-hand block: the chart's two rows and the caption under them
    // end in the same column (right-aligned together), and the chart is one
    // block of bars in a field of braille dots, not bars floating in space.
    // The last column inside the header card (its frame and padding aside).
    let last = |row: &[char]| {
        row.iter()
            .rposition(|c| !c.is_whitespace() && !['│', '╮', '╯'].contains(c))
            .unwrap()
    };
    let caption = row_with(&rows, &["12 weeks", "scanned"]);
    let middle = &rows[2];
    assert_eq!(
        last(top),
        last(caption),
        "chart top row and caption end together"
    );
    assert_eq!(
        last(middle),
        last(caption),
        "chart bottom row and caption end together"
    );
    let chart: String = top[last(top) - 23..=last(top)].iter().collect();
    assert!(
        chart.chars().all(|c| c == '⣿' || "▁▂▃▄▅▆▇█".contains(c)),
        "{chart:?}"
    );

    // Six figure cards, 19 columns each, one column apart.
    let figures = row_with(&rows, &["Not backed up", "Commits 7d"]);
    assert_eq!(
        frame_columns(figures),
        [0, 18, 20, 38, 40, 58, 60, 78, 80, 98, 100, 118]
    );

    // Card 1: the severity block (six columns, the word one column in), then
    // the key, then the title.
    let step = row_with(&rows, &["Push 4 commits"]);
    assert_eq!(column_of(step, "RISK"), 3);
    assert_eq!(column_of(step, "P"), 10);
    assert_eq!(column_of(step, "Push"), 13);

    // Card 2: block, name, branch, reasons; the age and the step sit at the right.
    let risk = row_with(&rows, &["design-system", "1 stash"]);
    assert_eq!(column_of(risk, "WARN"), 3);
    assert_eq!(column_of(risk, "design-system"), 9);
    assert_eq!(column_of(risk, "main"), 31);
    assert_eq!(column_of(risk, "1 commit"), 46);
    assert_eq!(frame_columns(risk), [0, 118]);

    // Cards 3 and 4 side by side: 50 columns, a gap, then 68.
    let tasks = row_with(&rows, &["repository", "open", "high", "focus"]);
    assert_eq!(frame_columns(tasks), [0, 49, 51, 118]);
    assert_eq!(column_of(tasks, "open"), 28);
    assert_eq!(column_of(tasks, "high"), 34);
    assert_eq!(column_of(tasks, "focus"), 40);
    // The commit bars start 22 columns into card 4.
    assert_eq!(column_of(tasks, "█"), 75);

    // Card 5: the table's columns.
    let header = row_with(&rows, &["repository", "upstream", "last commit"]);
    // The severity block takes the first seven columns of every row, so the
    // name starts at 9; the commit subject gives up the room.
    for (label, column) in [
        ("repository", 9),
        ("branch", 33),
        ("upstream", 48),
        ("stg", 62),
        ("mod", 67),
        ("new", 72),
        ("stash", 77),
        ("tasks", 84),
        ("age", 92),
        ("last commit", 97),
    ] {
        assert_eq!(column_of(header, label), column, "{label}");
    }

    // The key bar: two columns in, hints four apart.
    let keys = rows.last().unwrap();
    assert_eq!(column_of(keys, "1-5"), 2);
    assert_eq!(column_of(keys, "tab"), 15);
}

#[test]
fn the_detail_view_at_119_columns_matches_the_approved_frame() {
    let rows = rows_of(&render_to_string(&detail_app(), 119, 40));

    let header = row_with(&rows, &["repository", "fetched", "age"]);
    // As in the overview, the severity block leads every row, so the name
    // starts at 9.
    for (label, column) in [
        ("repository", 9),
        ("branch", 39),
        // The branch column is one wider than designed: the fleet has a
        // detached head whose label needs it, and the row had a column spare.
        ("upstream", 60),
        ("stg", 74),
        ("mod", 79),
        ("new", 84),
        ("stash", 89),
        ("tasks", 96),
        ("fetched", 104),
        ("age", 114),
    ] {
        assert_eq!(column_of(header, label), column, "{label}");
    }

    // One line per repository. The path is said once, in the card about the
    // selected repository, not under every name in the list.
    let with_path = rows
        .iter()
        .filter(|row| row.iter().collect::<String>().contains("~/code/"))
        .count();
    assert_eq!(with_path, 1);

    // Three cards of 39 columns, one column apart.
    let cards = row_with(&rows, &["staged", "last commit"]);
    assert_eq!(frame_columns(cards), [0, 38, 40, 78, 80, 118]);
    let state = row_with(&rows, &["upstream", "origin/main"]);
    assert_eq!(column_of(state, "upstream"), 2);
    assert_eq!(column_of(state, "origin/main"), 14);
}

// ── Style: what a text snapshot cannot show ──────────────────────────────────

/// The cell at the top-left corner of the first card whose title contains
/// `title`.
fn corner_of<'a>(terminal: &'a Terminal<TestBackend>, title: &str) -> &'a ratatui::buffer::Cell {
    let buf = terminal.backend().buffer();
    let text = buffer_text(terminal);
    let (y, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(title))
        .unwrap_or_else(|| panic!("no card titled {title:?}"));
    // Byte offset → column: count the characters before the title, then step
    // back to the corner that starts this card.
    let col = line[..line.find(title).unwrap()].chars().count();
    let corner = line
        .chars()
        .take(col)
        .collect::<Vec<_>>()
        .iter()
        .rposition(|c| ['╭', '╔', '+', '#'].contains(c))
        .expect("a corner before the title");
    buf.cell((corner as u16, y as u16)).unwrap()
}

/// The cell where `word` starts on the first screen row containing every one
/// of `on_row_with`.
fn cell_at<'a>(
    terminal: &'a Terminal<TestBackend>,
    on_row_with: &[&str],
    word: &str,
) -> &'a ratatui::buffer::Cell {
    let text = buffer_text(terminal);
    let (y, line) = text
        .lines()
        .enumerate()
        .find(|(_, line)| on_row_with.iter().all(|w| line.contains(w)))
        .unwrap_or_else(|| panic!("no row with {on_row_with:?}"));
    let x = line[..line.find(word).unwrap()].chars().count();
    terminal
        .backend()
        .buffer()
        .cell((x as u16, y as u16))
        .unwrap()
}

/// Severity blocks are filled for risk and warning and quiet otherwise, in
/// the muted tones of the neutral theme, and fall back to reverse video when
/// there is no colour.
#[test]
fn severity_blocks_are_filled_only_where_work_could_be_lost() {
    use ratatui::style::{Color, Modifier};
    let brick = Color::Rgb(0xD9, 0x77, 0x6E);
    let ochre = Color::Rgb(0xCF, 0xA2, 0x55);
    let mut app = fleet_app();
    app.dark = true;
    let colour = draw(&app, 119, 60, true);

    // Do next, Work at risk and the repository table all lead with the block.
    assert_eq!(cell_at(&colour, &["Push 4 commits"], "RISK").bg, brick);
    assert_eq!(
        cell_at(&colour, &["design-system", "1 stash"], "WARN").bg,
        ochre
    );
    assert_eq!(cell_at(&colour, &["analytics", "perf:"], "RISK").bg, brick);
    // A note is not filled: it must not compete with real trouble.
    let note = cell_at(&colour, &["cli-tools", "docs:"], "NOTE");
    assert_eq!(note.bg, Color::Reset);
    assert!(note.modifier.contains(Modifier::DIM));
    // A clean repository has no block at all.
    let clean = buffer_text(&colour);
    let row = clean
        .lines()
        .find(|l| l.contains("auth-service") && l.contains("chore:"))
        .unwrap();
    assert!(
        !["RISK", "WARN", "NOTE", "INFO"]
            .iter()
            .any(|w| row.contains(w))
    );

    // The figures that need attention are filled tiles; the rest are neutral.
    assert_eq!(
        cell_at(&colour, &["Not backed up", "Commits 7d"], "Not backed up").bg,
        brick
    );
    // Stashes turn ochre only once one has gone stale; fresh ones are neutral.
    let stale = app.overview.as_ref().unwrap().figures.stale_stash_repos > 0;
    assert_eq!(
        cell_at(&colour, &["Not backed up", "Commits 7d"], "Stashes").bg,
        if stale { ochre } else { Color::Reset }
    );
    assert_eq!(
        cell_at(&colour, &["Not backed up", "Commits 7d"], "Uncommitted").bg,
        Color::Reset
    );

    // A light terminal gets the deeper tones.
    app.dark = false;
    let light = draw(&app, 119, 60, true);
    assert_eq!(
        cell_at(&light, &["Push 4 commits"], "RISK").bg,
        Color::Rgb(0xB4, 0x48, 0x3F)
    );

    // Without colour the block is reverse video, and the word still says it.
    let plain = draw(&app, 119, 60, false);
    let block = cell_at(&plain, &["Push 4 commits"], "RISK");
    assert_eq!(block.bg, Color::Reset);
    assert!(block.modifier.contains(Modifier::REVERSED));
}

#[test]
fn the_focused_card_has_its_sections_colour_on_its_frame_and_the_others_do_not() {
    use ratatui::style::Color;
    let mut app = fleet_app();
    app.dark = true;
    app.focus = Card::AtRisk;
    let terminal = draw(&app, 120, 45, true);
    // Work at risk is brick; an unfocused frame is dim, with no colour.
    assert_eq!(
        corner_of(&terminal, "Work at risk").fg,
        Color::Rgb(0xD9, 0x77, 0x6E)
    );
    assert_eq!(corner_of(&terminal, "Do next").fg, Color::Reset);
    assert_eq!(corner_of(&terminal, "Repositories").fg, Color::Reset);
    // Every card's title is in its section's colour, focused or not.
    assert_eq!(
        cell_at(&terminal, &["Do next"], "Do next").fg,
        SPIDER_PURPLE
    );
}

// ── A background that is not known ───────────────────────────────────────────

/// The screen on a terminal that would not say what its background is.
fn draw_unknown_ground(app: &App, w: u16, h: u16) -> Terminal<TestBackend> {
    let theme = Theme::new(app.icons, true, true).with_unknown_ground();
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| render_with(f, app, NOW, &theme)).unwrap();
    terminal
}

/// When the terminal's background is not known, nothing is painted that is
/// only right on one kind of background. The only fills left are the ones
/// that bring their own text colour: severity blocks, the figure tiles that
/// need attention, and the cursor row.
#[test]
fn an_unknown_background_gets_no_surface_that_was_guessed() {
    use ratatui::style::{Color, Modifier};
    let mut app = fleet_app();
    app.focus = Card::Repos;
    let terminal = draw_unknown_ground(&app, 119, 60);
    let buf = terminal.backend().buffer();

    // Cards are line frames, exactly as with a known background and no panels.
    assert_eq!(
        buffer_text(&terminal),
        buffer_text(&draw(&app, 119, 60, true))
    );
    // Every filled cell names its own text colour.
    for cell in buf.content() {
        if cell.bg != Color::Reset {
            assert_ne!(
                cell.fg,
                Color::Reset,
                "{:?} on {:?}",
                cell.symbol(),
                cell.bg
            );
        }
    }
    // The colour grading is still there: titles in their section's colour.
    assert_eq!(
        cell_at(&terminal, &["Do next"], "Do next").fg,
        SPIDER_PURPLE
    );
    assert_eq!(
        cell_at(&terminal, &["Repositories", "12"], "Repositories").fg,
        Color::Rgb(0x5F, 0xAE, 0xA6)
    );
    // The cursor row is a solid colour with dark, undimmed text all across,
    // dim cells included (the commit subject is normally dim).
    let subject = cell_at(&terminal, &["analytics", "perf:"], "perf:");
    assert_eq!(subject.bg, SPIDER_PURPLE);
    assert_eq!(subject.fg, Color::Rgb(0x1C, 0x1B, 0x1A));
    assert!(!subject.modifier.contains(Modifier::DIM));

    // An overlay is a frame of lines too, with no filled surface.
    app.mode = Mode::Help;
    let help = draw_unknown_ground(&app, 119, 60);
    assert!(buffer_text(&help).contains('╔'));
}

/// With a known background the panel is a shade off THAT background, not a
/// fixed grey: lighter than a dark one, darker than a light one.
#[test]
fn a_panels_surface_is_a_shade_off_the_real_background() {
    use ratatui::style::Color;
    let brightness = |colour: Color| match colour {
        Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
        other => panic!("not a 24-bit colour: {other:?}"),
    };
    for (ground, dark) in [((0x00, 0x2B, 0x36), true), ((0xFD, 0xF6, 0xE3), false)] {
        let mut theme = Theme::new(cohors_config::IconMode::Unicode, dark, true).with_panels();
        theme.ground = Some(Color::Rgb(ground.0, ground.1, ground.2));
        let surface = theme.surface().unwrap();
        let (base, shade) = (brightness(theme.ground()), brightness(surface));
        if dark {
            assert!(shade > base && shade - base < 90, "{surface:?}");
        } else {
            assert!(shade < base && base - shade < 90, "{surface:?}");
        }
        // The hue of the background carries into the panel (a teal terminal
        // gets a teal-tinted panel, not a grey one).
        if let (Color::Rgb(_, g, b), true) = (surface, dark) {
            assert!(b > g, "{surface:?}");
        }
    }
}

#[test]
fn without_colour_the_focused_card_has_a_heavier_frame() {
    let mut app = fleet_app();
    app.icons = cohors_config::IconMode::Unicode;
    app.focus = Card::AtRisk;
    let terminal = draw(&app, 120, 45, false);
    assert_eq!(corner_of(&terminal, "Work at risk").symbol(), "╔");
    assert_eq!(corner_of(&terminal, "Do next").symbol(), "╭");
    // And no cell on the screen carries a colour.
    let buf = terminal.backend().buffer();
    assert!(
        buf.content()
            .iter()
            .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset)
    );
}

#[test]
fn the_cursor_row_is_washed_only_in_the_focused_card() {
    let mut app = fleet_app();
    app.focus = Card::DoNext;
    let terminal = draw(&app, 120, 45, true);
    let buf = terminal.backend().buffer();
    let wash = Theme::new(app.icons, false, true).selection().bg.unwrap();
    let washed_rows: Vec<u16> = (0..buf.area.height)
        .filter(|&y| (0..buf.area.width).any(|x| buf.cell((x, y)).unwrap().bg == wash))
        .collect();
    assert_eq!(
        washed_rows.len(),
        1,
        "exactly one cursor row: {washed_rows:?}"
    );
}

// ── Robustness ───────────────────────────────────────────────────────────────

/// A fleet built to break layouts: very long and non-ASCII names, control
/// characters in text that comes from repositories, an unreadable repository,
/// huge counts, and a repository with nothing known about it.
fn hostile_app() -> App {
    let mut app = App::new(
        vec!["/a/very/long/root/path/that/goes/on/and/on/for/a/while/projects".to_string()],
        "cfg".to_string(),
    );
    let long = "an-extremely-long-repository-name-that-no-column-could-ever-hold-in-full";
    let mut huge = snap(
        long,
        Branch::Named("feature/an/equally/long/branch/name/with/many/segments".into()),
        Some(("origin/main", 4_000_000, 3_000_000)),
        (u32::MAX / 4, u32::MAX / 4, u32::MAX / 4),
        9_999,
        Some((
            NOW - 30,
            "subject with \u{1b}[31mescapes\u{7} and a\ttab\nand newline",
        )),
        None,
    );
    huge.activity = vec![255; 60];
    let mut wide = snap(
        "日本語のリポジトリ名🚀",
        Branch::Detached("deadbee".into()),
        None,
        (0, 0, 1),
        0,
        Some((NOW + 500, "commit dated in the future")),
        None,
    );
    wide.remote_url = Some("git@example.com:x/y.git".to_string());
    wide.last_fetch = Some(NOW + 10_000);
    let mut bare = snap("", Branch::Unborn, None, (0, 0, 0), 0, None, None);
    bare.path = None;
    app.set_repos(vec![
        huge,
        wide,
        bare,
        snap(
            "broken",
            Branch::Unborn,
            None,
            (0, 0, 0),
            0,
            None,
            Some("fatal: \u{1b}[2Jnot a git repository (or any of the parent directories)"),
        ),
    ]);
    with_overview(app)
}

/// No terminal size, focus, screen or fleet may panic. This draws every size
/// from 1×1 upward for the sample fleet, an empty fleet and a hostile one.
#[test]
fn no_size_or_fleet_panics() {
    let empty = with_overview(App::new(Vec::new(), String::new()));
    let fleets = [fleet_app(), empty, hostile_app()];
    let sizes: Vec<(u16, u16)> = (1..=131)
        .step_by(13)
        .flat_map(|w| (1..=61).step_by(6).map(move |h| (w, h)))
        .chain([(48, 12), (47, 12), (48, 11), (80, 24), (200, 100), (300, 5)])
        .collect();
    for mut app in fleets {
        for (screen, focus, pane) in [
            (Screen::Overview, Card::DoNext, Pane::List),
            (Screen::Overview, Card::Commits, Pane::List),
            (Screen::Overview, Card::Repos, Pane::List),
            (Screen::Repos, Card::Repos, Pane::List),
            (Screen::Repos, Card::Repos, Pane::Tasks),
        ] {
            app.screen = screen;
            app.focus = focus;
            app.pane = pane;
            app.selected = app.visible_len().saturating_sub(1);
            for &(w, h) in &sizes {
                for color in [true, false] {
                    draw(&app, w, h, color);
                }
            }
        }
    }
}

/// Escape sequences in a commit subject or an error message are stripped
/// before they reach the screen.
#[test]
fn control_characters_from_repositories_are_not_drawn() {
    let mut app = hostile_app();
    app.focus = Card::Repos;
    for screen in [Screen::Overview, Screen::Repos] {
        app.screen = screen;
        let text = render_to_string(&app, 160, 50);
        assert!(!text.contains('\u{1b}') && !text.contains('\u{7}'));
    }
}

/// With colour off and ASCII data, both screens draw nothing outside ASCII in
/// any state: loaded, waiting for the overview, scanning, empty, with a status
/// message, or too small.
#[test]
fn the_plain_tier_is_ascii_in_every_state() {
    let empty = || App::new(vec!["~/projects".to_string()], "cfg".to_string());
    let mut waiting = small_app();
    waiting.overview = None;
    let mut scanning = empty();
    scanning.scanning = true;
    let mut rescue = empty();
    rescue.suggested_roots = vec!["~/code".to_string()];
    let mut busy = small_app();
    busy.busy.insert(RepoId("payments".to_string()));
    // Status messages are written with typographic punctuation.
    busy.status = Some("fetching 2 repos…  ·  1 skipped — conflict".to_string());
    let mut filtering = small_app();
    filtering.mode = Mode::Filter;
    filtering.filter = "zzz".to_string();

    let states = [
        ("loaded", fleet_app()),
        ("waiting", waiting),
        ("scanning", scanning),
        ("empty", with_overview(empty())),
        ("rescue", rescue),
        ("busy", busy),
        ("filtering", filtering),
    ];
    for (name, mut app) in states {
        for screen in [Screen::Overview, Screen::Repos] {
            app.screen = screen;
            for (w, h) in [(120, 45), (80, 24), (60, 50), (40, 10)] {
                let text = render_plain(&app, w, h);
                let stray: String = text.chars().filter(|c| !c.is_ascii()).collect();
                assert!(stray.is_empty(), "{name} {screen:?} {w}x{h}: {stray:?}");
            }
        }
    }
}

// ── Overlays (drawn on top of the overview) ──────────────────────────────────

/// The "Open with…" picker lists detected openers with the default marked.
#[test]
fn snapshot_open_with() {
    use crate::app::{OpenWith, Opener};
    let mut app = small_app();
    app.mode = Mode::OpenWith;
    let openers = vec![
        Opener::Editor {
            command: "code".to_string(),
            label: "VS Code".to_string(),
        },
        Opener::Editor {
            command: "nvim".to_string(),
            label: "Neovim".to_string(),
        },
        Opener::Reveal,
        Opener::Lazygit,
    ];
    app.open_with = Some(OpenWith::new(openers, Some("code".to_string())));
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// When PATH has no editor CLI, the picker shows a note explaining why and
/// still offers Reveal / lazygit.
#[test]
fn snapshot_open_with_no_editor() {
    use crate::app::{OpenWith, Opener};
    let mut app = small_app();
    app.mode = Mode::OpenWith;
    let openers = vec![Opener::Reveal, Opener::Lazygit];
    app.open_with = Some(OpenWith::new(openers, None));
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// The "push which branch?" picker lists a repo's local branches (current marked
/// and pre-selected) with each branch's push state — reached from `P` on a
/// multi-branch repo.
#[test]
fn snapshot_push_branch() {
    use crate::app::PushPick;
    let mut app = small_app();
    app.mode = Mode::PushBranch;
    let payments = app.repos.iter().find(|r| r.name == "payments").unwrap();
    app.push_pick = Some(PushPick {
        id: payments.id.clone(),
        name: payments.name.clone(),
        branches: payments.branches.clone(),
        cursor: 0,
    });
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// Command mode shows a `:` input line and the cheat sheet of verbs.
#[test]
fn snapshot_command_mode() {
    let mut app = small_app();
    app.mode = Mode::Command;
    app.command_line = "sort name".to_string();
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// Shell mode (opened with `!`) collapses the sheet to just the shell row.
#[test]
fn snapshot_command_mode_shell() {
    let mut app = small_app();
    app.mode = Mode::Command;
    app.command_line = "!git checkout main".to_string();
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// The full drill-in renders its sections (commits/changes/branches).
#[test]
fn snapshot_detail() {
    use crate::app::DetailView;
    let mut app = small_app();
    app.mode = Mode::Detail;
    let id = app.repos[0].id.clone();
    let mut dv = DetailView::new(id, "payments".to_string());
    dv.detail = Some(cohors_core::demo::detail(NOW));
    app.detail = Some(dv);
    insta::assert_snapshot!(render_to_string(&app, 100, 28));
}

/// The drill-in with GitHub data: the PR + contributor sections populated.
#[test]
fn snapshot_detail_with_remote() {
    use crate::app::DetailView;
    use cohors_core::{Contributor, PullRequest, RemoteDetail};
    let mut app = small_app();
    app.mode = Mode::Detail;
    let id = app.repos[0].id.clone();
    let mut dv = DetailView::new(id, "payments".to_string());
    dv.detail = Some(cohors_core::demo::detail(NOW));
    dv.remote = Some(RemoteDetail {
        prs: vec![
            PullRequest {
                number: 142,
                title: "fix: retry charge on 5xx".to_string(),
                author: "maya".to_string(),
                draft: false,
                branch: "fix/retry".to_string(),
                url: String::new(),
                requested_reviewers: vec!["sam".to_string()],
            },
            PullRequest {
                number: 147,
                title: "wip: webhook signatures".to_string(),
                author: "sam".to_string(),
                draft: true,
                branch: "spike/webhooks".to_string(),
                url: String::new(),
                requested_reviewers: Vec::new(),
            },
        ],
        contributors: vec![
            Contributor {
                login: "maya".to_string(),
                contributions: 128,
            },
            Contributor {
                login: "sam".to_string(),
                contributions: 64,
            },
        ],
        open_issues: 7,
        latest_release: Some("v1.4.0".to_string()),
        assigned_issues: 2,
        default_branch_protected: Some(true),
        latest_run: Some(CiStatus::Passing),
    });
    app.detail = Some(dv);
    insta::assert_snapshot!(render_to_string(&app, 100, 28));
}

/// One repository with worktrees (ADR-077): the rows are its checkouts, the
/// table and the headline say so, and a worktree's row shows what it holds
/// that is on no remote the way any row shows what it is ahead by.
fn checkouts_app() -> App {
    let mut app = App::new(
        vec!["~/code/shop".to_string()],
        "~/.config/cohors/config.toml".to_string(),
    );
    let worktree = |name: &str, unpushed: u32, files: u32| {
        let mut row = snap(
            name,
            Branch::Named(format!("worktree-{name}")),
            None,
            (0, files, 0),
            0,
            Some((NOW - 3 * 86_400, "feat: agent work")),
            None,
        );
        row.remote_url = Some("git@example.com:shop/shop.git".to_string());
        // Every checkout of a repository lists the repository's branches.
        row.branches = ["main", "worktree-cart-drawer", "worktree-empty-cart"]
            .iter()
            .map(|branch| cohors_core::BranchInfo {
                name: branch.to_string(),
                ahead: 0,
                behind: 0,
                has_upstream: *branch == "main",
                is_current: *branch == format!("worktree-{name}"),
                last_commit: None,
            })
            .collect();
        row.linked = Some(cohors_core::LinkedRow {
            main: "/repos/shop".into(),
            unpushed,
            unpushed_unique: unpushed,
            touched: None,
            locked: false,
        });
        row
    };
    let mut main = snap(
        "shop",
        Branch::Named("main".into()),
        Some(("origin/main", 2, 0)),
        (0, 0, 0),
        0,
        Some((NOW - 7200, "fix: retry charge")),
        None,
    );
    main.remote_url = Some("git@example.com:shop/shop.git".to_string());
    app.set_repos(vec![
        main,
        worktree("cart-drawer", 4, 0),
        worktree("empty-cart", 2, 3),
        worktree("spike", 0, 0),
    ]);
    with_overview(app)
}

#[test]
fn one_repositorys_checkouts_are_the_rows() {
    let app = checkouts_app();
    let screen = render_to_string(&app, 119, 40);
    // The words: checkouts, not repositories.
    assert!(screen.contains("4 checkouts."), "{screen}");
    assert!(screen.contains("Checkouts  4"), "{screen}");
    assert!(!screen.contains("Repositories"), "{screen}");
    let header = screen
        .lines()
        .find(|l| l.contains("branch") && l.contains("upstream"))
        .unwrap();
    assert!(
        header.contains("checkout") && !header.contains("repository"),
        "{header}"
    );
    // A worktree's row: its branch, and its commits drawn as ahead, though
    // its branch has no upstream.
    let row = screen.lines().rfind(|l| l.contains("cart-drawer")).unwrap();
    assert!(row.contains("worktree-cart") && row.contains("↑4"), "{row}");
    assert!(!row.contains("no upstream"), "{row}");
    // One with nothing in it says so plainly.
    let idle = screen.lines().rfind(|l| l.contains("spike")).unwrap();
    assert!(idle.contains("no upstream"), "{idle}");
    // The step and the reasons use the same count.
    assert!(
        screen.contains("Push 8 commits from 3 checkouts"),
        "{screen}"
    );
    assert!(screen.contains("4 commits not pushed"), "{screen}");
    // The detail list says "checkout" too.
    let mut list = checkouts_app();
    list.screen = Screen::Repos;
    list.focus = Card::Repos;
    let header = render_to_string(&list, 119, 40);
    let header = header
        .lines()
        .find(|l| l.contains("branch") && l.contains("upstream"))
        .unwrap();
    assert!(header.contains("checkout"), "{header}");
}

/// On a fleet, the repository under the cursor in the list opens in place
/// (ADR-077): its linked worktrees are listed under its row, in the table's
/// own columns, and every other repository stays one line. Moving the cursor
/// closes it.
#[test]
fn the_selected_repository_opens_its_worktrees_in_place() {
    let select = |app: &mut App, name: &str| {
        app.selected = app
            .view()
            .iter()
            .position(|row| app.repos[row.index].name == name)
            .unwrap();
    };
    let column_of = |line: &str, what: &str| {
        line.chars().count() - line[line.find(what).unwrap()..].chars().count()
    };
    let mut app = detail_app();
    select(&mut app, "web-app");
    let screen = render_to_string(&app, 119, 40);
    let lines: Vec<&str> = screen.lines().collect();
    let at = lines
        .iter()
        .position(|l| l.contains("web-app") && l.contains("feat/checkout"))
        .expect("web-app's row");
    // Its two worktrees, right under it: the branch, what each holds that is
    // on no remote, and the files nobody committed.
    let (first, second) = (lines[at + 1], lines[at + 2]);
    assert!(
        first.contains("cart-drawer") && first.contains("worktree-cart") && first.contains("↑4"),
        "{first}"
    );
    assert!(
        second.contains("empty-cart") && second.contains("↑2"),
        "{second}"
    );
    // Indented under the repository's name, in the same columns.
    assert_eq!(
        column_of(first, "cart-drawer"),
        column_of(lines[at], "web-app") + 2
    );
    assert_eq!(
        column_of(first, "worktree-cart"),
        column_of(lines[at], "feat/checkout")
    );
    // The next repository follows them, on one line as before.
    assert!(
        !lines[at + 3].contains("worktree-") && lines[at + 3].contains("main"),
        "{}",
        lines[at + 3]
    );
    // Every repository still has its row.
    for repo in &app.repos {
        assert!(screen.contains(&repo.name), "{} lost its row", repo.name);
    }

    // The cursor on another repository: web-app is one line again.
    select(&mut app, "payments");
    let closed = render_to_string(&app, 119, 40);
    assert!(!closed.contains("worktree-cart"), "{closed}");
    assert_eq!(
        closed.lines().filter(|l| l.contains("cart-drawer")).count(),
        0
    );

    // A repository with more worktrees than there is room for lists some and
    // counts the rest, and nothing is drawn outside the card at any height.
    select(&mut app, "web-app");
    let index = app.view()[app.selected].index;
    let one = app.repos[index].worktrees[0].clone();
    app.repos[index].worktrees = (0..9)
        .map(|n| cohors_core::LinkedWorktree {
            name: format!("agent-{n}"),
            ..one.clone()
        })
        .collect();
    let many = render_to_string(&app, 119, 40);
    assert!(
        many.contains("agent-4") && !many.contains("agent-5"),
        "{many}"
    );
    assert!(many.contains("and 4 more worktrees"), "{many}");
    for height in [14, 18, 22, 26, 30, 53] {
        let screen = render_to_string(&app, 119, height);
        assert_eq!(screen.lines().count(), height as usize);
        // The key bar is still the last line, and the cursor's row is shown.
        assert!(screen.lines().last().unwrap().contains("quit"), "{screen}");
        assert!(screen.contains("web-app"), "at {height}:\n{screen}");
    }
}

/// A worktree's row says which agent session ran there, and `a` asks to
/// reopen it. On the main checkout `a` still offers to set the repository up.
#[test]
fn a_worktrees_row_shows_its_agent_session_and_a_resumes_it() {
    use crate::app::ConfirmAction;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press =
        |app: &mut App, c: char| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    let select = |app: &mut App, name: &str| {
        app.selected = app
            .view()
            .iter()
            .position(|row| app.repos[row.index].name == name)
            .unwrap();
    };
    let mut app = checkouts_app();
    app.screen = Screen::Repos;
    app.focus = Card::Repos;
    app.sessions = vec![
        cohors_core::suggest::AgentSession {
            runner: "claude-code".into(),
            id: "3f2a9c10-1111-4222-8333-444455556666".into(),
            repo: "cart-drawer".into(),
            cwd: "/repos/cart-drawer".into(),
            branch: Some("worktree-cart-drawer".into()),
            title: "Slide the cart drawer in".into(),
            last_active: NOW - 3 * 86_400,
        },
        // An older conversation in the same worktree: the newest is the one.
        cohors_core::suggest::AgentSession {
            runner: "claude-code".into(),
            id: "0000aaaa-1111-4222-8333-444455556666".into(),
            repo: "cart-drawer".into(),
            cwd: "/repos/cart-drawer".into(),
            branch: None,
            title: "An earlier try".into(),
            last_active: NOW - 9 * 86_400,
        },
    ];
    select(&mut app, "cart-drawer");
    let screen = render_to_string(&app, 119, 40);
    assert!(screen.contains("agent session"), "{screen}");
    assert!(
        screen.contains("3d ago: Slide the cart drawer in"),
        "{screen}"
    );
    assert!(screen.contains("a  resume"), "{screen}");

    // `a` asks, naming the checkout and what the session was about.
    press(&mut app, 'a');
    let pending = app.confirm.take().expect("resuming asks first");
    assert_eq!(
        pending.prompt,
        "Resume the agent session in cart-drawer? “Slide the cart drawer in”"
    );
    assert_eq!(
        pending.action,
        ConfirmAction::ResumeAgent {
            repo: RepoId("cart-drawer".to_string()),
            session: "3f2a9c10-1111-4222-8333-444455556666".to_string(),
        }
    );
    app.mode = Mode::Normal;

    // A worktree no session is known for says so, and asks nothing.
    select(&mut app, "empty-cart");
    press(&mut app, 'a');
    assert!(app.confirm.is_none());
    assert_eq!(
        app.status.as_deref(),
        Some("no agent session found for empty-cart")
    );
    // (The message itself says "agent session"; its card does not.)
    app.status = None;
    assert!(!render_to_string(&app, 119, 40).contains("agent session"));

    // The main checkout: `a` is the launchpad setup it always was.
    select(&mut app, "shop");
    press(&mut app, 'a');
    assert!(matches!(
        app.confirm.as_ref().map(|p| &p.action),
        Some(ConfirmAction::AgentSetup(_))
    ));
}

/// `P` on a worktree's row asks about that row: its branch is pushed (and
/// published, when it has no upstream), which is how its work is backed up.
#[test]
fn pushing_a_worktrees_row_asks_about_that_row() {
    use crate::app::ConfirmAction;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = checkouts_app();
    app.focus = Card::Repos;
    app.selected = app
        .view()
        .iter()
        .position(|row| app.repos[row.index].name == "cart-drawer")
        .unwrap();
    app.on_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::NONE));
    // Not the "which branch?" picker, though the row lists several branches:
    // a worktree's row pushes the branch it has checked out.
    assert_eq!(app.mode, Mode::Confirm);
    assert!(app.push_pick.is_none());
    let pending = app.confirm.as_ref().expect("a push asks first");
    assert_eq!(
        pending.prompt,
        "Push 4 commits from 1 checkout? 1 branch reaches its remote for the first time."
    );
    assert!(matches!(
        &pending.action,
        ConfirmAction::Remote { ids, .. } if ids == &[RepoId("cart-drawer".to_string())]
    ));
    // Marking every row and pushing leaves out the one with nothing in it.
    let mut app = checkouts_app();
    app.focus = Card::Repos;
    for c in ['*', 'P'] {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    let Some(ConfirmAction::Remote { ids, .. }) = app.confirm.as_ref().map(|p| &p.action) else {
        panic!("a push of every row asks");
    };
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert!(!ids.contains(&RepoId("spike".to_string())));
}

/// What a push asks before anything leaves the machine: how many commits,
/// from which repositories, and that only `y` goes ahead.
#[test]
fn snapshot_confirm_push() {
    let mut app = fleet_app();
    app.focus = Card::Repos;
    // Mark every repository, then press the push key.
    for c in ['*', 'P'] {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(app.mode, Mode::Confirm);
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

#[test]
fn snapshot_confirm_stash() {
    use crate::app::{ConfirmAction, Pending};
    let mut app = small_app();
    app.selection.insert(RepoId("payments".to_string()));
    app.selection.insert(RepoId("web-app".to_string()));
    app.mode = Mode::Confirm;
    app.confirm = Some(Pending {
        prompt: "Stash changes in 2 repos?".to_string(),
        action: ConfirmAction::BulkStash(vec![
            RepoId("payments".to_string()),
            RepoId("web-app".to_string()),
        ]),
    });
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

#[test]
fn snapshot_confirm_remove_worktrees() {
    use crate::app::{ConfirmAction, Pending};
    let mut app = small_app();
    app.mode = Mode::Confirm;
    app.confirm = Some(Pending {
        prompt: "Remove worktrees? 3 worktrees considered, none forced".to_string(),
        action: ConfirmAction::RemoveWorktrees {
            ids: vec![RepoId("web-app".to_string())],
            steps: vec![
                "web-app: worktree cart-drawer: remove the folder ~/code/web-app/.claude/worktrees/cart-drawer (git worktree remove; its branch stays)".to_string(),
                "web-app: worktree empty-cart: left alone, it has 3 uncommitted files that removing it would delete".to_string(),
                "web-app: worktree hotfix: left alone, 2 commits are on no remote, held only here".to_string(),
            ],
            removing: 1,
        },
    });
    insta::assert_snapshot!(render_to_string(&app, 110, 24));
}

/// A repository that has had agents in it for a while holds a dozen worktrees.
/// Every folder that will be deleted is named, first and in full, however many
/// there are; only the worktrees left alone are summed up.
fn removal_with_many_worktrees() -> (crate::app::Pending, Vec<String>) {
    use crate::app::{ConfirmAction, Pending};
    let folders: Vec<String> = (1..=11)
        .map(|n| {
            format!(
                "web-app: worktree agent-{n:02}: remove the folder ~/code/web-app/.claude/worktrees/agent-{n:02} (git worktree remove; its branch stays)"
            )
        })
        .collect();
    let left: Vec<String> = (1..=5)
        .map(|n| {
            format!("web-app: worktree busy-{n}: left alone, it has {} uncommitted files that removing it would delete", n + 1)
        })
        .collect();
    let mut steps = folders.clone();
    steps.extend(left);
    let pending = Pending {
        prompt: "Remove worktrees? 11 folders will be deleted, 5 left alone, none forced"
            .to_string(),
        action: ConfirmAction::RemoveWorktrees {
            ids: vec![RepoId("web-app".to_string())],
            steps,
            removing: folders.len(),
        },
    };
    (pending, folders)
}

#[test]
fn snapshot_confirm_remove_many_worktrees() {
    let mut app = small_app();
    app.mode = Mode::Confirm;
    app.confirm = Some(removal_with_many_worktrees().0);
    // Tall enough for everything: all eleven folders are on screen, and the
    // five left alone are two lines and a count.
    insta::assert_snapshot!(render_to_string(&app, 110, 50));
}

#[test]
fn a_long_removal_scrolls_so_every_folder_can_be_read_before_answering() {
    use crate::app::App;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let (pending, folders) = removal_with_many_worktrees();
    let mut app = small_app();
    app.mode = Mode::Confirm;
    app.confirm = Some(pending);

    // On a tall screen all of it fits: nothing to scroll, every folder shown.
    let tall = render_to_string(&app, 110, 60);
    for n in 1..=11 {
        assert!(
            tall.contains(&format!("agent-{n:02}")),
            "agent-{n:02}\n{tall}"
        );
    }
    assert_eq!(app.confirm_max.get(), 0);
    assert!(!tall.contains("↑/↓ scroll"), "{tall}");
    // Only the worktrees left alone are collapsed.
    assert!(tall.contains("and 3 more left alone"), "{tall}");
    assert!(tall.contains("busy-1") && tall.contains("busy-2"), "{tall}");
    assert!(!tall.contains("busy-4"), "{tall}");

    // On a short one it does not all fit, and says so in the hint bar.
    let short = render_to_string(&app, 110, 24);
    let max = app.confirm_max.get();
    assert!(max > 0, "{short}");
    assert!(short.contains("↑/↓ scroll"), "{short}");
    assert!(
        short.contains("agent-01"),
        "the first folder leads\n{short}"
    );
    assert!(!short.contains("agent-11"), "{short}");

    // The arrows move it a line at a time; the keys do not answer the question.
    let press = |app: &mut App, code: KeyCode| {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    };
    press(&mut app, KeyCode::Down);
    assert_eq!(app.confirm_scroll, 1);
    assert_eq!(app.mode, Mode::Confirm, "an arrow must not cancel");
    assert!(app.confirm.is_some());
    // Every folder is reachable: scroll to the end and the last one is there.
    press(&mut app, KeyCode::End);
    assert_eq!(app.confirm_scroll, max);
    let end = render_to_string(&app, 110, 24);
    assert!(
        end.contains("agent-11"),
        "the last folder is reachable\n{end}"
    );
    assert!(!end.contains("agent-01"), "{end}");
    // Stepping through the whole list shows each folder at some point.
    press(&mut app, KeyCode::Home);
    let mut seen: Vec<bool> = vec![false; folders.len()];
    for _ in 0..=max {
        let frame = render_to_string(&app, 110, 24);
        for (n, seen) in seen.iter_mut().enumerate() {
            *seen |= frame.contains(&format!("agent-{:02}", n + 1));
        }
        press(&mut app, KeyCode::Down);
    }
    assert!(seen.iter().all(|s| *s), "{seen:?}");
    // Past the end it stays at the end.
    assert_eq!(app.confirm_scroll, max);

    // Anything else still answers: the default is No.
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.confirm.is_none());
    assert_eq!(app.confirm_scroll, 0);
}

/// A confirmation that fits has no scrolling, and an arrow key still cancels it
/// (the default is No), as it always did.
#[test]
fn an_arrow_cancels_a_confirmation_that_has_nothing_to_scroll() {
    use crate::app::{ConfirmAction, Pending};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = small_app();
    app.mode = Mode::Confirm;
    app.confirm = Some(Pending {
        prompt: "Stash changes in 1 repo?".to_string(),
        action: ConfirmAction::BulkStash(vec![RepoId("payments".to_string())]),
    });
    render_to_string(&app, 100, 24);
    assert_eq!(app.confirm_max.get(), 0);
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.mode, Mode::Normal);
    assert!(app.confirm.is_none());
}

#[test]
fn snapshot_command_run_running() {
    use crate::app::{CommandRun, RunResult};
    let mut app = small_app();
    app.mode = Mode::CommandRun;
    app.run = Some(CommandRun::new(
        1,
        "git status -s".to_string(),
        vec![
            RunResult {
                id: RepoId("payments".to_string()),
                name: "payments".to_string(),
                state: RunState::Done {
                    code: 0,
                    stdout: " M src/lib.rs\n?? notes.txt\n".to_string(),
                    stderr: String::new(),
                },
            },
            RunResult {
                id: RepoId("web-app".to_string()),
                name: "web-app".to_string(),
                state: RunState::Running,
            },
            RunResult {
                id: RepoId("auth-service".to_string()),
                name: "auth-service".to_string(),
                state: RunState::Running,
            },
        ],
    ));
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

#[test]
fn snapshot_command_run_finished() {
    use crate::app::{CommandRun, RunResult};
    let mut app = small_app();
    app.mode = Mode::CommandRun;
    let mut run = CommandRun::new(
        2,
        "cargo test".to_string(),
        vec![
            RunResult {
                id: RepoId("payments".to_string()),
                name: "payments".to_string(),
                state: RunState::Done {
                    code: 0,
                    stdout: "test result: ok. 12 passed\n".to_string(),
                    stderr: String::new(),
                },
            },
            RunResult {
                id: RepoId("web-app".to_string()),
                name: "web-app".to_string(),
                state: RunState::Done {
                    code: 1,
                    stdout: "running 3 tests\n".to_string(),
                    stderr: "test cart::total failed\nerror: 1 test failed".to_string(),
                },
            },
        ],
    );
    run.focus = 1; // the failing repo, so its stderr shows
    app.run = Some(run);
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// The help overlay: the marks and the whole keymap.
#[test]
fn snapshot_help() {
    let mut app = small_app();
    app.mode = Mode::Help;
    // Tall enough that the whole help fits, so the box collapses to its
    // content (no trailing whitespace) rather than being capped + clipped.
    insta::assert_snapshot!(render_to_string(&app, 120, 50));
}

/// Every key the help overlay promises has to fit on a 45-row terminal too.
#[test]
fn the_help_fits_a_45_row_terminal() {
    let mut app = small_app();
    app.mode = Mode::Help;
    let screen = render_to_string(&app, 120, 45);
    assert!(screen.contains("config:"), "the last help line is cut off");
}

#[test]
fn snapshot_standup() {
    use crate::app::StandupView;
    use cohors_core::{StandupCommit, StandupWindow};
    let mut app = small_app();
    app.mode = Mode::Standup;
    app.standup_window = StandupWindow::Week;
    // payments (most active) sorts first; its commits overflow the pane,
    // so the scrollbar renders.
    let mut commits = Vec::new();
    for i in 0..24 {
        commits.push(StandupCommit {
            repo: "payments".into(),
            short_id: format!("aa{i:05}"),
            summary: format!("feat: payments work item {i}"),
            timestamp: NOW - (i as i64) * 3600,
        });
    }
    for i in 0..5 {
        commits.push(StandupCommit {
            repo: "web-app".into(),
            short_id: format!("bb{i:05}"),
            summary: format!("fix: web-app bug {i}"),
            timestamp: NOW - (i as i64) * 7200,
        });
    }
    let mut view = StandupView::new(commits);
    // Focus the commits with the cursor deep in the list, so the highlight
    // and contextual scroll (the list follows the cursor) are exercised.
    view.commits_focused = true;
    view.commit_cursor = 20;
    app.standup = Some(view);
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// On a narrow terminal the standup's two panes stack (Repos box on top,
/// commits box below) instead of sitting side-by-side.
#[test]
fn snapshot_standup_narrow_stacked() {
    use crate::app::StandupView;
    use cohors_core::{StandupCommit, StandupWindow};
    let mut app = small_app();
    app.mode = Mode::Standup;
    app.standup_window = StandupWindow::Week;
    let mut commits = Vec::new();
    for i in 0..8 {
        commits.push(StandupCommit {
            repo: "payments".into(),
            short_id: format!("aa{i:05}"),
            summary: format!("feat: payments work item {i}"),
            timestamp: NOW - (i as i64) * 3600,
        });
    }
    for i in 0..3 {
        commits.push(StandupCommit {
            repo: "web-app".into(),
            short_id: format!("bb{i:05}"),
            summary: format!("fix: web-app bug {i}"),
            timestamp: NOW - (i as i64) * 7200,
        });
    }
    app.standup = Some(StandupView::new(commits));
    insta::assert_snapshot!(render_to_string(&app, 50, 24));
}

#[test]
fn snapshot_standup_collecting() {
    let mut app = small_app();
    app.mode = Mode::Standup;
    app.standup = None;
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

#[test]
fn snapshot_launchpad() {
    let mut app = small_app();
    app.mode = Mode::Launchpad;
    let (entries, board) = cohors_core::launchpad::demo();
    app.launchpad = Some(crate::app::LaunchpadView::new(entries, board));
    insta::assert_snapshot!(render_to_string(&app, 110, 34));
}

#[test]
fn snapshot_launchpad_loading() {
    let mut app = small_app();
    app.mode = Mode::Launchpad;
    app.launchpad = None;
    insta::assert_snapshot!(render_to_string(&app, 100, 24));
}

/// Enter on a repository in the tasks card opens the launchpad at that
/// repository's block, not at the top.
#[test]
fn the_launchpad_can_open_on_a_repository() {
    let (entries, board) = cohors_core::launchpad::demo();
    let with_tasks: Vec<String> = entries
        .iter()
        .filter(|e| !e.open_tasks().is_empty())
        .map(|e| e.name.clone())
        .collect();
    let view = crate::app::LaunchpadView::new(entries, board);
    let lines: Vec<usize> = with_tasks
        .iter()
        .map(|name| launchpad_line_of(&view, name).expect("a block for every repo with tasks"))
        .collect();
    // Blocks come one after another, further down each time.
    assert!(lines.windows(2).all(|pair| pair[0] < pair[1]), "{lines:?}");
    assert_eq!(launchpad_line_of(&view, "no-such-repository"), None);
}

/// The header leads with the root holding the most repos, and ties (or no
/// matching repos) keep the first configured root.
#[test]
fn header_roots_lead_with_the_busiest_root() {
    let repo_at = |name: &str, path: &str| {
        let mut r = snap(
            name,
            Branch::Named("main".into()),
            None,
            (0, 0, 0),
            0,
            None,
            None,
        );
        r.path = Some(camino::Utf8PathBuf::from(path));
        r
    };

    let mut app = App::new(
        vec!["/srv/projects".to_string(), "/srv/work".to_string()],
        "cfg".to_string(),
    );
    // More repos under the second root → it leads; the other is "+1 more".
    app.repos = vec![
        repo_at("a", "/srv/projects/a"),
        repo_at("b", "/srv/work/b"),
        repo_at("c", "/srv/work/c"),
    ];
    assert_eq!(overview::header_roots(&app), "/srv/work (+1 more)");

    // A tie (here, no repo under either root) keeps the first configured root.
    app.repos = vec![repo_at("x", "/elsewhere/x")];
    assert_eq!(overview::header_roots(&app), "/srv/projects (+1 more)");
}

// ── Panels: the look with colour ─────────────────────────────────────────────

/// The screen with cards as filled panels, which is what a colour terminal
/// gets (the other tests draw line frames so they can measure them).
fn draw_panels(app: &App, w: u16, h: u16) -> Terminal<TestBackend> {
    let theme = Theme::new(app.icons, app.dark, true).with_panels();
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| render_with(f, app, NOW, &theme)).unwrap();
    terminal
}

/// Panels change what cards are made of and nothing else: every word is where
/// the line-framed layout puts it, no frame lines are left, each card's title
/// sits on a band in its own colour, and the focused card's band is the loud one.
#[test]
fn panels_keep_the_layout_and_colour_each_section() {
    use ratatui::style::Color;
    let mut app = fleet_app();
    app.dark = true;
    let panels = draw_panels(&app, 119, 53);
    let lines = draw(&app, 119, 53, true);

    // Same text in the same cells, once the frames are taken out of both.
    let strip = |text: String| -> String {
        text.chars()
            .map(|c| {
                if "╭╮╰╯│─▄▀".contains(c) {
                    ' '
                } else {
                    c
                }
            })
            .collect()
    };
    assert_eq!(strip(buffer_text(&panels)), strip(buffer_text(&lines)));
    assert!(!buffer_text(&panels).contains('│'));

    // The five title bands are five different colours.
    let band = |title: &[&str], word: &str| cell_at(&panels, title, word).bg;
    let bands = [
        band(&["Do next"], "Do next"),
        band(&["Work at risk", "6"], "Work at risk"),
        band(&["Open tasks", "Commits, last"], "Open tasks"),
        band(&["Open tasks", "Commits, last"], "Commits, last"),
        band(&["Repositories", "12"], "Repositories"),
    ];
    for (i, colour) in bands.iter().enumerate() {
        assert!(matches!(colour, Color::Rgb(..)), "band {i} is not filled");
        assert!(!bands[..i].contains(colour), "band {i} repeats a colour");
    }

    // "Do next" has the focus when the dashboard opens: its band is the
    // section's full colour, and moving the focus hands that to another card.
    let purple = Color::Rgb(0xB5, 0x5C, 0xA4);
    assert_eq!(bands[0], purple);
    app.focus = Card::AtRisk;
    let moved = draw_panels(&app, 119, 53);
    assert_ne!(cell_at(&moved, &["Do next"], "Do next").bg, purple);
    assert_eq!(
        cell_at(&moved, &["Work at risk", "6"], "Work at risk").bg,
        Color::Rgb(0xD9, 0x77, 0x6E)
    );
}

/// An overlay is a panel too, with its title on the colour of the section it
/// belongs to (the launchpad is the tasks card's sage).
#[test]
fn an_overlay_is_a_panel_in_its_sections_colour() {
    use ratatui::style::Color;
    let mut app = fleet_app();
    app.dark = true;
    app.mode = Mode::Help;
    let help = draw_panels(&app, 119, 53);
    let text = buffer_text(&help);
    assert!(!text.contains('║') && !text.contains('╔'), "{text}");
    assert_eq!(
        cell_at(&help, &["Help"], "Help").bg,
        Color::Rgb(0xB5, 0x5C, 0xA4)
    );
}

/// A card lists its keys only while it has the focus, because that is the
/// only time they work.
#[test]
fn a_card_lists_its_keys_only_while_it_has_the_focus() {
    let mut app = fleet_app();
    let text = render_to_string(&app, 119, 53);
    assert!(!text.contains("as markdown"));
    assert!(!text.contains("pull   P"));
    // The keys that work everywhere are on the key bar.
    let keys = text.lines().last().unwrap().to_string();
    assert!(keys.contains("standup") && keys.contains("tasks"), "{keys}");

    app.focus = Card::Commits;
    assert!(render_to_string(&app, 119, 53).contains("as markdown"));
    app.focus = Card::Repos;
    assert!(render_to_string(&app, 119, 53).contains("pull   P"));
}

#[test]
fn every_update_state_shows_in_the_header() {
    use cohors_core::update::UpdateState;
    let states = [
        UpdateState::Available {
            version: "0.7.1".into(),
            command: "npm i -g @cohors/cli@latest".into(),
        },
        UpdateState::Installing {
            version: "0.7.1".into(),
        },
        UpdateState::Ready {
            version: "0.7.1".into(),
        },
        UpdateState::Failed {
            version: "0.7.1".into(),
            command: "pip install -U cohors".into(),
            reason: "no matching distribution".into(),
        },
    ];
    for state in states {
        let mut app = small_app();
        app.update = Some(state.clone());
        // `R` restarts exactly when the header names it.
        assert_eq!(
            app.update_ready(),
            state.notice_in_dashboard().contains("(R)"),
            "{state:?}"
        );
        // Both headers: the card on a tall screen, one line on a short one.
        for (height, header_rows) in [(40, 5), (14, 1)] {
            let text = render_to_string(&app, 170, height);
            let header: String = text.lines().take(header_rows).collect();
            assert!(
                header.contains(&state.notice_in_dashboard()),
                "{state:?} not in the header at height {height}:\n{text}"
            );
            // The rest of the dashboard still draws.
            assert!(
                text.contains("Do next"),
                "{state:?} blanked the dashboard at height {height}:\n{text}"
            );
        }
    }
}

/// One step with a long title (the worktree one) used to widen the title
/// column for every row, cutting each row's reason. The column now fits the
/// other titles, and the long one runs on in its own row.
#[test]
fn one_long_step_does_not_cut_every_other_steps_reason() {
    let screen = render_to_string(&fleet_app(), 119, 53);
    // The other steps say why in full...
    for whole in [
        "Nothing else is known about legacy-billing.",
        "In 6 repositories. Largest: web-app with 7.",
    ] {
        assert!(screen.contains(whole), "{whole:?} was cut:\n{screen}");
    }
    // ...and the long step is not cut to make room for them.
    let long = "Back up 6 commits and 3 uncommitted files sitting in 2 worktrees";
    let row = screen
        .lines()
        .find(|line| line.contains(long))
        .unwrap_or_else(|| panic!("the long title was cut:\n{screen}"));
    // Its own reason follows in what is left of the row.
    assert!(row.contains("A worktree is easy to forget"), "{row}");
    // The reasons of the other rows start in one column.
    let starts: Vec<usize> = [
        "Nothing else is known",
        "They exist only on",
        "In 6 repositories",
    ]
    .iter()
    .map(|why| {
        let line = screen.lines().find(|l| l.contains(why)).unwrap();
        line.chars().count() - line[line.find(why).unwrap()..].chars().count()
    })
    .collect();
    assert!(
        starts.windows(2).all(|pair| pair[0] == pair[1]),
        "{starts:?}"
    );
}

/// A repository with several reasons used to push its path off the bottom of
/// the signals card. The card closes up instead: every reason, the last
/// commit and the path are all there.
#[test]
fn the_signals_card_keeps_the_path_when_there_are_many_reasons() {
    let mut app = detail_app();
    app.selected = app
        .view()
        .iter()
        .position(|row| app.repos[row.index].name == "web-app")
        .expect("the sample fleet has web-app");
    let screen = render_to_string(&app, 119, 40);
    for want in [
        // Four reasons, where two used to be the most that left room.
        "6 commits not pushed in 2 worktr",
        "3 uncommitted files in worktree",
        "5 commits behind",
        "7 uncommitted files",
        "last commit",
        "wip: cart drawer animation",
        "~/code/web-app",
    ] {
        assert!(screen.contains(want), "missing {want:?} in:\n{screen}");
    }
    // payments has two reasons: its card keeps the roomy layout, the label
    // on a line of its own above the value.
    let roomy = render_to_string(&detail_app(), 119, 40);
    let label = roomy
        .lines()
        .position(|line| line.contains("path") && !line.contains("~/code/"))
        .expect("a line with the label alone");
    assert!(
        roomy
            .lines()
            .nth(label + 1)
            .unwrap()
            .contains("~/code/payments"),
        "{roomy}"
    );
}

/// The list has no header, so its key bar carries the notice: at the right
/// end, where an action's result goes, and only when the keys keep their room.
#[test]
fn the_list_says_a_newer_cohors_is_out_on_its_key_bar() {
    use cohors_core::update::UpdateState;
    let ready = UpdateState::Ready {
        version: "0.9.0".into(),
    };
    let notice = ready.notice_in_dashboard();
    let last_row = |text: &str| text.lines().last().unwrap().to_string();

    let mut app = detail_app();
    assert!(!last_row(&render_to_string(&app, 119, 40)).contains("0.9.0"));
    app.update = Some(ready);
    let keys = last_row(&render_to_string(&app, 119, 40));
    assert!(keys.trim_end().ends_with(&notice), "{keys}");
    // Every key is still there.
    for label in [
        "move",
        "full detail",
        "next card",
        "command",
        "help",
        "quit",
    ] {
        assert!(keys.contains(label), "{label} left the key bar: {keys}");
    }
    // An action's result is the more urgent thing to say.
    app.status = Some("pulled payments".into());
    let keys = last_row(&render_to_string(&app, 119, 40));
    assert!(
        keys.contains("pulled payments") && !keys.contains("0.9.0"),
        "{keys}"
    );
    app.status = None;
    // Too narrow for the keys and the notice: the keys win.
    let narrow = last_row(&render_to_string(&app, 80, 40));
    assert!(
        !narrow.contains("0.9.0") && narrow.contains("quit"),
        "{narrow}"
    );
    // A notice longer than the room (a source build's command) is cut, and
    // still says which version.
    app.update = Some(UpdateState::Available {
        version: "0.9.0".into(),
        command: "cargo install --git https://github.com/rushirb2001/cohors cohors".into(),
    });
    let cut = last_row(&render_to_string(&app, 119, 40));
    assert!(
        cut.contains("Update available: 0.9.0") && cut.trim_end().ends_with('…'),
        "{cut}"
    );
    assert!(cut.contains("quit") && cut.contains("full detail"), "{cut}");
    app.update = Some(UpdateState::Ready {
        version: "0.9.0".into(),
    });
    // The plain-text tier gets plain characters (its keys are spelled out,
    // so it needs a wider screen to fit both).
    let plain = last_row(&render_plain(&app, 140, 40));
    assert!(
        plain.contains("Updated to 0.9.0 - restart to use it (R)"),
        "{plain}"
    );
    assert!(plain.is_ascii(), "{plain}");
    // The overview says it in its header, and only there.
    app.screen = Screen::Overview;
    let overview = render_to_string(&app, 170, 40);
    assert_eq!(overview.matches(&notice).count(), 1, "{overview}");
    assert!(!last_row(&overview).contains("0.9.0"), "{overview}");
}

// ── The mouse ────────────────────────────────────────────────────────────────
//
// Each test draws a real frame, takes the position of what it clicks from
// where that frame drew it, checks the text there is what a user would aim
// at, and clicks it.

mod mouse {
    use super::*;
    use crate::mouse::Target;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use ratatui::layout::Position;

    /// Draw `app` at 120×40 and return the frame.
    fn frame(app: &App) -> Terminal<TestBackend> {
        draw(app, 120, 40, true)
    }

    /// The text the frame shows over `area`'s first row.
    fn text_at(terminal: &Terminal<TestBackend>, area: Rect) -> String {
        let buf = terminal.backend().buffer();
        (area.x..area.x + area.width)
            .filter_map(|x| buf.cell((x, area.y)).map(|c| c.symbol().to_string()))
            .collect()
    }

    fn area_of(app: &App, target: Target) -> Rect {
        let hits = app.hits.borrow();
        hits.iter()
            .find(|hit| hit.target == target)
            .unwrap_or_else(|| panic!("{target:?} was not drawn: {hits:?}"))
            .area
    }

    /// Where entry `index` of `card`'s list was drawn.
    fn row_of(app: &App, card: Card, index: usize) -> Rect {
        let card = area_of(app, Target::Card(card));
        let hits = app.hits.borrow();
        hits.iter()
            .find(|hit| {
                hit.target == Target::Row(index)
                    && card.contains(Position::new(hit.area.x, hit.area.y))
            })
            .expect("the row was drawn in the card")
            .area
    }

    /// A click in the middle of `area`'s first row.
    fn click(app: &mut App, area: Rect) -> Option<KeyEvent> {
        app.on_click(area.x + area.width / 2, area.y)
    }

    fn click_row(app: &mut App, card: Card, index: usize) -> Option<KeyEvent> {
        let area = row_of(app, card, index);
        click(app, area)
    }

    fn click_on(app: &mut App, target: Target) -> Option<KeyEvent> {
        let area = area_of(app, target);
        click(app, area)
    }

    fn key(code: KeyCode) -> Option<KeyEvent> {
        Some(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn a_click_on_any_card_gives_it_the_focus() {
        let mut app = fleet_app();
        for card in [
            Card::Repos,
            Card::Commits,
            Card::Tasks,
            Card::AtRisk,
            Card::DoNext,
        ] {
            frame(&app);
            // Its title row, where the number is.
            let title = area_of(&app, Target::Card(card));
            assert_eq!(app.on_click(title.x + 3, title.y), None);
            assert_eq!(app.focus, card);
        }
    }

    #[test]
    fn a_click_on_a_row_moves_the_cursor_there_and_a_second_opens_it() {
        let mut app = fleet_app();
        assert_eq!(app.focus, Card::DoNext);
        let screen = frame(&app);
        let row = row_of(&app, Card::AtRisk, 1);
        let name = text::safe(&app.at_risk()[1].name);
        assert!(
            text_at(&screen, row).contains(&name),
            "{}",
            text_at(&screen, row)
        );

        // The first click focuses the card and puts the cursor on the row.
        assert_eq!(click(&mut app, row), None);
        assert_eq!((app.focus, app.cursors.risk), (Card::AtRisk, 1));
        // The second, on the row under the cursor, opens it: Enter.
        frame(&app);
        assert_eq!(click_row(&mut app, Card::AtRisk, 1), key(KeyCode::Enter));
    }

    #[test]
    fn a_click_on_a_table_row_selects_that_repository() {
        let mut app = fleet_app();
        let screen = frame(&app);
        let row = row_of(&app, Card::Repos, 3);
        let name = text::safe(&app.repos[app.view()[3].index].name);
        assert!(
            text_at(&screen, row).contains(&name),
            "{}",
            text_at(&screen, row)
        );
        assert_eq!(click(&mut app, row), None);
        assert_eq!((app.focus, app.selected), (Card::Repos, 3));
    }

    #[test]
    fn a_click_on_a_key_hint_presses_that_key() {
        let mut app = fleet_app();
        let screen = frame(&app);
        let help = area_of(&app, Target::Key(KeyCode::Char('?')));
        assert_eq!(text_at(&screen, help), "?  help");
        assert_eq!(click(&mut app, help), key(KeyCode::Char('?')));

        // A focused card's own hints, on its bottom border.
        app.focus = Card::AtRisk;
        let screen = frame(&app);
        let fetch = area_of(&app, Target::Key(KeyCode::Char('f')));
        assert_eq!(text_at(&screen, fetch), "f  fetch");
        assert_eq!(click(&mut app, fetch), key(KeyCode::Char('f')));
        // A hint for more than one key (`1-5`) is not a button.
        assert!(text_at(&screen, area_of(&app, Target::Card(Card::DoNext))).contains('1'));
    }

    #[test]
    fn the_tip_keys_are_buttons() {
        let mut app = fleet_app();
        app.tips = setup_tips();
        let screen = frame(&app);
        let copy = area_of(&app, Target::Key(KeyCode::Char('i')));
        let hide = area_of(&app, Target::Key(KeyCode::Char('x')));
        assert_eq!(text_at(&screen, copy), "i copy");
        assert_eq!(text_at(&screen, hide), "x hide");
        assert_eq!(click(&mut app, hide), key(KeyCode::Char('x')));
    }

    #[test]
    fn on_the_detail_view_a_click_selects_a_row_or_focuses_a_card() {
        let mut app = fleet_app();
        app.screen = Screen::Repos;
        frame(&app);
        assert_eq!(click_on(&mut app, Target::Pane(Pane::Signals)), None);
        assert_eq!(app.pane, Pane::Signals);

        frame(&app);
        assert_eq!(click_row(&mut app, Card::Repos, 2), None);
        assert_eq!((app.pane, app.selected), (Pane::List, 2));
        frame(&app);
        assert_eq!(click_row(&mut app, Card::Repos, 2), key(KeyCode::Enter));
    }

    #[test]
    fn an_open_overlay_takes_the_clicks_and_help_closes_on_one() {
        let mut app = fleet_app();
        app.mode = Mode::Help;
        frame(&app);
        assert_eq!(app.on_click(5, 5), key(KeyCode::Esc));

        // Behind any other overlay the cards do not answer: a click outside
        // the overlay's box closes it instead (the standup closes with `q`).
        let mut app = fleet_app();
        frame(&app);
        let row = row_of(&app, Card::AtRisk, 1);
        app.mode = Mode::Standup;
        app.show_standup(cohors_core::demo::standup(NOW));
        frame(&app);
        let standup = area_of(&app, Target::Overlay);
        assert!(
            !standup.contains(Position::new(row.x, row.y)),
            "{standup:?}"
        );
        // Its left end, outside the box.
        assert_eq!(app.on_click(row.x, row.y), key(KeyCode::Char('q')));
        assert_eq!((app.focus, app.cursors.risk), (Card::DoNext, 0));
    }

    #[test]
    fn a_confirmation_is_cancelled_by_a_click_outside_never_accepted() {
        let mut app = fleet_app();
        app.focus = Card::Repos;
        app.on_key(KeyEvent::new(KeyCode::Char('S'), KeyModifiers::NONE));
        assert_eq!(app.mode, Mode::Confirm);
        frame(&app);
        assert_eq!(app.on_click(0, 0), key(KeyCode::Esc));
        // Its own buttons: `y confirm` and `N / Esc cancel` in its footer.
        let screen = frame(&app);
        let yes = area_of(&app, Target::Key(KeyCode::Char('y')));
        assert_eq!(text_at(&screen, yes), "y confirm");
        let no = area_of(&app, Target::Key(KeyCode::Esc));
        assert_eq!(text_at(&screen, no), "N / Esc cancel");
    }

    #[test]
    fn in_the_standup_a_click_picks_a_repository_or_a_commit() {
        let mut app = fleet_app();
        app.mode = Mode::Standup;
        app.show_standup(cohors_core::demo::standup(NOW));
        let screen = frame(&app);
        let view = app.standup.as_ref().unwrap();
        assert!(view.groups.len() > 1, "the demo standup has several repos");
        let second = view.groups[1].0.clone();
        let side = area_of(&app, Target::Side(1));
        assert!(
            text_at(&screen, side).contains(&second),
            "{}",
            text_at(&screen, side)
        );
        assert_eq!(click(&mut app, side), None);
        assert_eq!(app.standup.as_ref().unwrap().focus, 1);

        frame(&app);
        assert_eq!(click_on(&mut app, Target::Row(1)), None);
        let view = app.standup.as_ref().unwrap();
        assert!(view.commits_focused && view.commit_cursor == 1);
        // `y copy` in the footer is a button.
        let screen = frame(&app);
        let copy = area_of(&app, Target::Key(KeyCode::Char('y')));
        assert_eq!(text_at(&screen, copy), "y copy");
    }

    #[test]
    fn a_picker_row_is_chosen_by_one_click_and_taken_by_a_second() {
        use crate::app::{OpenWith, Opener};
        let mut app = fleet_app();
        app.open_with = Some(OpenWith::new(
            vec![
                Opener::Editor {
                    command: "code".into(),
                    label: "VS Code".into(),
                },
                Opener::Reveal,
                Opener::Lazygit,
            ],
            None,
        ));
        app.mode = Mode::OpenWith;
        let screen = frame(&app);
        let row = area_of(&app, Target::Row(1));
        assert!(text_at(&screen, row).contains("Reveal in file manager"));
        assert_eq!(click(&mut app, row), None);
        assert_eq!(app.open_with.as_ref().unwrap().cursor, 1);
        frame(&app);
        assert_eq!(click_on(&mut app, Target::Row(1)), key(KeyCode::Enter));
    }

    #[test]
    fn the_wheel_scrolls_a_repositorys_detail() {
        use crate::app::DetailView;
        let mut app = fleet_app();
        let repo = &app.repos[0];
        let mut view = DetailView::new(repo.id.clone(), repo.name.clone());
        view.detail = Some(cohors_core::demo::detail(NOW));
        app.detail = Some(view);
        app.mode = Mode::Detail;
        draw(&app, 120, 20, true); // short, so the detail scrolls
        let wheel = MouseEvent {
            kind: MouseEventKind::ScrollUp, // reversed: moves down
            column: 60,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(wheel);
        // Three lines a notch (the demo detail is taller than this screen).
        assert_eq!(app.detail.as_ref().unwrap().scroll, 3);
    }

    #[test]
    fn the_wheel_scrolls_the_card_under_the_pointer() {
        let mut app = fleet_app();
        frame(&app);
        let row = row_of(&app, Card::Repos, 0);
        let wheel = |kind| MouseEvent {
            kind,
            column: row.x + 2,
            row: row.y,
            modifiers: KeyModifiers::NONE,
        };
        // Reversed, as on a trackpad: scrolling up moves down the list.
        assert_eq!(app.on_mouse(wheel(MouseEventKind::ScrollUp)), None);
        assert_eq!((app.focus, app.selected), (Card::Repos, 1));
        app.on_mouse(wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.selected, 0);
    }
}

// ── First-run tips ───────────────────────────────────────────────────────────

/// Every key a first-run tip names does something in the dashboard, on the
/// overview or the detail view: a tip never teaches a key that is not there.
#[test]
fn every_key_a_first_run_tip_names_works() {
    use crate::app::Cmd;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    for tip in cohors_core::suggest::learn_tips()
        .into_iter()
        .filter(|t| !t.copyable())
    {
        let code = match tip.command.as_str() {
            "enter" => KeyCode::Enter,
            "space" => KeyCode::Char(' '),
            // A range of keys and the mouse have tests of their own.
            "1-5" | "" => continue,
            one if one.chars().count() == 1 => KeyCode::Char(one.chars().next().unwrap()),
            other => panic!("a first-run tip names an unknown key: {other}"),
        };
        let works = [Screen::Overview, Screen::Repos].into_iter().any(|screen| {
            [Card::Repos, Card::AtRisk, Card::DoNext]
                .into_iter()
                .any(|card| {
                    let mut app = fleet_app();
                    app.screen = screen;
                    app.focus = card;
                    let before = (app.mode, app.screen, app.focus, app.selection.len());
                    let cmd = app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
                    cmd != Cmd::None
                        || before != (app.mode, app.screen, app.focus, app.selection.len())
                })
        });
        assert!(works, "{:?} names a key that does nothing", tip.tip);
    }
}

/// A first-run tip about the dashboard's keys: no command to copy, so no
/// `i`; `x` moves on to the next one.
#[test]
fn a_first_run_tip_shows_its_keys_and_offers_the_next() {
    use crate::mouse::Target;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = fleet_app();
    app.tips = cohors_core::suggest::learn_tips();
    app.tips.drain(..2); // the third: filtering, `/`
    let text = render_to_string(&app, 120, 40);
    let line = text
        .lines()
        .find(|l| l.contains("Tip"))
        .expect("a tip line");
    assert!(
        line.contains("Tip  Filter the repositories by name as you type: press /"),
        "{line}"
    );
    assert!(line.trim_end().ends_with("x next"), "{line}");
    assert!(!line.contains("i copy"), "{line}");
    let hits = app.hits.borrow().clone();
    assert!(
        hits.iter()
            .any(|h| h.target == Target::Key(KeyCode::Char('x')))
    );
    assert!(
        !hits
            .iter()
            .any(|h| h.target == Target::Key(KeyCode::Char('i')))
    );
    // `i` copies nothing here; `x` hides it and the next comes up.
    let press = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    assert_eq!(app.on_key(press('i')), crate::app::Cmd::None);
    assert_eq!(app.on_key(press('x')), crate::app::Cmd::HideTip);

    // A command tip can be copied.
    let mut app = fleet_app();
    app.tips = cohors_core::suggest::learn_tips()
        .into_iter()
        .filter(|t| t.copyable())
        .collect();
    let text = render_to_string(&app, 120, 40);
    let line = text.lines().find(|l| l.contains("Tip")).unwrap();
    assert!(
        line.contains(": cohors next") && line.contains("i copy"),
        "{line}"
    );
}

// ── Every screen at every size ───────────────────────────────────────────────

/// The dashboard in each of its states: both screens, the filter, and every
/// overlay with real (demo) content in it.
fn every_state() -> Vec<(&'static str, App)> {
    use crate::app::{
        CommandRun, DetailView, LaunchpadView, OpenWith, Opener, PushPick, RunResult, RunState,
    };
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |app: &mut App, code| {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    };
    let mut states = Vec::new();
    states.push(("overview", fleet_app()));
    let mut app = fleet_app();
    app.tips = setup_tips();
    states.push(("overview with a tip", app));
    let mut app = fleet_app();
    app.screen = Screen::Repos;
    states.push(("detail view", app));
    let mut app = fleet_app();
    press(&mut app, KeyCode::Char('/'));
    states.push(("filter", app));
    let mut app = fleet_app();
    press(&mut app, KeyCode::Char('?'));
    states.push(("help", app));
    let mut app = fleet_app();
    press(&mut app, KeyCode::Char(':'));
    states.push(("command line", app));
    let mut app = fleet_app();
    app.mode = Mode::Standup;
    app.show_standup(cohors_core::demo::standup(NOW));
    states.push(("standup", app));
    let mut app = fleet_app();
    let (entries, board) = cohors_core::launchpad::demo();
    app.launchpad = Some(LaunchpadView::new(entries, board));
    app.mode = Mode::Launchpad;
    states.push(("task board", app));
    let mut app = fleet_app();
    let repo = &app.repos[0];
    let mut view = DetailView::new(repo.id.clone(), repo.name.clone());
    view.detail = Some(cohors_core::demo::detail(NOW));
    app.detail = Some(view);
    app.mode = Mode::Detail;
    states.push(("repository detail", app));
    let mut app = fleet_app();
    let results = app
        .repos
        .iter()
        .take(6)
        .enumerate()
        .map(|(i, r)| RunResult {
            id: r.id.clone(),
            name: r.name.clone(),
            state: if i == 0 {
                RunState::Running
            } else {
                RunState::Done {
                    code: i32::from(i == 2),
                    stdout: "line one\nline two\nline three\n".repeat(4),
                    stderr: String::new(),
                }
            },
        })
        .collect();
    app.run = Some(CommandRun::new(
        1,
        "cargo test --all --quiet".into(),
        results,
    ));
    app.mode = Mode::CommandRun;
    states.push(("command run", app));
    let mut app = fleet_app();
    app.focus = Card::Repos;
    press(&mut app, KeyCode::Char('S'));
    states.push(("confirm", app));
    let mut app = fleet_app();
    app.open_with = Some(OpenWith::new(
        vec![
            Opener::Editor {
                command: "code".into(),
                label: "VS Code".into(),
            },
            Opener::Editor {
                command: "cursor".into(),
                label: "Cursor".into(),
            },
            Opener::Reveal,
            Opener::Lazygit,
        ],
        Some("code".into()),
    ));
    app.mode = Mode::OpenWith;
    states.push(("open with", app));
    let mut app = fleet_app();
    let branch = |name: &str, current, ahead| cohors_core::BranchInfo {
        name: name.into(),
        ahead,
        behind: 0,
        has_upstream: ahead > 0,
        is_current: current,
        last_commit: None,
    };
    app.push_pick = Some(PushPick {
        id: app.repos[0].id.clone(),
        name: app.repos[0].name.clone(),
        branches: vec![
            branch("main", true, 2),
            branch(
                "feat/a-rather-long-branch-name-for-narrow-screens",
                false,
                1,
            ),
            branch("fix/b", false, 0),
        ],
        cursor: 0,
    });
    app.mode = Mode::PushBranch;
    states.push(("push which branch", app));
    states
}

/// The sizes a dashboard really runs at: the smallest it draws, common
/// terminals and splits, and a big screen.
const SIZES: [(u16, u16); 12] = [
    (48, 12),
    (52, 16),
    (60, 18),
    (64, 20),
    (80, 24),
    (90, 30),
    (100, 26),
    (120, 40),
    (132, 43),
    (160, 50),
    (200, 60),
    (240, 70),
];

#[test]
#[ignore = "prints every state at the small sizes, for a person to look at"]
fn print_every_state_at_small_sizes() {
    for (name, app) in every_state() {
        for (w, h) in [(48, 12), (60, 18), (80, 24)] {
            println!("===== {name} at {w}x{h}\n{}", render_plain(&app, w, h));
        }
    }
}

/// Every screen and overlay draws at every size without panicking; every
/// overlay fits on the screen; and however narrow it gets, the way out (its
/// close or cancel key) is always shown whole in its footer, as a button.
#[test]
fn every_state_adapts_to_every_size() {
    use crate::mouse::Target;
    use ratatui::crossterm::event::KeyCode;
    for (name, app) in every_state() {
        for (w, h) in SIZES {
            let terminal = draw(&app, w, h, true);
            let hits = app.hits.borrow().clone();
            let Some(overlay) = hits.iter().find(|h| h.target == Target::Overlay) else {
                continue; // a screen, not an overlay
            };
            let frame = Rect::new(0, 0, w, h);
            assert_eq!(
                overlay.area.intersection(frame),
                overlay.area,
                "{name} at {w}x{h} spills off the screen"
            );
            let buf = terminal.backend().buffer();
            let text: String = (overlay.area.y..overlay.area.bottom())
                .flat_map(|y| {
                    (overlay.area.x..overlay.area.right())
                        .filter_map(move |x| buf.cell((x, y)).map(|c| c.symbol().to_string()))
                        .chain(std::iter::once("\n".to_string()))
                })
                .collect();
            if overlay.area.height >= 7 {
                assert!(
                    text.contains(" close") || text.contains(" cancel"),
                    "{name} at {w}x{h} lost its way out:\n{text}"
                );
                let way_out = [KeyCode::Esc, KeyCode::Char('q'), KeyCode::Char('?')];
                assert!(
                    hits.iter()
                        .any(|h| matches!(h.target, Target::Key(k) if way_out.contains(&k))),
                    "{name} at {w}x{h}: its close key is not a button"
                );
            }
        }
    }
}

/// A narrow screen: the repository detail is one column (its state, then its
/// commits), and the command run shows the focused repository's output with
/// which one of how many it is.
#[test]
fn snapshot_overlays_on_a_narrow_screen() {
    for (name, app) in every_state() {
        if matches!(name, "repository detail" | "command run" | "help") {
            insta::assert_snapshot!(
                format!("narrow_{}", name.replace(' ', "_")),
                render_to_string(&app, 56, 20)
            );
        }
    }
}

/// A help taller than the screen scrolls with the keys and the wheel, and
/// says so in its footer.
#[test]
fn the_help_scrolls_on_a_short_screen() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    let mut app = fleet_app();
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let before = render_to_string(&app, 80, 20);
    assert!(before.contains("↑/↓ scroll"), "{before}");
    app.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.on_mouse(MouseEvent {
        kind: MouseEventKind::ScrollUp, // reversed: moves down
        column: 40,
        row: 10,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.help_scroll, 4);
    assert_ne!(render_to_string(&app, 80, 20), before);
    // Closing starts it at the top again next time.
    app.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!((app.mode, app.help_scroll), (Mode::Normal, 0));
    // On a tall screen it fits, and says nothing about scrolling.
    app.on_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!render_to_string(&app, 200, 80).contains("↑/↓ scroll"));
}
