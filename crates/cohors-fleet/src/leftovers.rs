//! The read path behind the leftovers screen: what agents left behind.
//!
//! `cohors_core::leftovers` decides what is on the list; this module only
//! gathers what it decides from (the agent conversations that say who made
//! each worktree). The screen, `cohors leftovers` and anything else that shows
//! the list call [`leftovers`], so they all show the same one.

use std::path::Path;

use cohors_core::RepoSnapshot;
use cohors_core::leftovers::Leftovers;

/// What agents left behind in `snapshots`. `home` is where the agents keep
/// their sessions (`None`: none are known, so every maker is told by its
/// folder alone); `now` is Unix seconds.
///
/// The conversations are read only when some worktree holds work for them to
/// be about, as for the overview's guidance.
pub fn leftovers(snapshots: &[RepoSnapshot], home: Option<&Path>, now: i64) -> Leftovers {
    let sessions = crate::sessions_for_guidance(snapshots, home, now);
    let mut found = cohors_core::leftovers::leftovers(snapshots, &sessions, now);
    // Each row that can be saved carries the commit message cohors drafts for
    // it, so the screen, `cohors leftovers --json` and every confirmation
    // start from the same one. Only rows with something to commit read git.
    for row in found.behind.iter_mut().chain(found.here.iter_mut()) {
        // A removal that ignored files would make the write layer refuse is
        // named and not recommended, so "clear all" never leads with it.
        crate::options::note_ignored_files(&mut row.report);
        crate::message::draft_messages(&mut row.report, row.has_remote);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    /// The demo fleet has work left in two Claude Code worktrees of `web-app`.
    #[test]
    fn the_demo_fleets_worktrees_are_what_was_left_behind() {
        let fleet = cohors_core::demo::fleet(NOW);
        let found = leftovers(&fleet, None, NOW);
        assert!(found.places() >= 2, "{found:?}");
        assert!(
            found
                .behind
                .iter()
                .all(|l| l.report.repo == "web-app" || l.report.worktree.is_some())
        );
        // With no home to read sessions from, the same list as the core's, but
        // for the drafted messages (the demo's folders are not on disk, so
        // they are drafted from nothing).
        let mut expected = cohors_core::leftovers::leftovers(&fleet, &[], NOW);
        for row in expected.behind.iter_mut().chain(expected.here.iter_mut()) {
            row.report
                .attach_drafts(&cohors_core::commit_message::Basis::default());
        }
        assert_eq!(found, expected);
    }
}
