#!/usr/bin/env python3
"""Advisory check of a pull request's title and description (CONTRIBUTING.md, Pull Requests).

    pr-check.py TEMPLATE PR.json FILES.json

PR.json is GitHub's `GET /repos/{repo}/pulls/{n}`, FILES.json its `.../files` (one array, or
one array per page). Prints a Markdown report and exits 1 when something is missing.

Everything in the two JSON files is written by the pull request's author. It is only ever
matched against patterns: never run, and never copied into the report.
"""

import json
import re
import sys

# GitHub limits a description to 65536 characters; anything longer is not read.
MAX_TEXT = 100_000
HEADINGS = ("Problem", "Change", "How it was checked")

TITLE_HELP = (
    "Start the title with `Issue #123: `, a checklist id (`LR-IMP-FORMATS: `) or, with neither, "
    "`Area: summary`."
)


def text(value):
    return value[:MAX_TEXT].replace("\r\n", "\n") if isinstance(value, str) else ""


def child(value, key):
    return value.get(key) if isinstance(value, dict) else None


def squash(value):
    return " ".join(value.split())


def without_code(body):
    """The description without fenced blocks and inline code, which may quote anything."""
    kept, fence = [], None
    for line in body.split("\n"):
        mark = line.lstrip()[:3]
        if fence:
            fence = None if mark == fence else fence
        elif mark == "~~~" or (mark == "```" and "`" not in line.lstrip().lstrip("`")):
            fence = mark
            kept.append("`code`")  # still content, whatever is in it
        else:
            kept.append(re.sub(r"`[^`\n]*`", "`code`", line))
    return "\n".join(kept)


def split_comments(body):
    """(the text outside `<!-- -->`, the text of each comment), in one pass."""
    out, comments, at = [], [], 0
    while True:
        start = body.find("<!--", at)
        if start < 0:
            out.append(body[at:])
            break
        out.append(body[at:start])
        end = body.find("-->", start + 4)
        if end < 0:
            break
        comments.append(squash(body[start + 4 : end]))
        at = end + 3
    return "".join(out), comments


def label(line):
    """The name of a `Label:` line with nothing after the colon, or None."""
    found = re.fullmatch(r"[*_]*([^:*_#<>`|]{1,40}):[*_]*", line.strip())
    return found.group(1).strip() if found else None


def blank_labels(visible, template):
    """The template's `Label:` lines that are in the description with nothing filled in."""
    ours = {label(line) for line in split_comments(template)[0].split("\n")} - {None}
    lines = [line.strip() for line in visible.split("\n") if line.strip()]
    return sorted(
        name
        for at, line in enumerate(lines)
        for name in [label(line)]
        if name in ours
        and (at + 1 == len(lines) or re.match(r"#+(\s|$)", lines[at + 1]) or label(lines[at + 1]) in ours)
    )


def sections(body):
    """Heading (lower case) to the text under it. A `###` heading belongs to its `##` section,
    unless it is one of the required ones. Bare `Label:` lines are not text."""
    required = {h.lower() for h in HEADINGS}
    found, name = {}, None
    for line in body.split("\n"):
        stripped = line.strip()
        title = stripped.lstrip("#").strip().rstrip(":").lower()
        level = len(stripped) - len(stripped.lstrip("#"))
        if level == 2 or (level > 2 and title in required):
            name = title
            found.setdefault(name, "")
        elif name is not None and label(stripped) is None:
            found[name] += stripped + "\n"
    return found


def title_ok(title):
    # "Issue tracker: x" is an area; "Issue 12: x" is a wrong issue title.
    if re.match(r"(?i)issue\b\s*[#\d]", title):
        return re.match(r"Issue #\d+: \S", title) is not None
    return re.match(r"[A-Za-z0-9][^:]{0,60}: \S", title) is not None


def changed_files(pages):
    files = []
    for item in pages if isinstance(pages, list) else []:
        for entry in item if isinstance(item, list) else [item]:
            name = child(entry, "filename")
            if isinstance(name, str):
                files.append(entry)
    return files


def is_test(name):
    base = name.rsplit("/", 1)[-1]
    return "/tests/" in name or base == "tests.rs" or base.startswith("tests_")


def is_note(name):
    return name.startswith("docs/changelog/unreleased/")


def is_small(files):
    """A translation or a one-line fix: it needs only the three sections. The release note and
    manual page that go with it don't count towards its size."""
    work = [
        f for f in files
        if not is_note(f["filename"]) and not f["filename"].startswith("docs/manual-site/")
    ]
    work = work or files  # only a manual page or release note: size that
    if not work:
        return False
    if all("/locales/" in f["filename"] and f["filename"].endswith(".json") for f in work):
        return True
    fix = [f for f in work if not is_test(f["filename"])]
    counts = [
        sum(f.get(key) if isinstance(f.get(key), int) else 2 for f in fix)
        for key in ("additions", "deletions")
    ]
    # A rename or a binary file changes no lines and is not a one-line fix.
    return max(counts) == 1


def excused(pr):
    """Why the whole pull request is not checked, or None."""
    if child(child(pr, "user"), "type") == "Bot":
        return "opened by a bot"
    head, base = child(pr, "head"), child(pr, "base")
    repo = child(child(base, "repo"), "full_name")
    if repo and child(child(head, "repo"), "full_name") == repo:
        ref = text(child(head, "ref"))
        if ref in ("main", "staging") or ref.startswith("sync/"):
            return "a batch or sync pull request"
    # A sync can also come from a fork, where the branch name proves nothing.
    if re.match(r"Sync (main|staging) (in)?to staging\b", text(child(pr, "title"))):
        return "a batch or sync pull request"
    return None


def check(template, pr, pages):
    """(failures, warnings, why it was skipped)."""
    reason = excused(pr)
    if reason:
        return [], [], reason
    title, body = text(child(pr, "title")).strip(), text(child(pr, "body"))
    files = changed_files(pages)
    prose = without_code(body)
    failures, warnings = [], []

    if not title_ok(title):
        failures.append(("Title form", TITLE_HELP))

    if "## What this converts" in prose:  # the licence conversion template
        return failures, warnings, None

    visible, left = split_comments(prose)
    parts = sections(visible)
    for heading in HEADINGS:
        content = parts.get(heading.lower())
        if content is None:
            failures.append((f"No `## {heading}` section", "Fill in the pull request template."))
        elif not content.strip():
            failures.append((f"`## {heading}` is empty", "Say what belongs there."))

    ours = {c for c in split_comments(template)[1] if c}
    if any(c in ours for c in left):
        failures.append(("A template comment is left in", "Delete the `<!-- ... -->` comments."))
    if re.search(r"(?im)^[ \t]*(fixes|part of) #[ \t]*$", visible):
        failures.append(("`Fixes #` has no number", "Add the issue number, or delete the line."))

    if not is_small(files):
        repo = r"(?:[\w.-]{1,100}/[\w.-]{1,100})"
        issue = rf"(?:{repo}?#\d|https://github\.com/{repo}/issues/\d)"
        # other titles (`Area: summary`, a checklist id) need have no issue
        if title.startswith("Issue #") and not re.search(
            rf"(?i)(?<![a-z0-9])(?:fix(?:es|ed)?|close[sd]?|resolve[sd]?|part of)(?![a-z0-9])[*_:]* +{issue}", visible
        ):
            failures.append(("No `Fixes #123` or `Part of #123`", "Name the issue this is for."))
        if not re.search(r"(?im)^[ \t>*_-]*(user )?manual[*_ ]*:[*_ ]*[^*_\s]", visible):
            failures.append((
                "No `User Manual:` line",
                "Add `User Manual: <pages updated>` or `User Manual: none, no user-visible change`.",
            ))

        for name in blank_labels(visible, template):
            if not name.lower().endswith("manual"):  # reported above
                failures.append((f"`{name}:` is blank", "Fill it in, or delete the line."))

    names = [f["filename"] for f in files]
    ui = any(
        n.startswith("crates/ui-egui/src/") and n.endswith(".rs") and not is_test(n) for n in names
    )
    if ui and not any(is_note(n) for n in names):
        warnings.append((
            "UI source changed with no release note",
            "If people will notice, add an entry in `docs/changelog/unreleased/`.",
        ))
    said_none = re.search(r"(?im)^[ \t>*_-]*(user )?manual[*_ ]*:[*_ ]*none\b", visible)
    if ui and not said_none and not any(n.startswith("docs/manual-site/") for n in names):
        warnings.append((
            "UI source changed with no manual page",
            "Update `docs/manual-site/`, or write `User Manual: none` with the reason.",
        ))
    return failures, warnings, None


def report(failures, warnings, skipped):
    lines = ["## Pull request description (advisory)", ""]
    if skipped:
        return "\n".join(lines + [f"Not checked: {skipped}."]) + "\n"
    if not failures:
        lines.append("Nothing is missing.")
    for name, items in (("Missing", failures), ("Warnings", warnings)):
        if items:
            lines += ["", f"### {name}", ""] + [f"- **{what}.** {how}" for what, how in items]
    lines += ["", "Rules: `CONTRIBUTING.md`, Pull Requests. This check blocks no merge."]
    return "\n".join(lines) + "\n"


def load(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        raw = f.read()
    # `gh api --paginate` writes one JSON array after another.
    decoder, at, values = json.JSONDecoder(), 0, []
    while raw[at:].strip():
        at += len(raw[at:]) - len(raw[at:].lstrip())
        value, at = decoder.raw_decode(raw, at)
        values.append(value)
    if not values:
        raise ValueError("empty")
    return values[0] if len(values) == 1 else values


def main(argv):
    if len(argv) != 3:
        print("usage: pr-check.py TEMPLATE PR.json FILES.json", file=sys.stderr)
        return 2
    try:
        with open(argv[0], encoding="utf-8") as f:
            template = f.read()
        pr, files = load(argv[1]), load(argv[2])
    except (OSError, ValueError, RecursionError) as err:
        print(f"pr-check: can't read the input ({type(err).__name__})", file=sys.stderr)
        return 2
    failures, warnings, skipped = check(template, pr, files)
    print(report(failures, warnings, skipped), end="")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
