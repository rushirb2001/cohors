//! The leftovers screen: its keys as a state machine, its width, and every
//! view as a snapshot of the text a person sees (colour stripped, so a
//! snapshot shows the structure).

use cohors_core::detail::{CheckoutChanges, FileChange};
use cohors_core::leftovers::leftovers;
use cohors_core::model::{CommitMeta, LinkedWorktree, Upstream, WorktreeStatus};
use cohors_core::options::OptionKind;
use cohors_core::suggest::AgentSession;
use cohors_core::{Branch, RepoId, RepoSnapshot};

use super::*;
use crate::commands::look::{self, Look, Style};

const NOW: i64 = 1_800_000_000;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

// ── Made-up fleets ───────────────────────────────────────────────────────────

/// A repository `name` under `/home/me/code`, with or without a remote and no
/// worktrees yet.
fn repo(name: &str, remote: bool) -> RepoSnapshot {
    let mut r = cohors_core::demo::fleet(NOW).remove(0);
    r.id = RepoId(format!("/home/me/code/{name}"));
    r.name = name.to_string();
    r.path = Some(format!("/home/me/code/{name}").into());
    r.branch = Branch::Named("main".to_string());
    r.worktree = WorktreeStatus::default();
    r.operation = None;
    r.error = None;
    r.stash_count = 0;
    r.stash_latest = None;
    r.worktrees = Vec::new();
    r.branches = Vec::new();
    r.linked = None;
    r.remote_url = remote.then(|| format!("git@github.com:me/{name}.git"));
    r.upstream = remote.then(|| Upstream {
        name: "origin/main".to_string(),
        ahead: 0,
        behind: 0,
    });
    r.last_commit = Some(CommitMeta {
        short_id: "0a1b2c3".to_string(),
        author: "me".to_string(),
        timestamp: NOW - 14 * DAY,
        summary: "last commit".to_string(),
    });
    r
}

/// A worktree: `files` uncommitted (last changed `touched_ago` ago), `unpushed`
/// commits on no remote, newest commit `commit_ago` ago.
fn wt(
    name: &str,
    path: &str,
    branch: Option<&str>,
    files: u32,
    unpushed: u32,
    touched_ago: Option<i64>,
    commit_ago: i64,
) -> LinkedWorktree {
    LinkedWorktree {
        name: name.to_string(),
        path: path.into(),
        branch: match branch {
            Some(b) => Branch::Named(b.to_string()),
            None => Branch::Detached("9f8e7d6".to_string()),
        },
        status: WorktreeStatus {
            staged: 0,
            modified: files,
            untracked: 0,
            conflicted: 0,
        },
        unpushed,
        unpushed_unique: unpushed,
        last_commit: Some(CommitMeta {
            short_id: "abc1234".to_string(),
            author: "agent".to_string(),
            timestamp: NOW - commit_ago,
            summary: "wip".to_string(),
        }),
        touched: touched_ago.map(|ago| NOW - ago),
        locked: false,
        missing: false,
        upstream: None,
    }
}

/// A Claude Code conversation that ran in `cwd`, last active two hours ago.
fn claude_in(cwd: &str) -> AgentSession {
    AgentSession {
        runner: "claude-code".to_string(),
        id: "aaaa1111-2222-4333-8444-555566667777".to_string(),
        repo: "/home/me/code/web-app".to_string(),
        cwd: cwd.to_string(),
        branch: None,
        title: "build the cart drawer".to_string(),
        last_active: NOW - 2 * HOUR,
    }
}

/// What the fleet adapter would have read from a checkout that can be saved:
/// the agent's own commit subjects, and the files it changed. The title is the
/// conversation's, when one is known.
fn draft_basis(title: Option<String>) -> cohors_core::commit_message::Basis {
    cohors_core::commit_message::Basis {
        subjects: changes().commits.into_iter().map(|c| c.summary).collect(),
        title,
        paths: vec![
            "src/cart/Drawer.tsx".to_string(),
            "src/cart/drawer.css".to_string(),
        ],
    }
}

fn loaded(repos: &[RepoSnapshot], sessions: &[AgentSession]) -> Loaded {
    let mut found = leftovers(repos, sessions, NOW);
    // As `cohors_fleet::leftovers` does: every row that can commit carries the
    // message drafted for it.
    for row in found.behind.iter_mut().chain(found.here.iter_mut()) {
        let title = row.report.session.as_ref().map(|s| s.title.clone());
        row.report.attach_drafts(&draft_basis(title));
    }
    Loaded {
        leftovers: found,
        roots: vec!["~/code".to_string(), "~/work".to_string()],
        repos: 41,
        took_ms: 212,
    }
}

/// A fleet with all four makers and both groups: a Claude worktree with a
/// conversation on disk (hand back first), a Codex one on no branch, a
/// Cursor one with commits to push, a plain `git worktree` with nothing left,
/// and two repositories only on this laptop.
pub(crate) fn sample_loaded() -> Loaded {
    let mut web = repo("web-app", true);
    web.worktrees = vec![
        wt(
            "cart-drawer",
            "/home/me/code/web-app/.claude/worktrees/cart-drawer",
            Some("worktree-cart-drawer"),
            4,
            2,
            Some(3 * HOUR),
            3 * HOUR,
        ),
        wt(
            "old-spike",
            "/home/me/code/web-app-old-spike",
            Some("spike/old"),
            0,
            0,
            None,
            9 * DAY,
        ),
    ];
    let mut api = repo("api", true);
    api.worktrees = vec![
        wt(
            "fix-auth",
            "/home/me/.codex/worktrees/a1b2/fix-auth",
            None,
            1,
            0,
            Some(2 * DAY),
            2 * DAY,
        ),
        wt(
            "cursor-ui",
            "/home/me/.cursor/worktrees/api/cursor-ui",
            Some("cursor/ui-polish"),
            0,
            1,
            None,
            DAY,
        ),
    ];
    let mut notes = repo("notes", false);
    notes.last_commit.as_mut().unwrap().timestamp = NOW - 14 * DAY;
    let mut scratch = repo("scratch", false);
    scratch.worktree.modified = 2;
    scratch.last_commit.as_mut().unwrap().timestamp = NOW - 21 * DAY;
    let session = claude_in("/home/me/code/web-app/.claude/worktrees/cart-drawer");
    loaded(&[web, api, notes, scratch], &[session])
}

/// One worktree of a repository with a remote, and nothing else.
fn lone(w: LinkedWorktree, sessions: &[AgentSession]) -> Loaded {
    let mut api = repo("api", true);
    api.worktrees = vec![w];
    loaded(&[api], sessions)
}

fn changes() -> CheckoutChanges {
    let commit = |id: &str, ago: i64, summary: &str| CommitMeta {
        short_id: id.to_string(),
        author: "claude".to_string(),
        timestamp: NOW - ago,
        summary: summary.to_string(),
    };
    let file = |status: &str, path: &str, added: u32, removed: u32| FileChange {
        status: status.to_string(),
        path: path.to_string(),
        added,
        removed,
        binary: false,
        hidden: false,
    };
    CheckoutChanges {
        commits: vec![
            commit(
                "a1b2c3d",
                3 * HOUR,
                "feat(cart): drawer skeleton and open/close state",
            ),
            commit("e4f5a6b", 4 * HOUR, "chore: add the drawer styles"),
        ],
        more_commits: 0,
        files: vec![
            file(" M", "src/cart/Drawer.tsx", 42, 3),
            file("??", "src/cart/drawer.css", 18, 0),
            FileChange {
                binary: true,
                ..file("A ", "public/cart-empty.png", 0, 0)
            },
            FileChange {
                hidden: true,
                ..file("??", ".env", 1, 0)
            },
        ],
        more_files: 0,
        no_remote: false,
    }
}

/// A patch as git writes one: context lines start with a space.
fn patch() -> String {
    [
        "diff --git a/src/cart/Drawer.tsx b/src/cart/Drawer.tsx",
        "index 1111111..2222222 100644",
        "--- a/src/cart/Drawer.tsx",
        "+++ b/src/cart/Drawer.tsx",
        "@@ -1,5 +1,8 @@",
        " import { useCart } from './useCart';",
        "-export function Drawer() {",
        "+export function Drawer({ open }: { open: boolean }) {",
        "+  const cart = useCart();",
        "+  if (!open) return null;",
        "   return <aside className=\"drawer\" />;",
        " }",
    ]
    .join("\n")
}

// ── Driving it ───────────────────────────────────────────────────────────────

fn state(loaded: Loaded) -> State {
    State::new(loaded, NOW)
}

/// Press keys in turn, answering what the loop would for a read, and return the
/// last effect.
fn press(state: &mut State, keys: &[Key]) -> Effect {
    let mut last = Effect::None;
    for key in keys {
        last = state.key(*key);
        match &last {
            Effect::LoadChanges(item) => state.show_changes(*item, changes()),
            // As the loop does: a secret's contents are never read.
            Effect::LoadDiff { item, file } => {
                let text = if file.hidden { String::new() } else { patch() };
                state.show_diff(*item, file.clone(), &text, false);
            }
            _ => {}
        }
    }
    last
}

fn c(ch: char) -> Key {
    Key::Char(ch)
}

fn look_at(width: usize) -> Look {
    Look {
        style: Style::Panel,
        ascii: false,
        width,
    }
}

/// The screen as a person sees it, `width` columns wide on a 24-row terminal.
fn plain(state: &State, width: usize) -> String {
    look::with(look_at(width), || state.render(24, true).text())
}

fn kinds(l: &Leftover) -> Vec<OptionKind> {
    l.report.options.iter().map(|o| o.kind).collect()
}

// ── The list ─────────────────────────────────────────────────────────────────

#[test]
fn the_sample_has_four_places_and_two_only_here() {
    let l = sample_loaded().leftovers;
    assert_eq!(l.places(), 4);
    assert_eq!(l.here.len(), 2);
    // The Claude worktree with its conversation on disk leads with a hand back.
    let first = &l.behind[0];
    assert_eq!(first.report.target, "web-app/cart-drawer");
    assert_eq!(first.recommended_kind(), Some(OptionKind::HandBack));
    assert_eq!(first.report.maker.map(|m| m.label()), Some("Claude"));
    // All four makers are told by their own label.
    let makers: Vec<&str> = l
        .behind
        .iter()
        .filter_map(|x| x.report.maker.map(|m| m.label()))
        .collect();
    assert!(makers.contains(&"Codex") && makers.contains(&"Cursor") && makers.contains(&"git"));
}

#[test]
fn keys_move_the_cursor_and_open_the_views_in_order() {
    let mut s = state(sample_loaded());
    assert_eq!(s.cursor, 0);
    press(&mut s, &[c('j'), c('j')]);
    assert_eq!(s.cursor, 2);
    // It stops at the ends instead of wrapping.
    press(&mut s, &[Key::End, Key::Down, Key::Down]);
    assert_eq!(s.cursor, 5);
    press(&mut s, &[Key::Home, Key::Up]);
    assert_eq!(s.cursor, 0);
    // Enter reads what the row holds, then shows it.
    assert_eq!(s.key(Key::Enter), Effect::LoadChanges(0));
    s.show_changes(0, changes());
    assert!(matches!(s.view(), View::Changes(_)));
    // Esc goes back to the list.
    s.key(Key::Esc);
    assert!(matches!(s.view(), View::List));
}

#[test]
fn the_band_keys_of_the_list_are_the_ones_named() {
    let s = state(sample_loaded());
    assert_eq!(
        s.keys(),
        [
            ("enter", "see changes"),
            ("c", "options"),
            ("a", "clear all"),
            ("d", "dashboard"),
            ("q", "quit"),
        ]
    );
    // D and q leave: one for the dashboard, one for cohors.
    let mut s = state(sample_loaded());
    assert_eq!(s.key(c('d')), Effect::Exit(Exit::Dashboard));
    assert_eq!(s.key(c('q')), Effect::Exit(Exit::Quit));
    assert_eq!(s.key(Key::Esc), Effect::Exit(Exit::Quit));
    assert_eq!(s.key(Key::Interrupt), Effect::Exit(Exit::Quit));
}

#[test]
fn an_empty_list_offers_only_the_dashboard_and_quit() {
    let mut s = state(Loaded {
        leftovers: Default::default(),
        ..sample_loaded()
    });
    assert_eq!(s.keys(), [("d", "dashboard"), ("q", "quit")]);
    // Nothing to open, choose or clear.
    assert_eq!(s.key(Key::Enter), Effect::None);
    assert_eq!(s.key(c('c')), Effect::None);
    assert_eq!(s.key(c('a')), Effect::None);
    assert!(matches!(s.view(), View::List));
    assert!(s.notice.is_some(), "clear all says why it did nothing");
}

#[test]
fn only_here_rows_are_listed_but_not_cleared() {
    let mut s = state(sample_loaded());
    // The last two rows are the repositories only on this laptop.
    press(&mut s, &[Key::End]);
    assert_eq!(
        s.loaded.leftovers.get(s.cursor).unwrap().group,
        Group::OnlyHere
    );
    // They can be looked at and given options ...
    assert_eq!(s.key(Key::Enter), Effect::LoadChanges(5));
    // ... and "clear all" lists only what agents left behind.
    let mut s = state(sample_loaded());
    s.key(c('a'));
    let View::ClearAll(v) = s.view() else {
        panic!("clear all is open");
    };
    assert_eq!(v.entries.len(), 4);
    assert!(v.entries.iter().all(|e| e.item < 4));
}

// ── Changes and the diff ─────────────────────────────────────────────────────

#[test]
fn the_changes_view_opens_a_files_diff_and_a_commit_row_has_none() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter]);
    // The cursor starts on the first file, the thing Enter opens.
    let View::Changes(v) = s.view() else {
        panic!("changes is open");
    };
    assert_eq!(v.cursor, v.data.commits.len());
    assert_eq!(v.file().unwrap().path, "src/cart/Drawer.tsx");
    // Enter on a file asks for its diff, and shows it.
    let effect = s.key(Key::Enter);
    assert!(
        matches!(&effect, Effect::LoadDiff { item: 0, file } if file.path == "src/cart/Drawer.tsx")
    );
    s.show_diff(0, changes().files[0].clone(), &patch(), false);
    assert!(matches!(s.view(), View::Diff(_)));
    // Esc goes back to the changes, then to the list.
    s.key(Key::Esc);
    assert!(matches!(s.view(), View::Changes(_)));
    // Up to a commit: there is no diff to open for it, and it says so.
    press(&mut s, &[Key::Home]);
    assert_eq!(s.key(Key::Enter), Effect::None);
    assert!(s.notice.is_some());
    // `c` lists the options for the same item, from here too.
    s.key(c('c'));
    assert!(matches!(s.view(), View::Options(v) if v.item == 0));
    s.key(Key::Esc);
    s.key(Key::Esc);
    assert!(matches!(s.view(), View::List));
}

#[test]
fn a_diff_scrolls_and_never_past_its_end() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter, Key::Enter]);
    for _ in 0..40 {
        s.key(Key::Down);
    }
    let text = plain(&s, 96);
    // However far it was pushed, the last line of the diff is still on screen.
    assert!(text.contains(" }"), "{text}");
    s.key(Key::Home);
    assert!(plain(&s, 96).contains("Drawer.tsx"));
}

#[test]
fn a_tab_in_a_diff_line_becomes_four_spaces_not_nothing() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter]);
    // A Go-style patch: the body is indented with tabs, as git writes it.
    let tabbed = "@@ -1,2 +1,3 @@\n func main() {\n+\tfmt.Println(\"hi\")\n+\t\tnested()\n }";
    s.show_diff(0, changes().files[0].clone(), tabbed, false);
    let text = plain(&s, 96);
    // `safe` drops control characters, so the tabs had to be expanded first:
    // the indentation survives (a tab is four spaces, two tabs eight).
    assert!(text.contains("+    fmt.Println(\"hi\")"), "{text}");
    assert!(text.contains("+        nested()"), "{text}");
    assert!(!text.contains('\t'), "{text}");
}

// ── Options and the confirmation ─────────────────────────────────────────────

#[test]
fn an_option_asks_before_anything_runs_and_n_cancels() {
    let mut s = state(sample_loaded());
    // Row 1 is hand back; row 2 is the save.
    press(&mut s, &[c('c'), c('2')]);
    assert!(matches!(s.view(), View::Options(v) if v.cursor == 1));
    // Enter opens the confirmation; nothing runs yet.
    assert_eq!(s.key(Key::Enter), Effect::None);
    let View::Confirm(v) = s.view() else {
        panic!("a confirmation is open");
    };
    assert_eq!(v.option.kind, OptionKind::Save);
    // The first of the messages offered is the one drafted from the work.
    assert_eq!(v.message(), "feat(cart): build the cart drawer");
    assert_eq!(v.chosen, 0);
    // n goes back to the options, and Esc to the list.
    s.key(c('n'));
    assert!(matches!(s.view(), View::Options(_)));
    s.key(Key::Esc);
    assert!(matches!(s.view(), View::List));
}

#[test]
fn y_runs_exactly_the_listed_steps_with_the_message_as_edited() {
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('2'), Key::Enter]);
    // Edit the highlighted message: e, delete a word's worth, type, done.
    press(&mut s, &[c('e')]);
    assert!(matches!(s.view(), View::Confirm(v) if v.editing));
    for _ in 0.."drawer".len() {
        s.key(Key::Backspace);
    }
    for ch in "cart".chars() {
        s.key(Key::Char(ch));
    }
    s.key(Key::Enter);
    assert!(matches!(s.view(), View::Confirm(v) if !v.editing));
    let effect = s.key(c('y'));
    let Effect::Run(jobs) = effect else {
        panic!("y runs it: {effect:?}");
    };
    assert_eq!(jobs.len(), 1);
    let job = &jobs[0];
    assert_eq!(job.address, "web-app/cart-drawer");
    assert_eq!(job.message, "feat(cart): build the cart cart");
    // Its steps are the option's own, in order: nothing is added or re-decided.
    assert_eq!(
        job.option
            .steps
            .iter()
            .map(|x| x.verb.as_str())
            .collect::<Vec<_>>(),
        ["commit", "push"]
    );
    assert!(s.running());
    // Keys do nothing while it runs (nothing can stop it half way) ...
    assert_eq!(s.key(c('q')), Effect::None);
    assert!(s.running());
    // ... until Ctrl-C.
    assert_eq!(s.key(Key::Interrupt), Effect::Exit(Exit::Quit));
}

#[test]
fn a_save_without_a_message_does_not_run() {
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('2'), Key::Enter, c('e')]);
    for _ in 0..80 {
        s.key(Key::Backspace);
    }
    s.key(Key::Enter);
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(s.notice.as_deref().unwrap().contains("message"));
    // It opens the editor instead of running, so the next keys are the message.
    assert!(matches!(s.view(), View::Confirm(v) if v.editing));
}

/// Opens the confirmation of the sample's second option of its first row: the
/// save, with its three messages.
fn save_confirm() -> State {
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('2'), Key::Enter]);
    let View::Confirm(v) = s.view() else {
        panic!("a confirmation is open");
    };
    assert_eq!(v.option.kind, OptionKind::Save);
    s
}

#[test]
fn a_save_offers_the_draft_a_placeholder_and_a_blank_with_the_draft_chosen() {
    use cohors_core::commit_message::MessageKind;
    let s = save_confirm();
    let View::Confirm(v) = s.view() else {
        unreachable!()
    };
    assert_eq!(
        v.messages.iter().map(|m| m.kind).collect::<Vec<_>>(),
        [MessageKind::Drafted, MessageKind::Wip, MessageKind::Own]
    );
    assert_eq!(v.messages[0].message, "feat(cart): build the cart drawer");
    assert_eq!(
        v.messages[1].message,
        "wip: work left by Claude on worktree-cart-drawer"
    );
    assert_eq!(v.messages[2].message, "");
    assert_eq!(v.chosen, 0);
    // A hand back or an open commits nothing, so it offers no message.
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), Key::Enter]);
    assert!(matches!(s.view(), View::Confirm(v) if v.messages.is_empty()));
}

#[test]
fn up_and_down_and_digits_choose_the_message_a_yes_commits_with() {
    let mut s = save_confirm();
    press(&mut s, &[Key::Down]);
    assert!(matches!(s.view(), View::Confirm(v) if v.chosen == 1));
    // It stops at the ends.
    press(&mut s, &[Key::Down, Key::Down, Key::Up]);
    assert!(matches!(s.view(), View::Confirm(v) if v.chosen == 1));
    press(&mut s, &[c('1')]);
    assert!(matches!(s.view(), View::Confirm(v) if v.chosen == 0));
    // The placeholder, chosen, is what runs.
    press(&mut s, &[c('2')]);
    let Effect::Run(jobs) = s.key(c('y')) else {
        panic!("y runs it");
    };
    assert_eq!(
        jobs[0].message,
        "wip: work left by Claude on worktree-cart-drawer"
    );
}

#[test]
fn e_edits_the_highlighted_message_and_leaves_the_others_as_they_were() {
    let mut s = save_confirm();
    press(&mut s, &[c('2'), c('e'), c('!')]);
    s.key(Key::Enter);
    let View::Confirm(v) = s.view() else {
        unreachable!()
    };
    assert_eq!(
        v.messages[1].message,
        "wip: work left by Claude on worktree-cart-drawer!"
    );
    assert_eq!(v.messages[0].message, "feat(cart): build the cart drawer");
    assert!(!v.editing);
}

#[test]
fn write_my_own_starts_empty_and_a_yes_waits_for_what_is_typed() {
    let mut s = save_confirm();
    press(&mut s, &[c('3')]);
    // Nothing typed: a yes opens the editor, it does not run.
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(matches!(s.view(), View::Confirm(v) if v.editing));
    for ch in "fix: my words".chars() {
        s.key(Key::Char(ch));
    }
    s.key(Key::Enter);
    let Effect::Run(jobs) = s.key(c('y')) else {
        panic!("y runs it once there is a message");
    };
    assert_eq!(jobs[0].message, "fix: my words");
    // Enter on their own message opens the editor, as e does.
    let mut s = save_confirm();
    press(&mut s, &[c('3'), Key::Enter]);
    assert!(matches!(s.view(), View::Confirm(v) if v.editing));
}

#[test]
fn a_click_on_a_message_highlights_it_and_never_commits() {
    let mut s = save_confirm();
    assert_eq!(s.click_row(1), Effect::None);
    assert!(matches!(s.view(), View::Confirm(v) if v.chosen == 1));
    assert_eq!(
        s.click_row(1),
        Effect::None,
        "a second click does not run it"
    );
    assert!(matches!(s.view(), View::Confirm(_)));
}

#[test]
fn the_band_of_a_commit_confirmation_says_edit_message() {
    let s = save_confirm();
    assert_eq!(
        s.keys(),
        [("y", "yes, run it"), ("e", "edit message"), ("n", "no")]
    );
}

/// The sample's first row is the Claude worktree with a conversation on disk:
/// its options start with the hand-back. Opens that option's confirmation in
/// the terminal `launcher` stands for.
fn hand_back_confirm(launcher: Launcher) -> State {
    let mut s = state(sample_loaded());
    s.opens_in = launcher;
    press(&mut s, &[c('c'), Key::Enter]);
    let View::Confirm(v) = s.view() else {
        panic!("a confirmation is open");
    };
    assert_eq!(v.option.kind, OptionKind::HandBack);
    s
}

const THE_REQUEST: &str = "You left 4 uncommitted files and 2 unpushed commits on worktree-cart-drawer. Finish the work, commit it with a clear message, and push the branch. Do not force-push.";

#[test]
fn a_hand_back_says_where_it_opens_what_it_runs_and_what_it_asks() {
    let s = hand_back_confirm(Launcher::ITerm);
    // Enter opens it, e edits what it asks, esc goes back: nothing else.
    assert_eq!(
        s.keys(),
        [
            ("enter", "open"),
            ("e", "edit the request"),
            ("esc", "back")
        ]
    );
    let text = plain(&s, 96);
    for line in ["Opens in", "a new iTerm tab", "Runs", "Asks it to"] {
        assert!(text.contains(line), "{line} is missing: {text}");
    }
    assert!(
        text.contains("claude --resume aaaa1111-2222-4333-8444-555566667777"),
        "{text}"
    );
    // The request is the engine's, in words; the title of the conversation is
    // somebody else's text and is nowhere on the screen.
    assert!(
        text.contains("You left 4 uncommitted files and 2 unpushed"),
        "{text}"
    );
    assert!(!text.contains("build the cart drawer"), "{text}");
    assert!(!text.contains("later version"), "{text}");
}

#[test]
fn enter_hands_it_back_with_the_request_that_was_shown() {
    let mut s = hand_back_confirm(Launcher::ITerm);
    // y is not how this one is said yes to: nothing runs from the screen.
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(matches!(s.view(), View::Confirm(_)));
    assert_eq!(
        s.key(Key::Enter),
        Effect::HandBack {
            item: 0,
            request: THE_REQUEST.to_string()
        }
    );
    // The loop carries it out and says what it did, on the list.
    s.handed_back("opened Claude Code in a new iTerm tab".to_string());
    assert!(matches!(s.view(), View::List));
    assert_eq!(
        s.notice.as_deref(),
        Some("opened Claude Code in a new iTerm tab")
    );
    assert!(plain(&s, 96).contains("opened Claude Code in a new iTerm tab"));
    // Esc backs out of it without opening anything.
    let mut s = hand_back_confirm(Launcher::ITerm);
    assert_eq!(s.key(Key::Esc), Effect::None);
    assert!(matches!(s.view(), View::Options(_)));
}

#[test]
fn e_edits_the_request_and_what_opens_is_what_was_typed() {
    let mut s = hand_back_confirm(Launcher::WezTerm);
    press(&mut s, &[c('e')]);
    assert_eq!(s.keys(), [("enter", "done")]);
    for _ in 0..400 {
        s.key(Key::Backspace);
    }
    // A control character is not typed in; text is.
    press(&mut s, &[c('\u{7}')]);
    for ch in "Only fix the tests.".chars() {
        s.key(c(ch));
    }
    let text = plain(&s, 96);
    assert!(text.contains("Only fix the tests.\u{258f}"), "{text}");
    // Enter ends the edit (it does not open anything yet).
    assert_eq!(s.key(Key::Enter), Effect::None);
    assert_eq!(s.keys()[0], ("enter", "open"));
    // The command shown has the edited request in it.
    assert!(
        plain(&s, 96).contains("Only fix the tests."),
        "{}",
        plain(&s, 96)
    );
    assert_eq!(
        s.key(Key::Enter),
        Effect::HandBack {
            item: 0,
            request: "Only fix the tests.".to_string()
        }
    );
}

#[test]
fn a_request_edited_to_nothing_is_not_sent() {
    let mut s = hand_back_confirm(Launcher::ITerm);
    press(&mut s, &[c('e')]);
    for _ in 0..400 {
        s.key(Key::Backspace);
    }
    s.key(Key::Enter);
    assert_eq!(s.key(Key::Enter), Effect::None);
    assert!(s.notice.as_deref().unwrap().contains("nothing to ask"));
    assert!(matches!(s.view(), View::Confirm(_)));
    // The screen says so beside the request, and still shows where it opens.
    let text = plain(&s, 96);
    assert!(
        text.contains("Not yet: there is nothing to ask it"),
        "{text}"
    );
    assert!(text.contains("a new iTerm tab"), "{text}");
}

#[test]
fn where_nothing_can_be_opened_the_confirmation_says_it_copies() {
    for (launcher, why) in [
        (Launcher::Ghostty, "Ghostty has no command"),
        (Launcher::Remote, "connected over ssh"),
        (Launcher::VsCode, "VS Code's terminal"),
        (Launcher::Other, "does not know how to open a tab"),
    ] {
        let s = hand_back_confirm(launcher);
        assert_eq!(
            s.keys(),
            [
                ("enter", "copy it"),
                ("e", "edit the request"),
                ("esc", "back")
            ]
        );
        let text = plain(&s, 96);
        assert!(text.contains("your clipboard ("), "{text}");
        assert!(text.contains(why), "{launcher:?}: {text}");
    }
}

#[test]
fn a_runner_that_cannot_take_a_message_says_so_and_still_hands_back() {
    let mut codex = claude_in("/home/me/code/api/.claude/worktrees/a");
    codex.runner = "codex".to_string();
    let mut s = state(lone(
        wt(
            "a",
            "/home/me/code/api/.claude/worktrees/a",
            Some("a"),
            3,
            0,
            Some(3 * HOUR),
            3 * HOUR,
        ),
        &[codex],
    ));
    s.opens_in = Launcher::Kitty;
    press(&mut s, &[c('c'), Key::Enter]);
    let text = plain(&s, 96);
    assert!(
        text.contains("codex resume aaaa1111-2222-4333-8444-555566667777"),
        "{text}"
    );
    assert!(
        text.contains("cohors has not verified how to start Codex"),
        "{text}"
    );
    // It is still handed back: the request goes by the clipboard.
    assert!(matches!(s.key(Key::Enter), Effect::HandBack { .. }));
}

#[test]
fn open_looks_first_and_wait_leaves_it_alone() {
    // Open: y shows what is in it.
    let mut s = state(lone(
        wt(
            "a",
            "/code/api/.claude/worktrees/a",
            Some("a"),
            2,
            0,
            Some(2 * HOUR),
            2 * HOUR,
        ),
        &[],
    ));
    // Walk to the "open" option and ask for it.
    let open = kinds(s.loaded.leftovers.get(0).unwrap())
        .iter()
        .position(|k| *k == OptionKind::Open)
        .unwrap();
    press(&mut s, &[c('c')]);
    for _ in 0..open {
        s.key(Key::Down);
    }
    s.key(Key::Enter);
    assert_eq!(s.key(c('y')), Effect::LoadChanges(0));

    // Wait: y changes nothing and says so.
    let mut s = state(lone(
        wt(
            "b",
            "/code/api/.claude/worktrees/b",
            Some("b"),
            2,
            0,
            Some(60),
            2 * HOUR,
        ),
        &[],
    ));
    assert_eq!(
        s.loaded.leftovers.get(0).unwrap().recommended_kind(),
        Some(OptionKind::Wait)
    );
    press(&mut s, &[c('c'), Key::Enter]);
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(matches!(s.view(), View::List));
    assert!(s.notice.as_deref().unwrap().contains("left alone"));
}

// ── Clear all ────────────────────────────────────────────────────────────────

#[test]
fn clear_all_runs_each_recommendation_and_leaves_what_needs_you() {
    let mut s = state(sample_loaded());
    s.key(c('a'));
    let View::ClearAll(v) = s.view() else {
        panic!("clear all is open");
    };
    // Each item's recommended option, in list order.
    let recommended: Vec<OptionKind> = v.entries.iter().map(|e| e.option.kind).collect();
    assert_eq!(
        recommended,
        [
            OptionKind::HandBack, // cart-drawer: a conversation on disk
            OptionKind::Push,     // cursor-ui: a commit no remote has
            OptionKind::Open,     // fix-auth: on no branch
            OptionKind::Remove,   // old-spike: nothing left
        ]
    );
    // Only what needs no one runs; the rest is left, with the reason.
    let blocked: Vec<bool> = v.entries.iter().map(|e| e.blocker.is_some()).collect();
    assert_eq!(blocked, [true, false, true, false]);
    assert_eq!(s.keys(), [("y", "yes, clear all"), ("n", "no")]);

    let effect = s.key(c('y'));
    let Effect::Run(jobs) = effect else {
        panic!("y runs it: {effect:?}");
    };
    // Two jobs go to the pool, at the positions of their entries.
    let indexes: Vec<usize> = jobs.iter().map(|j| j.index).collect();
    assert_eq!(indexes, [1, 3]);
    assert!(s.running());

    // Finish them as the pool would; the report holds all four.
    let done = |address: &str, label: &str, status: Status, message: &str| ItemResult {
        address: address.to_string(),
        label: label.to_string(),
        status,
        steps: vec![exec::StepResult {
            verb: "step".to_string(),
            status,
            message: message.to_string(),
        }],
    };
    s.record(
        3,
        done(
            "web-app/old-spike",
            "Remove the worktree",
            Status::Ok,
            "removed",
        ),
    );
    assert!(s.running(), "one is still running");
    s.record(
        1,
        done(
            "api/cursor-ui",
            "Push the commits",
            Status::Failed,
            "rejected",
        ),
    );
    let View::Done(v) = s.view() else {
        panic!("the run is over");
    };
    let statuses: Vec<Status> = v.results.iter().map(|r| r.status).collect();
    assert_eq!(
        statuses,
        [Status::Skipped, Status::Failed, Status::Skipped, Status::Ok]
    );
    // Any key goes on: look again at everything.
    assert_eq!(s.key(Key::Enter), Effect::Rescan);
}

/// Two worktrees of one repository, each with uncommitted files and no
/// conversation: the recommended option of both is a save, so "clear all" has
/// two commit messages to list. Clear all is open.
fn clear_all_with_messages() -> State {
    let mut api = repo("api", true);
    api.worktrees = vec![
        wt(
            "cart",
            "/home/me/code/api/.claude/worktrees/cart",
            Some("cart"),
            3,
            0,
            Some(DAY),
            DAY,
        ),
        wt(
            "pay",
            "/home/me/code/api/.claude/worktrees/pay",
            Some("pay"),
            1,
            2,
            Some(2 * DAY),
            2 * DAY,
        ),
    ];
    let mut s = state(loaded(&[api], &[]));
    s.key(c('a'));
    s
}

#[test]
fn clear_all_lists_the_message_each_save_commits_with_and_e_edits_the_selected_one() {
    let mut s = clear_all_with_messages();
    let View::ClearAll(v) = s.view() else {
        panic!("clear all is open");
    };
    // Each item commits with its own drafted message, all listed here.
    assert_eq!(v.entries.len(), 2);
    assert!(
        v.entries
            .iter()
            .all(|e| e.blocker.is_none() && e.message == "feat(cart): update 2 files"),
        "{:?}",
        v.entries
    );
    assert_eq!(v.selected, Some(0));
    assert_eq!(
        s.keys(),
        [("y", "yes, clear all"), ("e", "edit message"), ("n", "no")]
    );

    // Down picks the second; e edits only its message.
    press(&mut s, &[Key::Down, c('e'), c('!')]);
    assert_eq!(s.keys(), [("enter", "done")]);
    s.key(Key::Enter);
    let View::ClearAll(v) = s.view() else {
        unreachable!()
    };
    assert_eq!(v.selected, Some(1));
    assert_eq!(v.entries[0].message, "feat(cart): update 2 files");
    assert_eq!(v.entries[1].message, "feat(cart): update 2 files!");

    let Effect::Run(jobs) = s.key(c('y')) else {
        panic!("y runs it");
    };
    assert_eq!(
        jobs.iter().map(|j| j.message.as_str()).collect::<Vec<_>>(),
        ["feat(cart): update 2 files", "feat(cart): update 2 files!"]
    );
}

#[test]
fn clear_all_does_not_run_a_commit_with_no_message_it_asks_for_one() {
    let mut s = clear_all_with_messages();
    press(&mut s, &[c('e')]);
    for _ in 0..40 {
        s.key(Key::Backspace);
    }
    s.key(Key::Enter);
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(
        s.notice
            .as_deref()
            .unwrap()
            .contains("needs a commit message")
    );
    assert!(matches!(s.view(), View::ClearAll(v) if v.editing));
}

#[test]
fn where_clear_all_commits_nothing_e_says_so() {
    // The sample's items push, remove or are left for the person: no message.
    let mut s = state(sample_loaded());
    s.key(c('a'));
    assert!(matches!(s.view(), View::ClearAll(v) if v.selected.is_none()));
    assert_eq!(s.key(c('e')), Effect::None);
    assert!(s.notice.as_deref().unwrap().contains("no message"));
    // And its keys are the ones they always were.
    assert_eq!(s.keys(), [("y", "yes, clear all"), ("n", "no")]);
}

#[test]
fn clear_all_with_nothing_to_run_cannot_be_confirmed() {
    // Only a hand back to offer.
    let mut s = state(lone(
        wt(
            "cart",
            "/home/me/code/api/.claude/worktrees/cart",
            Some("cart"),
            3,
            0,
            Some(3 * HOUR),
            3 * HOUR,
        ),
        &[claude_in("/home/me/code/api/.claude/worktrees/cart")],
    ));
    s.key(c('a'));
    assert_eq!(s.keys(), [("esc", "back")]);
    assert_eq!(s.key(c('y')), Effect::None);
    assert!(matches!(s.view(), View::ClearAll(_)));
    s.key(Key::Esc);
    assert!(matches!(s.view(), View::List));
}

#[test]
fn a_rescan_replaces_the_list_and_keeps_the_cursor_in_range() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::End]);
    assert_eq!(s.cursor, 5);
    press(&mut s, &[c('a'), c('n')]);
    let mut fewer = sample_loaded();
    fewer.leftovers.here.clear();
    fewer.leftovers.behind.truncate(2);
    s.reload(fewer, NOW + 60);
    assert_eq!(s.cursor, 1);
    assert!(matches!(s.view(), View::List));
}

// ── The mouse ────────────────────────────────────────────────────────────────

#[test]
fn a_click_selects_a_row_and_a_second_click_opens_it() {
    let mut s = state(sample_loaded());
    assert_eq!(s.click_row(2), Effect::None);
    assert_eq!(s.cursor, 2);
    assert_eq!(s.click_row(2), Effect::LoadChanges(2));
}

#[test]
fn a_click_on_a_band_button_is_its_key() {
    let mut s = state(sample_loaded());
    // The list's third button is "a  clear all".
    assert_eq!(s.keys()[2], ("a", "clear all"));
    s.click_band(2);
    assert!(matches!(s.view(), View::ClearAll(_)));
    // A button past the end is nothing.
    assert_eq!(s.click_band(9), Effect::None);
}

#[test]
fn a_click_lands_on_the_row_the_screen_drew() {
    let s = state(sample_loaded());
    let shown = look::with(look_at(96), || s.render(24, true));
    // The title bar and the heading are not rows; the first item is.
    let hits: Vec<usize> = shown.hits.iter().flatten().copied().collect();
    assert_eq!(hits, [0, 1, 2, 3, 4, 5]);
    // Every hit sits on a body row whose text names its item.
    for (row, hit) in shown.hits.iter().enumerate() {
        if let Some(hit) = hit {
            let line = crate::commands::strip_ansi(&shown.body[row]);
            let item = s.loaded.leftovers.get(*hit).unwrap();
            assert!(line.contains(&item.report.repo), "{line}");
        }
    }
}

// ── Width: no line is ever wider than the frame ──────────────────────────────

/// Every state worth drawing, to check at every width.
fn every_view() -> Vec<(&'static str, State)> {
    let mut views = Vec::new();
    views.push(("list", state(sample_loaded())));
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::End]);
    views.push(("list, cursor on the last row", s));
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter]);
    views.push(("changes", s));
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter, Key::Enter]);
    views.push(("diff", s));
    for n in ['1', '2', '3', '4', '5'] {
        let mut s = state(sample_loaded());
        press(&mut s, &[c('c'), c(n)]);
        views.push(("options", s));
    }
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('3'), Key::Enter]);
    views.push(("confirm", s));
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('2'), Key::Enter, c('e')]);
    views.push(("confirm, editing", s));
    let mut s = state(sample_loaded());
    press(&mut s, &[c('c'), c('2'), Key::Enter, c('3'), c('e')]);
    views.push(("confirm, writing my own", s));
    views.push(("clear all, with messages", clear_all_with_messages()));
    let mut s = hand_back_confirm(Launcher::ITerm);
    views.push(("confirm, hand back", s.clone()));
    press(&mut s, &[c('e')]);
    views.push(("confirm, hand back, editing", s));
    views.push((
        "confirm, hand back, copying",
        hand_back_confirm(Launcher::Ghostty),
    ));
    let mut s = state(sample_loaded());
    s.key(c('a'));
    views.push(("clear all", s));
    let mut s = state(sample_loaded());
    s.key(c('a'));
    s.key(c('y'));
    views.push(("running", s));
    views.push((
        "empty",
        state(Loaded {
            leftovers: Default::default(),
            ..sample_loaded()
        }),
    ));
    views
}

#[test]
fn no_line_is_wider_than_the_frame_at_any_width() {
    for width in 44..=96usize {
        for (name, s) in every_view() {
            let shown = look::with(look_at(width), || s.render(24, true));
            let lines: Vec<&str> = shown
                .body
                .iter()
                .map(String::as_str)
                .chain(shown.band.lines())
                .collect();
            for line in lines {
                assert_eq!(
                    crate::commands::shown_columns(line),
                    width,
                    "{name} at {width}: {:?}",
                    crate::commands::strip_ansi(line)
                );
            }
        }
    }
}

#[test]
fn the_frame_is_one_height_in_every_view_so_it_does_not_jump() {
    for rows in [18usize, 24, 30, 50] {
        let heights: Vec<usize> = every_view()
            .iter()
            .map(|(_, s)| look::with(look_at(96), || s.render(rows, true)).body.len())
            .collect();
        assert!(
            heights.windows(2).all(|w| w[0] == w[1]),
            "{rows} rows: {heights:?}"
        );
    }
}

#[test]
fn long_names_and_a_secret_survive_a_narrow_screen() {
    let mut w = wt(
        "a-very-long-worktree-folder-name-indeed",
        "/home/me/code/api/.claude/worktrees/a-very-long-worktree-folder-name-indeed",
        Some("worktree-a-very-long-worktree-folder-name-indeed-with-a-longer-branch"),
        120,
        340,
        Some(5 * DAY),
        5 * DAY,
    );
    w.status.untracked = 3;
    let mut api = repo("an-extremely-long-repository-name-for-the-test", true);
    api.worktrees = vec![w];
    let s = state(loaded(&[api], &[]));
    for width in [44usize, 60, 80, 96] {
        let text = plain(&s, width);
        for line in text.lines() {
            assert_eq!(line.chars().count(), width, "{width}: {line}");
        }
    }
}

// ── Snapshots ────────────────────────────────────────────────────────────────

#[test]
fn snapshot_list_at_80_and_96() {
    let s = state(sample_loaded());
    insta::assert_snapshot!("list_80", plain(&s, 80));
    insta::assert_snapshot!("list_96", plain(&s, 96));
}

#[test]
fn snapshot_list_with_the_cursor_in_the_laptop_group() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::End]);
    insta::assert_snapshot!("list_cursor_on_laptop_80", plain(&s, 80));
}

#[test]
fn snapshot_list_empty() {
    let s = state(Loaded {
        leftovers: Default::default(),
        ..sample_loaded()
    });
    insta::assert_snapshot!("list_empty_80", plain(&s, 80));
    insta::assert_snapshot!("list_empty_96", plain(&s, 96));
}

#[test]
fn snapshot_list_with_only_repositories_on_this_laptop() {
    let mut sample = sample_loaded();
    sample.leftovers.behind.clear();
    let s = state(sample);
    insta::assert_snapshot!("list_only_laptop_96", plain(&s, 96));
}

#[test]
fn snapshot_list_in_a_short_terminal_scrolls_to_the_cursor() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::End]);
    let text = look::with(look_at(80), || s.render(15, true).text());
    insta::assert_snapshot!("list_cursor_last_in_15_rows_80", text);
}

#[test]
fn snapshot_changes() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter]);
    insta::assert_snapshot!("changes_80", plain(&s, 80));
    insta::assert_snapshot!("changes_96", plain(&s, 96));
}

#[test]
fn snapshot_changes_of_a_repository_with_no_remote() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::End]);
    s.key(Key::Enter);
    let mut data = changes();
    data.no_remote = true;
    data.files.truncate(1);
    data.more_commits = 12;
    s.show_changes(5, data);
    insta::assert_snapshot!("changes_no_remote_96", plain(&s, 96));
}

#[test]
fn snapshot_diff() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter, Key::Enter]);
    insta::assert_snapshot!("diff_80", plain(&s, 80));
}

#[test]
fn snapshot_diff_of_a_secret_shows_no_contents() {
    let mut s = state(sample_loaded());
    press(&mut s, &[Key::Enter, Key::End, Key::Enter]);
    insta::assert_snapshot!("diff_secret_96", plain(&s, 96));
}

/// The options menu of one checkout, opened.
fn menu(l: Loaded) -> State {
    let mut s = state(l);
    s.key(c('c'));
    s
}

#[test]
fn snapshot_the_options_menu_for_each_row_of_the_option_table() {
    // Row: uncommitted files, a conversation on disk.
    let s = menu(sample_loaded());
    insta::assert_snapshot!("options_files_with_a_session_96", plain(&s, 96));
    insta::assert_snapshot!("options_files_with_a_session_80", plain(&s, 80));

    // Row: uncommitted files, no conversation.
    let s = menu(lone(
        wt(
            "a",
            "/code/api/.claude/worktrees/a",
            Some("a"),
            3,
            0,
            Some(2 * HOUR),
            2 * HOUR,
        ),
        &[],
    ));
    insta::assert_snapshot!("options_files_no_session_96", plain(&s, 96));

    // Row: files that changed minutes ago (an agent may be writing).
    let s = menu(lone(
        wt(
            "b",
            "/code/api/.claude/worktrees/b",
            Some("b"),
            3,
            0,
            Some(120),
            2 * HOUR,
        ),
        &[],
    ));
    insta::assert_snapshot!("options_still_writing_96", plain(&s, 96));

    // Row: conflicted, mid-operation, or work on no branch.
    let s = menu(lone(
        wt(
            "c",
            "/home/me/.codex/worktrees/x/c",
            None,
            2,
            0,
            Some(DAY),
            DAY,
        ),
        &[],
    ));
    insta::assert_snapshot!("options_on_no_branch_96", plain(&s, 96));

    // Row: only unpushed commits.
    let s = menu(lone(
        wt(
            "d",
            "/code/api/.claude/worktrees/d",
            Some("d"),
            0,
            4,
            None,
            2 * HOUR,
        ),
        &[],
    ));
    insta::assert_snapshot!("options_unpushed_commits_96", plain(&s, 96));

    // Row: nothing left, already on a remote.
    let s = menu(lone(
        wt(
            "e",
            "/code/api/.claude/worktrees/e",
            Some("e"),
            0,
            0,
            None,
            9 * DAY,
        ),
        &[],
    ));
    insta::assert_snapshot!("options_nothing_left_96", plain(&s, 96));

    // Row: no remote at all (a repository only on this laptop).
    let mut sample = sample_loaded();
    sample.leftovers.behind.clear();
    let mut s = state(sample);
    // The second laptop row is `scratch`, with two uncommitted files.
    press(&mut s, &[Key::End, c('c')]);
    insta::assert_snapshot!("options_no_remote_96", plain(&s, 96));
}

#[test]
fn snapshot_the_confirmation() {
    // A chain that ends in a removal: three steps, all three flags.
    let mut s = state(lone(
        wt(
            "a",
            "/home/me/code/api/.claude/worktrees/a",
            Some("a"),
            3,
            0,
            Some(2 * HOUR),
            2 * HOUR,
        ),
        &[],
    ));
    // The options are: save, save and remove, stash, open.
    press(&mut s, &[c('c'), c('2'), Key::Enter]);
    insta::assert_snapshot!("confirm_save_and_remove_96", plain(&s, 96));
    insta::assert_snapshot!("confirm_save_and_remove_80", plain(&s, 80));

    // Editing the message.
    press(&mut s, &[c('e')]);
    insta::assert_snapshot!("confirm_editing_96", plain(&s, 96));

    // A removal alone.
    let mut s = state(lone(
        wt(
            "e",
            "/home/me/code/api/.claude/worktrees/e",
            Some("e"),
            0,
            0,
            None,
            9 * DAY,
        ),
        &[],
    ));
    press(&mut s, &[c('c'), Key::Enter]);
    insta::assert_snapshot!("confirm_remove_96", plain(&s, 96));

    // A hand back: where it opens, what it runs, what the agent is asked.
    let mut s = hand_back_confirm(Launcher::ITerm);
    insta::assert_snapshot!("confirm_hand_back_96", plain(&s, 96));
    insta::assert_snapshot!("confirm_hand_back_80", plain(&s, 80));
    // Editing the request.
    press(&mut s, &[c('e'), c('!')]);
    insta::assert_snapshot!("confirm_hand_back_editing_96", plain(&s, 96));
    // Where nothing can be opened, it copies and says so.
    let s = hand_back_confirm(Launcher::Ghostty);
    insta::assert_snapshot!("confirm_hand_back_copy_96", plain(&s, 96));
}

/// Codex has no first-message argument cohors has checked, so the plan cannot
/// carry the request. On a terminal cohors cannot open a tab in, the clipboard
/// holds the command, so the screen must not promise the request is on it.
#[test]
fn snapshot_the_confirmation_for_a_runner_that_takes_no_message_where_nothing_opens() {
    let mut s = state(sample_loaded());
    s.opens_in = Launcher::Ghostty;
    s.loaded.leftovers.behind[0]
        .report
        .session
        .as_mut()
        .expect("the first row has a conversation")
        .runner = "codex".to_string();
    press(&mut s, &[c('c'), Key::Enter]);
    let View::Confirm(v) = s.view() else {
        panic!("a confirmation is open");
    };
    assert_eq!(v.option.kind, OptionKind::HandBack);
    let text = plain(&s, 96);
    assert!(text.contains("codex resume"), "{text}");
    assert!(text.contains("copies the command only"), "{text}");
    assert!(
        !text.contains("puts the request on your clipboard"),
        "{text}"
    );
    insta::assert_snapshot!("confirm_hand_back_codex_copy_96", text);
}

/// A hand-back that could not give the runner its request says it in full on
/// the list. The line wraps rather than being cut at the frame's width, and
/// the frame does not grow to make room.
#[test]
fn a_long_said_line_wraps_under_the_list_and_the_frame_keeps_its_height() {
    let mut s = state(sample_loaded());
    let plain_rows = plain(&s, 96).lines().count();

    s.handed_back(format!(
        "copied the command to the clipboard with pbcopy; Ghostty has no command that opens a tab running one, so paste it in a new tab; once it is open, ask it: {THE_REQUEST}"
    ));
    let text = plain(&s, 96);
    assert_eq!(text.lines().count(), plain_rows, "{text}");
    // The request is readable to its last word, which a one-row notice would
    // have cut off: laid end to end (frame and margins dropped) the rows say
    // all of it.
    let flat = text
        .lines()
        .map(|l| l.trim_matches(|c: char| c == '\u{2502}' || c.is_whitespace()))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(flat.contains(THE_REQUEST), "{text}");
    assert!(!text.contains('\u{2026}'), "{text}");
    insta::assert_snapshot!("list_a_long_said_line_96", text);

    // Past the row limit the last row is cut with an ellipsis, and the frame
    // is still one height.
    s.handed_back("word ".repeat(400));
    let text = plain(&s, 96);
    assert_eq!(text.lines().count(), plain_rows, "{text}");
    assert!(text.contains('\u{2026}'), "{text}");

    // A short one is still one row, and a short terminal keeps the page.
    s.handed_back("opened Claude Code in a new iTerm tab".to_string());
    assert_eq!(plain(&s, 96).lines().count(), plain_rows);
    let small = look::with(look_at(96), || s.render(15, true).text());
    s.handed_back("word ".repeat(400));
    let cramped = look::with(look_at(96), || s.render(15, true).text());
    assert_eq!(cramped.lines().count(), small.lines().count());
}

#[test]
fn snapshot_clear_all() {
    let mut s = state(sample_loaded());
    s.key(c('a'));
    insta::assert_snapshot!("clear_all_80", plain(&s, 80));
    insta::assert_snapshot!("clear_all_96", plain(&s, 96));
}

#[test]
fn snapshot_a_save_offers_its_message_as_a_choice() {
    let mut s = save_confirm();
    insta::assert_snapshot!("confirm_save_messages_96", plain(&s, 96));
    insta::assert_snapshot!("confirm_save_messages_80", plain(&s, 80));
    // The placeholder highlighted, then their own being written.
    press(&mut s, &[c('2')]);
    insta::assert_snapshot!("confirm_save_placeholder_96", plain(&s, 96));
    press(&mut s, &[c('3'), c('e'), c('f'), c('i'), c('x')]);
    insta::assert_snapshot!("confirm_save_own_editing_96", plain(&s, 96));
}

#[test]
fn snapshot_clear_all_lists_each_items_message() {
    let mut s = clear_all_with_messages();
    insta::assert_snapshot!("clear_all_messages_96", plain(&s, 96));
    insta::assert_snapshot!("clear_all_messages_80", plain(&s, 80));
    press(&mut s, &[Key::Down, c('e')]);
    insta::assert_snapshot!("clear_all_messages_editing_96", plain(&s, 96));
}

#[test]
fn snapshot_running_and_done() {
    let mut s = state(sample_loaded());
    s.key(c('a'));
    s.key(c('y'));
    insta::assert_snapshot!("running_96", plain(&s, 96));

    let step = |verb: &str, status: Status, message: &str| exec::StepResult {
        verb: verb.to_string(),
        status,
        message: message.to_string(),
    };
    s.record(
        3,
        ItemResult {
            address: "web-app/old-spike".to_string(),
            label: "Remove the worktree".to_string(),
            status: Status::Ok,
            steps: vec![step(
                "remove_worktree",
                Status::Ok,
                "web-app worktree old-spike: removed /home/me/code/web-app-old-spike (branch spike/old stays)",
            )],
        },
    );
    s.record(
        1,
        ItemResult {
            address: "api/cursor-ui".to_string(),
            label: "Push, then remove the worktree".to_string(),
            status: Status::Failed,
            steps: vec![
                step(
                    "push",
                    Status::Failed,
                    "api worktree cursor-ui: push rejected, pull first",
                ),
                step(
                    "remove_worktree",
                    Status::Skipped,
                    "not run: push did not finish",
                ),
            ],
        },
    );
    insta::assert_snapshot!("done_96", plain(&s, 96));
    insta::assert_snapshot!("done_80", plain(&s, 80));
}
