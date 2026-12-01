//! cohors-fleet — the composition layer that turns *configuration* into a
//! *scanned fleet*.
//!
//! `cohors-git` knows how to read repos but not where to look; `cohors-config`
//! knows the user's settings but does no I/O; the front-ends should do neither.
//! This crate wires them together once — config → [`DiscoveryOptions`] →
//! parallel snapshot → groups/aliases stamping — so the TUI, MCP, and web all
//! scan the same way instead of each re-composing (or worse, skipping) the
//! config half. Native by nature (disk + subprocess); never a `cohors-core` dep.

#![forbid(unsafe_code)]

mod checkout;
mod detail;
mod detect;
pub mod known;
mod leftovers;
mod live;
mod message;
mod options;
mod overview;
mod scanner;
mod suggest;
/// Setup tips: which parts of cohors this machine is not using yet (ADR-065).
pub mod tips;
pub mod watch;

pub use checkout::{Checkout, checkout_at, repository_with_worktrees_at};
pub use detail::{DetailBundle, detail_bundle};
pub use detect::{Candidate, candidates, detect_roots};
pub use leftovers::leftovers;
pub use message::{draft_messages, message_basis};
pub use options::{note_ignored_files, options_report, sessions_for_guidance, sessions_of};
pub use overview::{
    LaunchpadBundle, fleet_commits, launchpad_bundle, overview_from, overview_in,
    overview_with_sessions,
};
pub use scanner::{Discovery, FleetError, Scanner};
pub use suggest::{Suggestions, agent_sessions, repo_containing, suggestions};
// Live updates: the one change source every front-end subscribes to (`watch`).
pub use live::{LIVE_SUGGESTIONS, LiveView, SuggestionItem, live_view};
pub use watch::{FleetState, FleetWatch, Reason, Subscription, WatchOptions};

// ── The read facade ──────────────────────────────────────────────────────────
// Front-ends read the fleet through THIS crate only — never `cohors-git` or
// `cohors-github` directly (a discipline test in tests/ enforces it). That makes
// fleet the single choke point for read behavior: an adapter change lands here
// once instead of flooding into every surface, and a new read capability added
// here is immediately available to all of them. Writes go through
// `cohors-actions`, the write-side peer of this facade.
pub use cohors_git::{
    ContentHit, checkout_changes, collect_commits, file_patch, repo_changes, repo_detail,
    search_content, snapshot_repo,
};
pub use cohors_github::{
    discover_token, enrich, enrich_with_progress, fetch_repo_detail, on_github,
};

// The launchpad (each repo's `.cohors/` contribution, the focus board, the
// activity log) is reached through this facade too, so front-ends have one
// place to read from. See ADR-054.
pub use cohors_launchpad as launchpad;
