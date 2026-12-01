//! What a live surface sends for one state of the fleet: the overview, and
//! the suggestions with, for each "resume", the conversation it reopens.
//!
//! The web server's `/api/next` and `cohors watch --json` both build their
//! payload here from a [`crate::FleetState`] (or, for the demo, from sample
//! data), so the editor extension and the browser show the same list. The
//! ranking itself is `cohors_core::suggest`; this only assembles its inputs
//! from what the watch already read (no second read of the launchpad) and
//! pairs each resume with its session, which the list alone does not name.

use std::path::Path;

use cohors_core::launchpad::{Board, LaunchpadEntry};
use cohors_core::suggest::{AgentSession, Suggestion, SuggestionKind};
use cohors_core::{Overview, RepoSnapshot};
use serde::Serialize;

/// How many suggestions a live surface shows.
pub const LIVE_SUGGESTIONS: usize = 6;

/// One suggestion as a live surface sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuggestionItem {
    #[serde(flatten)]
    pub suggestion: Suggestion,
    /// For a resume, the conversation it reopens: a front-end starts it
    /// with `cohors agent command resume --session <id> --repo <repo>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<AgentSession>,
}

/// The overview and the suggestions for one state of the fleet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveView {
    pub overview: Overview,
    pub suggestions: Vec<SuggestionItem>,
    /// Every agent conversation found in the fleet's repositories.
    pub sessions: Vec<AgentSession>,
}

/// Build the live view of `snapshots` with their launchpad `entries` and
/// `board`, as of `now`. `user_home` is where the coding agents keep their
/// conversations (`None` reads none, as for sample data); `here` is the
/// repository the user is in, if any.
pub fn live_view(
    snapshots: &[RepoSnapshot],
    entries: &[LaunchpadEntry],
    board: &Board,
    here: Option<&str>,
    user_home: Option<&Path>,
    now: i64,
) -> LiveView {
    // The conversations first: the overview's step about work in worktrees
    // takes its words and command from the options engine, which hands the work
    // back to an agent when a conversation is found. Built without them, this
    // payload (the web page, the editor extension) would say "commit and push"
    // where `cohors overview`, `cohors next` and the MCP tools say "hand back".
    let sessions = user_home
        .map(|home| crate::agent_sessions(snapshots, home, now))
        .unwrap_or_default();
    let overview =
        cohors_core::overview::overview_with_sessions(snapshots, entries, board, &sessions, now);
    let list = cohors_core::suggest::suggest(&overview, &sessions, here, now, LIVE_SUGGESTIONS);
    let suggestions = pair_sessions(list, &sessions, &overview);
    LiveView {
        overview,
        suggestions,
        sessions,
    }
}

/// Attach to each resume suggestion the session it was made from: the one
/// whose resume command, written the way the ranking writes it, is the
/// suggestion's command.
fn pair_sessions(
    list: Vec<Suggestion>,
    sessions: &[AgentSession],
    overview: &Overview,
) -> Vec<SuggestionItem> {
    let name_of = |id: &str| {
        overview
            .repos
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| id.rsplit('/').next().unwrap_or(id).to_string())
    };
    list.into_iter()
        .map(|suggestion| {
            let session = (suggestion.kind == SuggestionKind::Resume)
                .then(|| {
                    sessions.iter().find(|s| {
                        suggestion.repo.as_deref() == Some(s.repo.as_str())
                            && cohors_core::suggest::resume_command(s, &name_of(&s.repo))
                                == suggestion.command
                    })
                })
                .flatten()
                .cloned();
            SuggestionItem {
                suggestion,
                session,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    fn session(id: &str, repo: &str, age: i64) -> AgentSession {
        AgentSession {
            runner: "claude-code".to_string(),
            id: id.to_string(),
            repo: repo.to_string(),
            cwd: repo.to_string(),
            branch: Some("main".to_string()),
            title: format!("work in {id}"),
            last_active: NOW - age,
        }
    }

    #[test]
    fn each_resume_carries_its_session_and_nothing_else_does() {
        let fleet = cohors_core::demo::fleet(NOW);
        let (entries, board) = cohors_core::launchpad::demo();
        let overview = cohors_core::overview(&fleet, &entries, &board, NOW);
        let repo = fleet[0].id.0.clone();
        let sessions = vec![session("aaa", &repo, 600), session("bbb", &repo, 7_200)];
        let list = cohors_core::suggest::suggest(&overview, &sessions, None, NOW, 10);
        let items = pair_sessions(list, &sessions, &overview);

        let resumes: Vec<&SuggestionItem> = items
            .iter()
            .filter(|i| i.suggestion.kind == SuggestionKind::Resume)
            .collect();
        assert_eq!(resumes.len(), 2);
        for item in &resumes {
            let session = item.session.as_ref().expect("a resume names its session");
            assert!(item.suggestion.command.contains(&session.id));
        }
        assert!(
            items
                .iter()
                .filter(|i| i.suggestion.kind != SuggestionKind::Resume)
                .all(|i| i.session.is_none())
        );
        // The session sits beside the suggestion's own fields in JSON.
        let json = serde_json::to_value(resumes[0]).unwrap();
        assert_eq!(json["kind"], "resume");
        assert!(json["title"].is_string() && json["session"]["id"].is_string());
    }

    /// What an overview's worktree step guides the user to do: the guide of
    /// the one step about work waiting in worktrees.
    fn worktree_guide(overview: &Overview) -> cohors_core::options::Guide {
        overview
            .actions
            .iter()
            .find_map(|a| a.guide.clone())
            .expect("the worktree step carries a guide")
    }

    /// The point of the options engine is that no surface gives its own advice:
    /// the live payload (the web page's `/api/next`, `cohors watch --json` for
    /// the editor extension) must guide a worktree exactly as `cohors overview`
    /// does, with the conversation found on disk, not "commit and push".
    #[test]
    fn the_live_view_guides_worktree_work_the_way_the_overview_does() {
        use crate::options::tests::{NOW, fleet_with_a_session};
        let home = tempfile::tempdir().unwrap();
        let (mut fleet, _folder) = fleet_with_a_session(home.path());
        // Only the worktree the conversation ran in, so it is the one guided.
        fleet.retain(|r| r.name == "web-app");
        fleet[0].worktrees.retain(|w| w.name == "empty-cart");

        let live = live_view(&fleet, &[], &Board::default(), None, Some(home.path()), NOW);
        let overview = crate::overview_with_sessions(&fleet, None, Some(home.path()), NOW);
        let guide = worktree_guide(&live.overview);
        assert_eq!(guide, worktree_guide(&overview));
        assert_eq!(guide.kind, cohors_core::OptionKind::HandBack, "{guide:?}");
        // The same payload without the conversation says what the engine says
        // without one: the work is saved, not handed back.
        let bare = live_view(&fleet, &[], &Board::default(), None, None, NOW);
        assert_eq!(
            worktree_guide(&bare.overview).kind,
            cohors_core::OptionKind::Save
        );
    }

    #[test]
    fn sample_data_reads_no_sessions() {
        let fleet = cohors_core::demo::fleet(NOW);
        let (entries, board) = cohors_core::launchpad::demo();
        let view = live_view(&fleet, &entries, &board, None, None, NOW);
        assert!(view.sessions.is_empty());
        assert!(
            !view.suggestions.is_empty(),
            "the demo fleet has steps to take"
        );
        assert_eq!(view.overview.figures.repos, fleet.len());
    }
}
