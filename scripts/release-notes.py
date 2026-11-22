#!/usr/bin/env python3
"""Release notes for the listings that are rebuilt on every release.

CHANGELOG.md is the one place a release is described. This turns one
version's section of it into what a listing shows, so no listing needs a hand
edit when a release goes out:

  python3 scripts/release-notes.py summary 0.7.7
      One line per entry of the [0.7.7] section: its bold lead, finished to
      the end of its first sentence, under Added / Changed / Fixed.

  python3 scripts/release-notes.py stamp packaging/pypi/README.md 0.7.7
      Puts that summary between the file's `<!-- whats-new:start -->` and
      `<!-- whats-new:end -->` markers. The PyPI workflow runs this before it
      builds the wheels, so pypi.org always shows the release it serves.

  python3 scripts/release-notes.py footer 0.7.7
      packaging/github-release/footer.md with the version filled in: the
      install routes cargo-dist does not write into the GitHub Release.
      `page` (below) ends the release's notes with it.

  python3 scripts/release-notes.py --since v0.7.7 summary 0.8.3
      Versions are cut as the work lands (scripts/version.sh) and a public
      release covers every one since the previous release (ADR-059): with
      `--since`, `summary` and `stamp` merge all of them.

  python3 scripts/release-notes.py --since v0.7.7 page 0.8.3 < notes.md
      The finished notes of the GitHub release, from the notes cargo-dist
      wrote for it (on standard input). cargo-dist opens them with the tagged
      version's section alone, which for a release of several versions is its
      last and often smallest change. This opens the page with the whole
      release instead: what the maintainer wrote for it in
      packaging/github-release/highlights/0.8.3.md when that file exists,
      otherwise one line for each change of every version covered. Every
      version's full section follows under "Also in this release", then the
      footer. A release of one version with no highlights file keeps
      cargo-dist's notes and gains the footer. See ADR-078.

`--unreleased` reads the [Unreleased] section instead, to preview a release
that has not been cut yet. Without it, a version the CHANGELOG has no section
for stamps a link to the changelog and says so on stderr (the publish goes on).
"""

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHANGELOG = ROOT / "CHANGELOG.md"
FOOTER = ROOT / "packaging" / "github-release" / "footer.md"
HIGHLIGHTS = ROOT / "packaging" / "github-release" / "highlights"
NOTES_HEADING = "## Release Notes"  # how cargo-dist opens the notes it writes
# The kinds of change, in the order Keep a Changelog lists them. A summary
# that merges several versions puts its headings in this order.
KINDS = ["Added", "Changed", "Deprecated", "Removed", "Fixed", "Security"]
REPO = "https://github.com/rushirb2001/cohors"
START, END = "<!-- whats-new:start -->", "<!-- whats-new:end -->"


def section(text, version):
    """The body of the `## [version]` section, or None if there is none."""
    body, found = [], False
    for line in text.splitlines():
        if line.startswith("## "):
            if found:
                break
            m = re.match(r"## \[([^\]]+)\]", line)
            found = bool(m) and m.group(1) == version
            continue
        if found:
            body.append(line)
    return "\n".join(body) if found else None


def groups(body):
    """The section's first paragraph (if it has one before any `###`), and
    its `### Heading` groups as (heading, [entry]) with each entry's wrapped
    lines joined. Nested bullets belong to their entry and are dropped."""
    intro, out, current = [], [], None
    for line in body.splitlines():
        if line.startswith("### "):
            current = (line[4:].strip(), [])
            out.append(current)
        elif current is None:
            if line.strip():
                intro.append(line.strip())
            elif intro:
                current = ("", [])  # the first paragraph is over
        elif line.startswith("- "):
            current[1].append(line[2:].strip())
        elif line.startswith("  ") and line.strip() and current[1]:
            if not line.strip().startswith("- "):
                current[1][-1] += " " + line.strip()
    return " ".join(intro), [g for g in out if g[0] and g[1]]


def words(text):
    return len(text.replace("**", "").replace("`", "").split())


def lead(entry):
    """An entry cut to its first sentence. A bold lead that is a sentence of
    its own ends there; otherwise the cut is the first `. ` (or a `:`/`;` once
    five words have been said) outside code spans and parentheses."""
    in_code = in_bold = False
    depth = 0
    i, n = 0, len(entry)
    while i < n:
        c = entry[i]
        if c == "`":
            in_code = not in_code
        elif not in_code and entry.startswith("**", i):
            in_bold = not in_bold
            if not in_bold and entry[i - 1] == ".":
                return entry[: i + 2]
            i += 2
            continue
        elif not in_code and c == "(":
            depth += 1
        elif not in_code and c == ")" and depth:
            depth -= 1
        elif not in_code and not in_bold and depth == 0:
            at_break = i + 1 == n or entry[i + 1] == " "
            if c == "." and at_break:
                return entry[: i + 1]
            if c in ":;" and at_break and words(entry[:i]) >= 5:
                return entry[:i].rstrip() + "."
        i += 1
    return entry if entry.endswith(".") else entry + "."


def versions_since(text, version, since):
    """The CHANGELOG's versions from `version` back to, not including, `since`
    (the previous public release), newest first. Versions are cut as the work
    lands and a public release covers all of them (ADR-059)."""
    out, on = [], False
    for line in text.splitlines():
        m = re.match(r"## \[([^\]]+)\]", line)
        if not m or m.group(1) == "Unreleased":
            continue
        v = m.group(1)
        if v == version:
            on = True
        if on:
            if since and v == since:
                break
            out.append(v)
    return out


def summary(version, unreleased=False, since=None):
    """The Markdown summary of a version (with `since`, of every version since
    that previous release, merged under one set of headings), or None if the
    CHANGELOG lacks it."""
    text = CHANGELOG.read_text(encoding="utf-8")
    if since and not unreleased:
        bodies = [section(text, v) for v in versions_since(text, version, since)]
        bodies = [b for b in bodies if b is not None]
        if not bodies:
            return None
        merged = {}
        order = []
        for b in bodies:
            _, grouped = groups(b)
            for heading, entries in grouped:
                if heading not in merged:
                    merged[heading] = []
                    order.append(heading)
                merged[heading] += entries
        # What is new first, whichever kind of change happened to land last:
        # the newest version is often a lone fix, and its heading would
        # otherwise open the summary of a release full of features.
        order.sort(key=lambda h: KINDS.index(h) if h in KINDS else len(KINDS))
        out = []
        for heading in order:
            out += [f"### {heading}", ""] + [f"- {lead(e)}" for e in merged[heading]] + [""]
        return "\n".join(out).rstrip() + "\n"
    body = section(text, "Unreleased" if unreleased else version)
    if body is None:
        return None
    intro, grouped = groups(body)
    out = [intro, ""] if intro else []
    for heading, entries in grouped:
        out += [f"### {heading}", ""] + [f"- {lead(e)}" for e in entries] + [""]
    return "\n".join(out).rstrip() + "\n"


def stamp(path, version, unreleased=False, since=None):
    text = Path(path).read_text(encoding="utf-8")
    if START not in text or END not in text or text.index(START) > text.index(END):
        sys.exit(f"{path}: needs a {START} line before a {END} line")
    notes = summary(version, unreleased, since)
    if notes is None:
        print(f"CHANGELOG.md has no [{version}] section; {path} links to the changelog instead",
              file=sys.stderr)
        block = f"## What's new\n\nSee the [changelog]({REPO}/blob/main/CHANGELOG.md).\n"
    else:
        block = (f"## What's new in {version}\n\n{notes}\n"
                 f"Full notes: [cohors {version} on GitHub]({REPO}/releases/tag/v{version}).\n")
    head, rest = text.split(START, 1)
    tail = rest.split(END, 1)[1]
    Path(path).write_text(f"{head}{START}\n{block}{END}{tail}", encoding="utf-8")


def highlights(version):
    """What the maintainer wrote to open this release's page, or None. Only
    the file named for the tagged version counts, so last release's words can
    never open this one. The name comes from a tag, so anything that is not
    plainly a version (a path, say) names no file."""
    if not re.fullmatch(r"\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.]+)?", version):
        return None
    path = HIGHLIGHTS / f"{version}.md"
    return path.read_text(encoding="utf-8").strip() if path.is_file() else None


def full_sections(text, versions):
    """`## Also in this release`, then each version's whole CHANGELOG section
    under a heading of its own, with the section's headings one level down."""
    out = "\n## Also in this release\n"
    for v in versions:
        body = section(text, v)
        if body is None:
            continue
        out += (f"\n### {v}\n\n{body.strip()}\n"
                .replace("\n### ", "\n#### ").replace("\n#### " + v, "\n### " + v, 1))
    return out


def page(body, version, since=None):
    """The finished notes of a GitHub release. `body` is what cargo-dist
    wrote: the tagged version's section under `## Release Notes`, then how to
    install and what to download."""
    if not body.endswith("\n"):
        body += "\n"
    text = CHANGELOG.read_text(encoding="utf-8")
    versions = versions_since(text, version, since) if since else [version]
    footer = "\n" + FOOTER.read_text(encoding="utf-8").replace("{version}", version)

    opening = highlights(version)
    if not opening and len(versions) > 1:
        lines = summary(version, since=since)
        if lines:
            opening = (f"This release covers {len(versions)} versions, {versions[-1]} through "
                       f"{versions[0]}. One line for each change; the full notes are under "
                       f"\"Also in this release\".\n\n{lines.rstrip()}")
    if not opening:
        # One version and nothing written for it: its own section already
        # leads the page, which is right.
        return body + footer

    # Take the tagged version's section off the top (it is listed with the
    # others below) and keep everything cargo-dist wrote after it. Notes that
    # do not open the way cargo-dist's do are kept whole, under the opening.
    rest = body
    if body.startswith(NOTES_HEADING):
        following = re.search(r"^## ", body[len(NOTES_HEADING):], flags=re.M)
        rest = body[len(NOTES_HEADING) + following.start():] if following else ""
    sections = full_sections(text, versions) if versions else ""
    return f"{NOTES_HEADING}\n\n{opening}\n\n{rest}{sections}{footer}"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--unreleased", action="store_true",
                        help="read the [Unreleased] section (to preview a release)")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("summary").add_argument("version")
    p = sub.add_parser("stamp")
    p.add_argument("file")
    p.add_argument("version")
    sub.add_parser("footer").add_argument("version")
    sub.add_parser("page").add_argument("version")
    parser.add_argument("--since", help="the previous public release (e.g. v0.7.7): "
                        "cover every version after it, not only this one")
    args = parser.parse_args()
    since = args.since.removeprefix("v") if args.since else None
    version = args.version.removeprefix("v")

    if args.command == "page":
        sys.stdout.write(page(sys.stdin.read(), version, since))
        return
    if args.command == "summary":
        notes = summary(version, args.unreleased, since)
        if notes is None:
            sys.exit(f"CHANGELOG.md has no [{version}] section")
        sys.stdout.write(notes)
    elif args.command == "stamp":
        stamp(args.file, version, args.unreleased, since)
    else:
        sys.stdout.write(FOOTER.read_text(encoding="utf-8").replace("{version}", version))


if __name__ == "__main__":
    main()
