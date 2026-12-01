//! The reads behind the overview, composed once.
//!
//! `cohors_core::overview` is pure: it turns snapshots plus launchpad entries
//! and the agents' conversations into the model every front-end draws.
//! Something still has to *read* those off disk, and before this module the web
//! server, the terminal UI, the CLI and the MCP server each did it their own
//! way, which let some of them build the overview without the conversations and
//! so guide the same worktree differently ("commit and push" where another
//! surface said "hand it back"). These functions are now the only place an
//! overview is built:
//!
//! - [`launchpad_bundle`] — every repo's launchpad entry, the focus board and
//!   recent agent activity.
//! - [`overview_from`] — the one call into `cohors_core::overview`. It takes the
//!   conversations as an argument, so a caller cannot leave them out by
//!   forgetting; one that has none passes an empty list on purpose.
//! - [`overview_in`] — reads the conversations the guidance needs, for a caller
//!   that already holds the launchpad.
//! - [`overview_with_sessions`] — reads the launchpad too: what the CLI, the MCP
//!   server and the dashboard call.
//! - [`fleet_commits`] — one author's commits across the fleet, for a standup.
//!
//! A test in `tests/discipline.rs` fails the build when any other front-end or
//! fleet code calls `cohors_core::overview` itself.

use std::path::Path;

use cohors_core::launchpad::{ActivityEvent, Board, LaunchpadEntry};
use cohors_core::suggest::AgentSession;
use cohors_core::{Overview, RepoSnapshot, StandupCommit};
use serde::Serialize;

/// How many recent activity events a bundle carries.
const RECENT_ACTIVITY: usize = 20;

/// What the launchpad knows about the fleet. Serializable as-is, so an HTTP
/// surface or `--json` output can return it directly.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LaunchpadBundle {
    /// One entry per repository that exists on disk, sorted by name.
    pub entries: Vec<LaunchpadEntry>,
    /// The cross-repository focus board (empty when there is none).
    pub board: Board,
    /// The newest agent activity first.
    pub recent_activity: Vec<ActivityEvent>,
}

/// Read the launchpad for `snapshots`.
///
/// `home` is the launchpad home directory (`cohors_fleet::launchpad::
/// launchpad_home()` in production); it is a parameter so tests and the MCP
/// server can point it somewhere else. `None` yields an empty board.
pub fn launchpad_bundle(snapshots: &[RepoSnapshot], home: Option<&Path>) -> LaunchpadBundle {
    let mut entries: Vec<LaunchpadEntry> = snapshots
        .iter()
        .filter_map(|s| {
            let path = s.path.as_ref()?;
            Some(cohors_launchpad::entry(
                &s.id.0,
                &s.name,
                path.as_std_path(),
            ))
        })
        .collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    LaunchpadBundle {
        entries,
        board: home.map(cohors_launchpad::read_board).unwrap_or_default(),
        recent_activity: home
            .map(|h| cohors_launchpad::recent_activity(h, RECENT_ACTIVITY))
            .unwrap_or_default(),
    }
}

/// The overview of `snapshots` as of `now`, from launchpad `entries`, the focus
/// `board` and the agents' conversations (`sessions`).
///
/// This is the one place the pure `cohors_core::overview` is called for a real
/// or sample fleet, which is what keeps every surface's numbers and its
/// worktree guidance identical: what the overview says about work waiting in a
/// worktree comes from the options engine, which hands the work back to an
/// agent when a conversation is found and says "save" when none is. A caller
/// that has read no conversations (sample data, a scan with no launchpad) passes
/// `&[]`, which is the engine's answer for a fleet nobody can be handed back to.
pub fn overview_from(
    snapshots: &[RepoSnapshot],
    entries: &[LaunchpadEntry],
    board: &Board,
    sessions: &[AgentSession],
    now: i64,
) -> Overview {
    cohors_core::overview::overview_with_sessions(snapshots, entries, board, sessions, now)
}

/// [`overview_from`] for a caller that already holds the launchpad `bundle`
/// (the web server and the watch read it once and keep it): the agents'
/// conversations are read from `user_home` (where the agents keep their
/// sessions) and only when some worktree holds work for them to be about.
/// `None` reads none, as for sample data.
pub fn overview_in(
    snapshots: &[RepoSnapshot],
    bundle: &LaunchpadBundle,
    user_home: Option<&Path>,
    now: i64,
) -> Overview {
    let sessions = crate::sessions_for_guidance(snapshots, user_home, now);
    overview_from(snapshots, &bundle.entries, &bundle.board, &sessions, now)
}

/// The overview of `snapshots` as of `now`: reads the launchpad from `home`
/// and the user's agent conversations from `user_home`, then builds it with
/// [`overview_from`]. What it says about work waiting in worktrees is what
/// `cohors options` says about each one: a worktree an agent can be handed back
/// is guided differently from one it cannot. `None` for `user_home` reads no
/// conversations; `None` for `home` reads no launchpad.
pub fn overview_with_sessions(
    snapshots: &[RepoSnapshot],
    home: Option<&Path>,
    user_home: Option<&Path>,
    now: i64,
) -> Overview {
    overview_in(
        snapshots,
        &launchpad_bundle(snapshots, home),
        user_home,
        now,
    )
}

/// Commits by `author_email` in `[since, until)` across the fleet.
///
/// Each commit is tagged with the repository's *display name* (its alias when
/// one is configured), so a standup names repositories the way the rest of the
/// product does rather than by directory.
pub fn fleet_commits(
    snapshots: &[RepoSnapshot],
    author_email: &str,
    since: i64,
    until: i64,
) -> Vec<StandupCommit> {
    let mut commits = Vec::new();
    for snap in snapshots {
        let Some(path) = &snap.path else { continue };
        let mut found = cohors_git::collect_commits(path, author_email, since, until);
        for commit in &mut found {
            commit.repo = snap.name.clone();
        }
        commits.extend(found);
    }
    commits
}

#[cfg(test)]
mod tests {
    use super::*;
    use camino::Utf8PathBuf;
    use cohors_core::RepoId;

    const NOW: i64 = 1_700_000_000;

    /// A snapshot pointing at `dir`, readable enough for the launchpad.
    fn snap(name: &str, dir: &Path) -> RepoSnapshot {
        let mut s = RepoSnapshot::errored(
            RepoId(name.to_string()),
            name,
            Some(Utf8PathBuf::from_path_buf(dir.to_path_buf()).unwrap()),
            "placeholder",
        );
        s.error = None;
        s
    }

    #[test]
    fn bundle_reads_each_repo_and_sorts_by_name() {
        let zed = tempfile::tempdir().unwrap();
        let app = tempfile::tempdir().unwrap();
        std::fs::create_dir(app.path().join(".cohors")).unwrap();
        std::fs::write(
            app.path().join(".cohors/repo.json"),
            r#"{"specVersion":1,"name":"app","flows":[],"agents":[],
                "tasks":[{"id":"ship","title":"Ship it","priority":"high"}]}"#,
        )
        .unwrap();

        let fleet = [snap("zed", zed.path()), snap("app", app.path())];
        let bundle = launchpad_bundle(&fleet, None);
        let names: Vec<&str> = bundle.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["app", "zed"]);
        assert!(bundle.entries[0].configured && !bundle.entries[1].configured);
        assert!(bundle.board.focus.is_empty() && bundle.recent_activity.is_empty());

        // The same read feeds the overview: the task shows up in the figures.
        let o = overview_with_sessions(&fleet, None, None, NOW);
        assert_eq!(o.figures.open_tasks, 1);
        assert_eq!(o.figures.high_tasks, 1);
        assert_eq!(o.figures.configured_repos, 1);
    }

    /// The guide of the overview's one step about work in worktrees.
    fn worktree_guide(overview: &Overview) -> cohors_core::options::Guide {
        overview
            .actions
            .iter()
            .find_map(|a| a.guide.clone())
            .expect("the worktree step carries a guide")
    }

    /// Whichever way an overview is asked for (with the conversations in hand,
    /// with the launchpad in hand, from nothing but the folders, as the live
    /// payload builds it, as the suggestions build it), a fleet with a
    /// conversation on disk gets one and the same overview, and its worktree is
    /// handed back to the agent, not "committed and pushed".
    #[test]
    fn every_way_to_ask_gives_one_overview_for_a_fleet_with_a_conversation() {
        use crate::options::tests::{NOW, fleet_with_a_session};
        let home = tempfile::tempdir().unwrap();
        let (mut fleet, _folder) = fleet_with_a_session(home.path());
        // Only the worktree the conversation ran in, so it is the one guided.
        fleet.retain(|r| r.name == "web-app");
        fleet[0].worktrees.retain(|w| w.name == "empty-cart");
        let user_home = Some(home.path());

        let bundle = launchpad_bundle(&fleet, None);
        let sessions = crate::agent_sessions(&fleet, home.path(), NOW);
        assert_eq!(sessions.len(), 1, "the conversation is found");
        let built = [
            (
                "overview_from",
                overview_from(&fleet, &bundle.entries, &bundle.board, &sessions, NOW),
            ),
            ("overview_in", overview_in(&fleet, &bundle, user_home, NOW)),
            (
                "overview_with_sessions",
                overview_with_sessions(&fleet, None, user_home, NOW),
            ),
            (
                "live_view",
                crate::live_view(&fleet, &bundle.entries, &bundle.board, None, user_home, NOW)
                    .overview,
            ),
            (
                "suggestions",
                crate::suggestions(&fleet, None, user_home, None, NOW, 6).overview,
            ),
        ];
        for (name, overview) in &built {
            assert_eq!(overview, &built[0].1, "{name}");
            let guide = worktree_guide(overview);
            assert_eq!(guide.kind, cohors_core::OptionKind::HandBack, "{name}");
            assert_eq!(
                guide.command, "cohors handback web-app/empty-cart",
                "{name}"
            );
        }

        // Handing none in is the explicit, deliberate case (sample data): the
        // engine's answer for a worktree nobody can be handed back to.
        let bare = overview_from(&fleet, &bundle.entries, &bundle.board, &[], NOW);
        assert_eq!(
            worktree_guide(&bare).kind,
            cohors_core::OptionKind::Save,
            "{:?}",
            worktree_guide(&bare)
        );
        assert_eq!(bare, overview_in(&fleet, &bundle, None, NOW));
    }

    /// The conversations are read only when some worktree holds work for them
    /// to be about, so a fleet with none costs nothing extra (nothing is read
    /// from the user's home), and one with work reads them.
    #[test]
    fn conversations_are_read_only_when_a_worktree_holds_work() {
        use crate::options::tests::{NOW, fleet_with_a_session};
        let home = tempfile::tempdir().unwrap();
        let (mut fleet, _folder) = fleet_with_a_session(home.path());
        fleet.retain(|r| r.name == "web-app");
        fleet[0].worktrees.retain(|w| w.name == "empty-cart");
        assert!(fleet[0].worktrees[0].holds_work());
        assert_eq!(
            crate::sessions_for_guidance(&fleet, Some(home.path()), NOW).len(),
            1
        );

        // The same worktree with everything saved: nothing to be guided about.
        let wt = &mut fleet[0].worktrees[0];
        wt.unpushed = 0;
        wt.status = Default::default();
        assert!(!wt.holds_work());
        assert!(crate::sessions_for_guidance(&fleet, Some(home.path()), NOW).is_empty());
        // The conversation is still on disk; it just is not read for this.
        assert_eq!(crate::agent_sessions(&fleet, home.path(), NOW).len(), 1);
    }

    #[test]
    fn repos_without_a_path_are_skipped_not_fatal() {
        let mut remote_only = snap("remote", Path::new("/nowhere"));
        remote_only.path = None;
        assert!(launchpad_bundle(&[remote_only], None).entries.is_empty());
    }
}
