#!/usr/bin/env python3
"""Tests for scripts/release-notes.py: what a GitHub release's page says.

    python3 scripts/test_release_notes.py

Standard library only. Each test builds a small CHANGELOG, footer and
highlights folder in a temporary directory and points the script at them, so
nothing here depends on (or changes) the real files.
"""

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

# Loading the script below would leave a compiled copy of it beside the
# scripts; a test run should leave nothing behind.
sys.dont_write_bytecode = True

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("release_notes", HERE / "release-notes.py")
notes = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notes)

CHANGELOG = """# Changelog

## [Unreleased]

## [0.9.2] — 2026-11-21

### Fixed

- **A small fix.** The last thing that landed before the release.

## [0.9.1] — 2026-11-20

### Added

- **The headline feature.** What the release is really about, said at
  length over two lines.

### Fixed

- **An older fix.** Detail.

## [0.9.0] — 2026-11-19

### Changed

- **A change.** Detail.

## [0.8.21] — 2026-11-16

### Fixed

- **The previous release.** Not part of this one.
"""

# What cargo-dist writes for the tag v0.9.2, as `gh release view` returns it.
CARGO_DIST = """## Release Notes

### Fixed

- **A small fix.** The last thing that landed before the release.

## Install cohors 0.9.2

### Install prebuilt binaries via shell script

```sh
curl -LsSf https://example.com/cohors-installer.sh | sh
```

## Download cohors 0.9.2

| File | Platform |
|---|---|
| cohors-aarch64-apple-darwin.tar.xz | Apple Silicon macOS |
"""

FOOTER = "<!-- cohors:install-footer -->\n\n## More ways to install cohors {version}\n"


class Page(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        (root / "CHANGELOG.md").write_text(CHANGELOG, encoding="utf-8")
        (root / "footer.md").write_text(FOOTER, encoding="utf-8")
        (root / "highlights").mkdir()
        self.highlights = root / "highlights"
        self.saved = (notes.CHANGELOG, notes.FOOTER, notes.HIGHLIGHTS)
        notes.CHANGELOG = root / "CHANGELOG.md"
        notes.FOOTER = root / "footer.md"
        notes.HIGHLIGHTS = self.highlights

    def tearDown(self):
        notes.CHANGELOG, notes.FOOTER, notes.HIGHLIGHTS = self.saved
        self.tmp.cleanup()

    def headings(self, page):
        return [line for line in page.splitlines() if line.startswith(("## ", "### 0."))]

    def test_several_versions_open_with_one_line_for_each_change(self):
        page = notes.page(CARGO_DIST, "0.9.2", since="0.8.21")
        top = page[: page.index("## Install cohors 0.9.2")]
        self.assertTrue(top.startswith(
            "## Release Notes\n\nThis release covers 3 versions, 0.9.0 through 0.9.2."))
        # Every version's changes, one line each, the headline among them.
        self.assertIn("- **The headline feature.**\n", top)
        self.assertIn("- **A small fix.**\n", top)
        self.assertIn("- **A change.**\n", top)
        # What is new comes first, though the newest version is a lone fix:
        # the page must not open with the smallest change.
        kinds = [line for line in top.splitlines() if line.startswith("### ")]
        self.assertEqual(kinds, ["### Added", "### Changed", "### Fixed"])
        first_bullet = next(line for line in top.splitlines() if line.startswith("- "))
        self.assertEqual(first_bullet, "- **The headline feature.**")
        # Within a kind, the newest version's entries lead.
        self.assertLess(top.index("A small fix"), top.index("An older fix"))
        # Only the first sentence: the detail is further down.
        self.assertNotIn("said at", top)
        self.assertNotIn("The previous release", page)
        # Then what cargo-dist wrote, every version in full (the tagged one
        # too, moved down from the top), and the footer.
        self.assertEqual(self.headings(page), [
            "## Release Notes",
            "## Install cohors 0.9.2",
            "## Download cohors 0.9.2",
            "## Also in this release",
            "### 0.9.2", "### 0.9.1", "### 0.9.0",
            "## More ways to install cohors 0.9.2",
        ])
        full = page[page.index("## Also in this release"):]
        self.assertIn("### 0.9.2\n\n#### Fixed\n\n- **A small fix.** The last thing", full)
        self.assertIn("What the release is really about, said at\n  length", full)
        # Nothing cargo-dist wrote about installing is lost or repeated.
        self.assertEqual(page.count("curl -LsSf https://example.com/cohors-installer.sh"), 1)
        self.assertEqual(page.count("cohors:install-footer"), 1)

    def test_highlights_written_for_the_release_open_the_page(self):
        (self.highlights / "0.9.2.md").write_text(
            "cohors 0.9 is about worktrees.\n\n### One repository\n\nIts checkouts are the rows.\n",
            encoding="utf-8")
        page = notes.page(CARGO_DIST, "0.9.2", since="0.8.21")
        self.assertTrue(page.startswith(
            "## Release Notes\n\ncohors 0.9 is about worktrees.\n\n### One repository\n\n"
            "Its checkouts are the rows.\n\n## Install cohors 0.9.2\n"))
        # The words are the maintainer's: no generated summary beside them.
        self.assertNotIn("This release covers", page)
        self.assertIn("\n## Also in this release\n\n### 0.9.2\n\n#### Fixed\n", page)

    def test_highlights_for_another_version_are_ignored(self):
        (self.highlights / "0.9.1.md").write_text("Last release's words.\n", encoding="utf-8")
        page = notes.page(CARGO_DIST, "0.9.2", since="0.8.21")
        self.assertNotIn("Last release's words", page)
        self.assertIn("This release covers 3 versions", page)

    def test_a_tag_that_is_not_a_version_names_no_file(self):
        # The version comes from a tag name. One shaped like a path must not
        # reach outside the highlights folder.
        (self.highlights.parent / "secret.md").write_text("not for the page\n", encoding="utf-8")
        self.assertIsNone(notes.highlights("../secret"))
        self.assertIsNone(notes.highlights("0.9.2/../../secret"))
        (self.highlights / "0.9.2.md").write_text("ours\n", encoding="utf-8")
        self.assertEqual(notes.highlights("0.9.2"), "ours")
        (self.highlights / "1.0.0-rc.1.md").write_text("a pre-release\n", encoding="utf-8")
        self.assertEqual(notes.highlights("1.0.0-rc.1"), "a pre-release")

    def test_one_version_keeps_the_notes_as_they_are(self):
        # The release before this one was 0.9.1: 0.9.2 is all there is, and
        # its own section already leads the page.
        page = notes.page(CARGO_DIST, "0.9.2", since="0.9.1")
        self.assertEqual(
            page, CARGO_DIST + "\n" + FOOTER.replace("{version}", "0.9.2"))
        self.assertNotIn("Also in this release", page)
        # The same with no earlier release at all.
        self.assertEqual(notes.page(CARGO_DIST, "0.9.2"), page)

    def test_one_version_with_highlights_opens_with_them(self):
        (self.highlights / "0.9.2.md").write_text("Why this one matters.\n", encoding="utf-8")
        page = notes.page(CARGO_DIST, "0.9.2", since="0.9.1")
        self.assertTrue(page.startswith("## Release Notes\n\nWhy this one matters.\n\n## Install"))
        self.assertEqual(self.headings(page)[3:5], ["## Also in this release", "### 0.9.2"])

    def test_notes_cargo_dist_did_not_open_are_kept_whole(self):
        # No section for the tag (the CHANGELOG lacked it when cargo-dist
        # ran): its notes start at the install instructions. Nothing is cut.
        body = CARGO_DIST[CARGO_DIST.index("## Install"):]
        page = notes.page(body, "0.9.2", since="0.8.21")
        self.assertTrue(page.startswith("## Release Notes\n\nThis release covers 3 versions"))
        self.assertIn(body, page)

    def test_a_version_the_changelog_lacks_still_gets_its_footer(self):
        page = notes.page(CARGO_DIST, "1.0.0", since="0.8.21")
        self.assertEqual(page, CARGO_DIST + "\n" + FOOTER.replace("{version}", "1.0.0"))


if __name__ == "__main__":
    unittest.main()
