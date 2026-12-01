//! Surface-agnostic action orchestration: parse a selector from JSON args,
//! resolve it to action targets, enforce the fan-out cap, preview a dry run,
//! run a per-repo op, and audit the result.
//!
//! Every surface (MCP, web) shares this. What stays surface-side is *policy*:
//! which tier is enabled and whether a `confirm` was given. That's expressed
//! through `git_action`'s `authorize` closure, so each surface composes its own
//! gate while the resolve → cap → dry-run → run → audit flow lives here once.

use cohors_core::{RepoSnapshot, Selector, SortMode, resolve};
use serde_json::{Value, json};

/// Whether the args request a side-effect-free preview.
pub fn is_dry_run(args: &Value) -> bool {
    args.get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Parse an action's selector (required — an empty selector matches nothing).
pub fn action_selector(args: &Value) -> Selector {
    args.get("selector")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// Resolve a parsed selector to action targets, scoped to the configured roots,
/// with error/path-less repos excluded since they can't be acted on (ADR-019).
pub fn resolve_targets(selector: &Selector, snaps: &[RepoSnapshot], now: i64) -> Vec<RepoSnapshot> {
    if selector.is_empty() {
        return Vec::new();
    }
    let order = resolve(snaps, selector, SortMode::DirtyFirst, now);
    let by_id: std::collections::HashMap<&str, &RepoSnapshot> =
        snaps.iter().map(|s| (s.id.0.as_str(), s)).collect();
    order
        .iter()
        .filter_map(|id| by_id.get(id.0.as_str()).copied())
        .filter(|s| !s.has_error() && s.path.is_some())
        .cloned()
        .collect()
}

/// Enforce the action-target cap: too many targets without an explicit
/// `{all: true}` is refused (ADR-025), so a fumbled selector can't fan out.
pub fn within_cap(selector: &Selector, targets: &[RepoSnapshot], max: usize) -> Result<(), String> {
    if max > 0 && !selector.all && targets.len() > max {
        Err(format!(
            "{} repos match — over the configured cap of {max}. Narrow the selector, or pass {{\"all\": true}} to act on the whole fleet deliberately.",
            targets.len()
        ))
    } else {
        Ok(())
    }
}

/// Write a one-line audit record of an action to the log (`cohors.log`, ADR-025).
pub fn audit(tool: &str, selector: &Selector, targets: &[RepoSnapshot], ok: usize) {
    let ids: Vec<&str> = targets.iter().map(|s| s.id.0.as_str()).collect();
    tracing::info!(
        target: "cohors::audit",
        tool,
        selector = %serde_json::to_string(selector).unwrap_or_default(),
        targets = targets.len(),
        ok,
        failed = targets.len() - ok,
        ids = ?ids,
        "action",
    );
}

/// Whether `cmd` is permitted by the allowlist (empty allows anything).
pub fn command_allowed(cmd: &str, allowlist: &[String]) -> bool {
    allowlist.is_empty() || allowlist.iter().any(|pat| command_matches(pat, cmd))
}

/// A small `*`-glob match for allowlist patterns like `cargo *` or `git *`.
pub fn command_matches(pattern: &str, cmd: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = cmd.chars().collect();
    let (mut pi, mut ti, mut star, mut resume) = (0usize, 0usize, None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            resume = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            resume += 1;
            ti = resume;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// The "you selected nothing" result — explicit, so the agent doesn't read an
/// empty action as "done."
pub fn no_targets() -> Value {
    json!({
        "targets": 0,
        "results": [],
        "note": "Selector resolved to 0 repos. An empty selector matches nothing — pass predicates or {\"all\": true}. (Repos that errored or have no local path are excluded from actions.)"
    })
}

/// Whether a push or commit call asked to reach the repos' linked worktrees
/// too (`worktrees: true`). Off unless asked: publishing an agent's branch
/// is a step an agent's caller opts into, not a side effect of `push`.
pub fn includes_worktrees(args: &Value) -> bool {
    args.get("worktrees")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// What a `remove_worktree` call considers in one repository: where to run
/// `git worktree remove` from (the main checkout), the worktrees it looks at
/// (`only` narrows them to the one a name, folder or branch picks), and
/// whether the repository has a remote.
///
/// A row that is itself a linked worktree (a lone repository's worktrees are
/// rows) is its own single worktree, removed from its repository's main
/// checkout. `None` for a row with no folder.
pub fn removal_scope(
    s: &RepoSnapshot,
    only: Option<&str>,
) -> Option<(camino::Utf8PathBuf, Vec<cohors_core::LinkedWorktree>, bool)> {
    let has_remote = s.remote_url.is_some() || s.upstream.is_some();
    match &s.linked {
        Some(linked) => {
            // The same worktree every other guard and the options engine see,
            // built once from the row (with the file times and lock it carries).
            let wt = s.as_linked_worktree()?;
            let picked = only.is_none_or(|k| wt.answers_to(k));
            Some((
                linked.main.clone(),
                if picked { vec![wt] } else { Vec::new() },
                has_remote,
            ))
        }
        None => Some((
            s.path.clone()?,
            s.worktrees
                .iter()
                .filter(|w| only.is_none_or(|k| w.answers_to(k)))
                .cloned()
                .collect(),
            has_remote,
        )),
    }
}

/// A `dry_run` preview: the exact target set + the action, with no side effects.
pub fn dry_run_preview(
    action: Value,
    targets: &[RepoSnapshot],
    worktrees: bool,
    now: i64,
) -> Value {
    // A push or a commit can also act in each repo's linked worktrees (with
    // `worktrees: true`); the preview names what it would do there, or what
    // it leaves, so nothing moves unseen and nothing is missed unseen.
    let verb = if action == json!("push") {
        "push"
    } else if action.get("commit").is_some() {
        "commit"
    } else {
        ""
    };
    // A removal names each folder that would be deleted and each one left.
    let removal = action
        .get("remove_worktree")
        .map(|picked| picked.as_str().map(str::to_string));
    let repos: Vec<Value> = targets
        .iter()
        .map(|s| {
            let mut row = json!({ "repo": s.id.0, "name": s.name, "path": s.path });
            let lines = match &removal {
                Some(only) => match removal_scope(s, only.as_deref()) {
                    Some((main, picked, has_remote)) if !picked.is_empty() => {
                        crate::git::removal_preview(
                            &main,
                            &picked,
                            has_remote,
                            now,
                            crate::git::RemoveOptions::default(),
                        )
                    }
                    _ => vec!["no linked worktrees to remove".to_string()],
                },
                None => crate::git::worktree_preview(verb, &s.worktrees, worktrees),
            };
            if !lines.is_empty() {
                row["worktrees"] = json!(lines);
            }
            row
        })
        .collect();
    json!({ "dry_run": true, "action": action, "targets": repos.len(), "repos": repos })
}

/// Why a repo must be skipped by a worktree-mutating verb, or `None` if it's
/// safe. A conflicted or mid-operation worktree is someone's half-finished
/// merge/rebase — a bulk `commit` would silently complete it, a `pull`/`stash`
/// would tangle it. `fetch`/`push` don't touch the worktree and aren't guarded.
pub fn worktree_block(snap: &RepoSnapshot) -> Option<String> {
    if snap.worktree.conflicted > 0 {
        return Some(format!(
            "{} unresolved conflict{} — resolve before bulk actions",
            snap.worktree.conflicted,
            if snap.worktree.conflicted == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    snap.operation
        .map(|op| format!("{} in progress — finish or abort it first", op.label()))
}

/// Run a per-repo git action (fetch / pull / stash …) over the targets resolved
/// from `args`'s selector and collect `{repo, ok, message}` results.
///
/// `authorize` is the surface's tier+confirm gate; it runs *after* the dry-run
/// shortcut, so a preview works on a read-only surface (ADR-031). `op` is the
/// per-repo primitive from [`crate::git`]. When `guard_worktree` is set (the
/// worktree-mutating verbs), repos with a [`worktree_block`] are skipped with
/// an explaining message instead of being operated on.
///
/// A repo's result is `ok: true` only when its op did something or found
/// nothing to do. One a guard left alone is `ok: false, skipped: true`, so a
/// summary never counts work that was not done as done.
#[allow(clippy::too_many_arguments)]
pub fn git_action(
    tool: &str,
    action: Value,
    args: &Value,
    snaps: &[RepoSnapshot],
    max_targets: usize,
    now: i64,
    guard_worktree: bool,
    authorize: impl Fn() -> Result<(), String>,
    op: impl Fn(&RepoSnapshot) -> crate::git::Outcome + Sync,
) -> Result<Value, String> {
    use crate::git::Outcome;
    let selector = action_selector(args);
    let targets = resolve_targets(&selector, snaps, now);
    if targets.is_empty() {
        return Ok(no_targets());
    }
    within_cap(&selector, &targets, max_targets)?;
    // A dry run is side-effect-free, so it's allowed *before* the gate/confirm:
    // a caller can preview the exact target set (even on a read-only surface) for
    // a human to approve, then enable the tier and act.
    if is_dry_run(args) {
        return Ok(dry_run_preview(
            action,
            &targets,
            includes_worktrees(args),
            now,
        ));
    }
    authorize()?;
    // Per-repo ops fan out on the shared bounded pool (order preserved), so a
    // fleet-wide fetch/pull finishes in pool-width waves instead of serially —
    // the difference between seconds and minutes at a few hundred repos.
    let results: Vec<Value> = crate::runner::map_bounded(targets.as_slice(), |s| {
        if guard_worktree && let Some(reason) = worktree_block(s) {
            return json!({ "repo": s.id.0, "ok": false, "skipped": true, "message": reason });
        }
        match op(s) {
            Outcome::Done(message) => json!({ "repo": s.id.0, "ok": true, "message": message }),
            Outcome::Skipped(message) => {
                json!({ "repo": s.id.0, "ok": false, "skipped": true, "message": message })
            }
            Outcome::Failed(message) => json!({ "repo": s.id.0, "ok": false, "message": message }),
        }
    });
    let ok = results.iter().filter(|r| r["ok"] == true).count();
    audit(tool, &selector, &targets, ok);
    Ok(json!({ "targets": targets.len(), "results": results }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktree_block_flags_conflicts_and_operations() {
        let mut repos = cohors_core::demo::fleet(0);
        repos[0].worktree.conflicted = 2;
        repos[1].operation = Some(cohors_core::RepoOperation::Rebase);
        repos[2].worktree.conflicted = 0;
        repos[2].operation = None;

        assert!(
            worktree_block(&repos[0])
                .expect("conflicts block")
                .contains("2 unresolved conflicts")
        );
        assert!(
            worktree_block(&repos[1])
                .expect("operation blocks")
                .contains("rebase in progress")
        );
        assert_eq!(worktree_block(&repos[2]), None);
    }

    #[test]
    fn command_matches_globs() {
        assert!(command_matches("cargo *", "cargo build --release"));
        assert!(command_matches("git *", "git status -s"));
        assert!(!command_matches("git *", "rm -rf /"));
        assert!(command_matches("*", "anything goes"));
        assert!(command_matches("exact", "exact"));
        assert!(!command_matches("exact", "exactly"));
    }
}
