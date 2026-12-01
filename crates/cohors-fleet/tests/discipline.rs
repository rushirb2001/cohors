//! Structural dependency discipline: front-ends read through the fleet facade.
//!
//! The rule this enforces: **no front-end depends on `cohors-git`,
//! `cohors-github`, or `cohors-launchpad` directly.** Reads funnel through `cohors-fleet` (this crate)
//! and writes through `cohors-actions`, so an adapter change lands in exactly
//! one place instead of flooding into every surface — and a new feature that
//! tries to bypass the funnel fails CI here (its direct import wouldn't even
//! compile without the dep this test forbids declaring). The same mechanism as
//! the action-registry parity test: architecture as a failing test, not a memo.

use std::path::Path;

/// The front-end crates the rule applies to. Add new surfaces here as they
/// appear — forgetting to is caught by `every_front_end_is_listed`.
// Folder names under crates/ (the `cohors` binary crate lives in cohors-tui/).
const FRONT_ENDS: &[&str] = &["cohors-tui", "cohors-mcp", "cohors-web"];

/// Adapters no front-end may name directly.
const FORBIDDEN: &[&str] = &["cohors-git", "cohors-github", "cohors-launchpad"];

fn manifest(krate: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .join(krate)
        .join("Cargo.toml");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {path:?}: {e}"))
}

/// A manifest "names a dependency" when a line starts with that key. Comments
/// and doc strings don't count; a `dep = { workspace = true }` line does.
fn declares_dep(manifest: &str, dep: &str) -> bool {
    manifest.lines().any(|l| {
        let l = l.trim_start();
        !l.starts_with('#')
            && (l.starts_with(&format!("{dep} ")) || l.starts_with(&format!("{dep}=")))
    })
}

#[test]
fn front_ends_never_bypass_the_fleet_facade() {
    for fe in FRONT_ENDS {
        let m = manifest(fe);
        for dep in FORBIDDEN {
            assert!(
                !declares_dep(&m, dep),
                "`{fe}` declares `{dep}` — front-ends must read through cohors-fleet \
                 (and write through cohors-actions), never the raw adapters"
            );
        }
        assert!(
            declares_dep(&m, "cohors-fleet"),
            "`{fe}` doesn't depend on cohors-fleet — every surface reads through the facade"
        );
    }
}

/// Guard the guard: if a new front-end crate appears in the workspace without
/// being added to FRONT_ENDS, fail — the discipline must cover every surface.
#[test]
fn every_front_end_is_listed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let known_non_front_ends = [
        "cohors-core",
        "cohors-config",
        "cohors-git",
        "cohors-github",
        "cohors-actions",
        "cohors-launchpad",
        "cohors-fleet",
    ];
    for entry in std::fs::read_dir(root).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !entry.path().join("Cargo.toml").exists() {
            continue;
        }
        assert!(
            FRONT_ENDS.contains(&name.as_str()) || known_non_front_ends.contains(&name.as_str()),
            "new crate `{name}` — classify it: add to FRONT_ENDS (surface) or \
             known_non_front_ends (library) in cohors-fleet/tests/discipline.rs"
        );
    }
}

// ── One overview, built one way ──────────────────────────────────────────────
//
// `cohors_core::overview` guides the work waiting in a worktree with the
// options engine, which hands it back to an agent only when it is given the
// agents' conversations. An overview built without them says "commit and push"
// where every other surface says "hand it back", so the web page and the editor
// extension once disagreed with `cohors overview`. The rule that prevents it:
// **only `cohors-fleet`'s `overview.rs` calls the core function.** Everything
// else (the CLI, the dashboard, the MCP server, the web server, the live
// payload) goes through `overview_from` / `overview_in` / `overview_with_sessions`,
// whose signatures make the conversations an argument nobody can forget.

/// The only production files allowed to call the core function: the funnel
/// itself, and the browser half of the web page, which (compiled to WASM, with
/// no disk to read) draws an empty overview until the server's arrives.
const OVERVIEW_BUILDERS: &[&str] = &[
    "cohors-fleet/src/overview.rs",
    "cohors-web/src/browser/mod.rs",
];

/// What a direct call into the core's overview looks like.
const CORE_OVERVIEW_CALLS: &[&str] = &["cohors_core::overview(", "cohors_core::overview::overview"];

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Files that are wholly tests, whatever they are named inside: the target of
/// `#[cfg(test)] mod tests;` and `#[cfg(test)] mod test_support;`. They ship
/// nothing, so the scan skips them.
const TEST_ONLY_FILES: &[&str] = &["tests.rs", "test_support.rs"];

/// What a `#[cfg(test)]` attribute is stuck on.
#[derive(Debug, PartialEq)]
enum TestItem {
    /// `mod tests { ... }`: the rest of the file is tests.
    InlineModule,
    /// `mod tests;`: the tests live in their own file (one of
    /// [`TEST_ONLY_FILES`]); the lines after the declaration still ship.
    OutOfLineModule,
    /// A `use`, `fn`, `impl`... that only exists under test; the file goes on.
    Other,
}

/// Classify the item a `#[cfg(test)]` on `lines[at]` applies to: whatever
/// follows the attribute on its own line, or the first line after it that is not
/// another attribute. Returns the kind and the index of the line holding the item.
fn test_item(lines: &[&str], at: usize) -> (TestItem, usize) {
    // `#[cfg(test)] mod tests {` on one line leaves the item after the attribute.
    let same_line = lines[at]
        .trim_start()
        .trim_start_matches("#[cfg(test)]")
        .trim();
    let (item, index) = if same_line.is_empty() {
        let mut j = at + 1;
        while lines
            .get(j)
            .is_some_and(|l| l.trim_start().starts_with("#["))
        {
            j += 1;
        }
        (lines.get(j).copied().unwrap_or("").trim(), j)
    } else {
        (same_line, at)
    };
    // Drop a visibility (`pub`, `pub(crate)`, `pub(super)`) before the keyword.
    let item = match item.strip_prefix("pub") {
        Some(rest) if rest.starts_with(['(', ' ']) => {
            let rest = rest.trim_start();
            match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
                Some((_, after)) => after.trim_start(),
                None => rest,
            }
        }
        _ => item,
    };
    match item.strip_prefix("mod ") {
        // A semicolon ends a declaration; anything else opens a body.
        Some(rest) if rest.trim_end().ends_with(';') => (TestItem::OutOfLineModule, index),
        Some(_) => (TestItem::InlineModule, index),
        None => (TestItem::Other, index),
    }
}

/// The part of a source file that ships: everything before its inline
/// `#[cfg(test)]` module, with comment lines dropped. A file that is wholly
/// tests ([`TEST_ONLY_FILES`]) ships nothing. A `#[cfg(test)] mod tests;`
/// declaration only drops those two lines: the file goes on, because the tests
/// are somewhere else and the code after the declaration still ships.
fn shipped(path: &Path, source: &str) -> String {
    if path
        .file_name()
        .is_some_and(|n| TEST_ONLY_FILES.iter().any(|t| n == *t))
    {
        return String::new();
    }
    let lines: Vec<&str> = source.lines().collect();
    let mut out = String::new();
    // Lines before this index are a test-only declaration, not shipped code.
    let mut skip_until = 0;
    for (i, line) in lines.iter().enumerate() {
        if i < skip_until {
            continue;
        }
        let line_trimmed = line.trim_start();
        // `#[cfg(test)]` over an inline `mod` starts the tests, which run to the
        // end of the file; over a lone `use` or `fn` it does not end the file.
        if line_trimmed.starts_with("#[cfg(test)]") {
            match test_item(&lines, i) {
                (TestItem::InlineModule, _) => break,
                (TestItem::OutOfLineModule, at) => {
                    skip_until = at + 1;
                    continue;
                }
                (TestItem::Other, _) => {}
            }
        }
        if !line_trimmed.starts_with("//") {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

#[test]
fn every_overview_is_built_through_the_fleet_funnel() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut seen_funnel = false;
    let mut files_read = 0;
    let mut main_rs_lines = 0;
    for entry in std::fs::read_dir(crates).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // The core defines the function; everything else is held to the rule.
        if name == "cohors-core" || !entry.path().join("src").is_dir() {
            continue;
        }
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for path in files {
            let source = std::fs::read_to_string(&path).unwrap();
            let relative = path
                .strip_prefix(crates)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let code = shipped(&path, &source);
            files_read += 1;
            if relative == "cohors-tui/src/main.rs" {
                main_rs_lines = code.lines().count();
            }
            let calls = CORE_OVERVIEW_CALLS.iter().any(|call| code.contains(call));
            if OVERVIEW_BUILDERS.contains(&relative.as_str()) {
                seen_funnel |= relative == OVERVIEW_BUILDERS[0] && calls;
                continue;
            }
            assert!(
                !calls,
                "`{relative}` builds an overview with `cohors_core::overview` itself. \
                 Build it with `cohors_fleet::overview_from` (or `overview_in`, or \
                 `overview_with_sessions`): they take the agents' conversations, which \
                 decide what a worktree's step says, so every surface guides the same way"
            );
        }
    }
    // Guard the guard: the scan reached the funnel and saw its call, so the
    // patterns above still match how the call is written.
    assert!(files_read > 50, "the scan read only {files_read} files");
    // ...and it read the binary's whole entry point, `fn main` and the command
    // dispatch included, not just the module list above them (an out-of-line
    // `#[cfg(test)] mod test_support;` once cut the scan off after 14 lines).
    assert!(
        main_rs_lines > 300,
        "the scan read only {main_rs_lines} lines of `cohors-tui/src/main.rs`"
    );
    assert!(
        seen_funnel,
        "`cohors-fleet/src/overview.rs` no longer calls the core's overview in a form \
         this test recognises; update CORE_OVERVIEW_CALLS"
    );
}

#[test]
fn the_scan_reads_only_what_ships() {
    let source = "fn a() { cohors_core::overview(); }\n\
                  // cohors_core::overview( in a comment\n\
                  #[cfg(test)]\nuse std::fmt;\n\
                  fn b() {}\n\
                  #[cfg(test)]\nmod tests { fn c() { cohors_core::overview(); } }\n";
    let code = shipped(Path::new("x.rs"), source);
    assert!(code.contains("fn a()") && code.contains("fn b()"));
    assert!(!code.contains("fn c()") && !code.contains("in a comment"));
    for name in TEST_ONLY_FILES {
        assert_eq!(
            shipped(Path::new("src/ui").join(name).as_path(), source),
            ""
        );
    }
}

/// `#[cfg(test)] mod support;` points at another file, so it ends nothing: the
/// code after it ships and must be scanned. Reading on only at an inline test
/// module is what keeps a call in `fn main` from hiding below a test-only
/// module declaration.
#[test]
fn an_out_of_line_test_module_does_not_end_the_scan() {
    let source = "fn first() {}\n\
                  #[cfg(test)]\nmod support;\n\
                  fn second() { cohors_core::overview(); }\n\
                  #[cfg(test)]\npub(crate) mod tests;\n\
                  #[cfg(test)]\n#[allow(dead_code)]\nmod more;\n\
                  #[cfg(test)] mod same_line_decl;\n\
                  fn third() {}\n\
                  #[cfg(test)]\n#[allow(clippy::all)]\nmod tests {\n    fn hidden() { cohors_core::overview(); }\n}\n\
                  fn after_the_tests() {}\n";
    let code = shipped(Path::new("main.rs"), source);
    assert!(code.contains("fn first()") && code.contains("fn third()"));
    assert!(
        code.contains("fn second() { cohors_core::overview(); }"),
        "the call after the declaration is scanned: {code}"
    );
    // The declarations themselves are not code that ships...
    assert!(!code.contains("mod support") && !code.contains("mod tests;"));
    assert!(!code.contains("mod more") && !code.contains("mod same_line_decl"));
    assert!(!code.contains("cfg(test)"));
    // ...and an inline module (even under a second attribute) still ends it.
    assert!(!code.contains("fn hidden()") && !code.contains("fn after_the_tests()"));

    // Classifying what the attribute sits on.
    let kind = |text: &str| test_item(&text.lines().collect::<Vec<_>>(), 0).0;
    assert_eq!(kind("#[cfg(test)]\nmod t;"), TestItem::OutOfLineModule);
    assert_eq!(kind("#[cfg(test)]\npub mod t;"), TestItem::OutOfLineModule);
    assert_eq!(
        kind("#[cfg(test)]\npub(super) mod t;"),
        TestItem::OutOfLineModule
    );
    assert_eq!(kind("#[cfg(test)]\nmod t {"), TestItem::InlineModule);
    assert_eq!(
        kind("#[cfg(test)]\npub(crate) mod t {}"),
        TestItem::InlineModule
    );
    assert_eq!(kind("#[cfg(test)]\nuse std::fmt;"), TestItem::Other);
    assert_eq!(kind("#[cfg(test)]\nfn module_helper() {}"), TestItem::Other);
    assert_eq!(kind("#[cfg(test)]\npublic_thing();"), TestItem::Other);
    assert_eq!(kind("#[cfg(test)]"), TestItem::Other);
}
