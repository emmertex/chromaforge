"""Tests for pr-check.py: python3 -m unittest discover -s .github/scripts -p 'test_*.py'"""

import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("pr_check", os.path.join(HERE, "pr-check.py"))
check = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(check)

with open(os.path.join(HERE, "..", "PULL_REQUEST_TEMPLATE.md"), encoding="utf-8") as f:
    TEMPLATE = f.read()

GOOD = """Fixes #12

## Problem

Folders were skipped.

## Change

They are read.

## How it was checked

A test that failed without it.

User Manual: none, no user-visible change
"""

CODE = [{"filename": "crates/engine/src/import.rs", "additions": 30, "deletions": 4}]


def pr(title="Issue #12: folders are read", body=GOOD, **more):
    return {"title": title, "body": body, "user": {"type": "User"}, **more}


def run(value, files=CODE):
    failures, warnings, skipped = check.check(TEMPLATE, value, files)
    return [f for f, _ in failures], [w for w, _ in warnings], skipped


class Titles(unittest.TestCase):
    def test_the_three_forms_pass(self):
        for title in ("Issue #12: x", "LR-IMP-FORMATS: x", "M2.3: local Laplacian", "Catalog: x", "Issue tracker: x", "Issues: x"):
            self.assertEqual(run(pr(title)), ([], [], None), title)

    def test_other_titles_fail(self):
        for title in ("Fix the crash", "Issue 12: x", "Issue #: x", "Catalog:", ""):
            self.assertEqual(run(pr(title))[0], ["Title form"], title)


class Body(unittest.TestCase):
    def test_a_missing_or_empty_section_is_named(self):
        for heading in check.HEADINGS:
            gone = GOOD.replace(f"## {heading}\n", "")
            self.assertIn(f"No `## {heading}` section", run(pr(body=gone))[0], heading)
        empty = GOOD.replace("They are read.", "<!-- later -->")
        self.assertEqual(run(pr(body=empty))[0], ["`## Change` is empty"])

    def test_the_untouched_template_fails_on_each_blank(self):
        self.assertEqual(
            run(pr(body=TEMPLATE))[0],
            [
                "`## Problem` is empty",
                "`## Change` is empty",
                "`## How it was checked` is empty",
                "A template comment is left in",
                "`Fixes #` has no number",
                "No `Fixes #123` or `Part of #123`",
                "No `User Manual:` line",
                "`Not in this PR:` is blank",
                "`Release note:` is blank",
                "`Second reader:` is blank",
            ],
        )

    def test_a_label_filled_in_below_it_and_a_subheading_pass(self):
        body = GOOD.replace("They are read.", "### Engine\n\nThey are read.")
        for value in ("- video", "#45 covers video", "```\nvideo\n```"):
            self.assertEqual(run(pr(body=f"{body}\n**Not in this PR:**\n\n{value}\n"))[0], [], value)

    def test_a_section_holding_only_a_fenced_block_is_not_empty(self):
        body = GOOD.replace("They are read.", "```\nok: 12 passed\n```")
        self.assertEqual(run(pr(body=body))[0], [])

    def test_github_link_forms_count_and_an_empty_bold_manual_line_does_not(self):
        for line in ("Fixes o/r#12", "**Fixes** #12", "__Fixes__ #12", "Closes https://github.com/o/r/issues/12"):
            self.assertEqual(run(pr(body=GOOD.replace("Fixes #12", line)))[0], [], line)
        bold = GOOD.replace("User Manual: none, no user-visible change", "**User Manual:**")
        self.assertIn("No `User Manual:` line", run(pr(body=bold))[0])

    def test_inline_backticks_at_the_start_of_a_line_hide_nothing(self):
        body = GOOD.replace("They are read.", "```read``` is new.")
        self.assertEqual(run(pr(body=body))[0], [])

    def test_the_licence_conversion_template_is_not_held_to_these_sections(self):
        self.assertEqual(run(pr(body="## What this converts\n\ncrates/x"))[0], [])

    def test_a_comment_that_is_not_the_templates_or_is_quoted_passes(self):
        for extra in ("<!-- added by a bot -->", "`<!-- What you changed and where. -->`"):
            self.assertEqual(run(pr(body=GOOD + extra))[0], [], extra)

    def test_only_an_issue_title_has_to_name_its_issue(self):
        body = GOOD.replace("Fixes #12", "")
        self.assertEqual(run(pr(body=body))[0], ["No `Fixes #123` or `Part of #123`"])
        for title in ("Catalog: folders are read", "LR-IMP-FORMATS: folders are read"):
            self.assertEqual(run(pr(title, body))[0], [], title)

    def test_no_issue_and_no_manual_line_fail(self):
        body = GOOD.replace("Fixes #12", "").replace("User Manual:", "Manual pages")
        self.assertEqual(
            run(pr(body=body))[0],
            ["No `Fixes #123` or `Part of #123`", "No `User Manual:` line"],
        )
        self.assertEqual(run(pr(body=GOOD.replace("Fixes", "Part of")))[0], [])


class Excused(unittest.TestCase):
    short = GOOD.replace("Fixes #12", "").replace("User Manual: none, no user-visible change", "")

    def test_a_translation_or_one_line_fix_needs_only_the_sections(self):
        for files in (
            [{"filename": "crates/ui-egui/locales/de.json", "additions": 90, "deletions": 9}],
            [
                {"filename": "crates/raw/src/lib.rs", "additions": 1, "deletions": 1},
                {"filename": "crates/raw/tests/it.rs", "additions": 20, "deletions": 0},
                {"filename": "docs/changelog/unreleased/x.md", "additions": 3, "deletions": 0},
                {"filename": "docs/manual-site/x.mdx", "additions": 3, "deletions": 3},
            ],
        ):
            self.assertEqual(run(pr(body=self.short), files)[0], [], files)
        for name in ("docs/manual-site/a.md", "docs/changelog/unreleased/x.md"):
            only = [{"filename": name, "additions": 1, "deletions": 1}]
            self.assertEqual(run(pr(body=self.short), only)[0], [], name)
        two = [{"filename": "crates/raw/src/lib.rs", "additions": 2, "deletions": 1}]
        self.assertEqual(len(run(pr(body=self.short), two)[0]), 2)
        renamed = [{"filename": "crates/raw/src/x.rs", "additions": 0, "deletions": 0}]
        self.assertEqual(len(run(pr(body=self.short), renamed)[0]), 2)

    def test_bots_and_our_own_batch_and_sync_branches_are_not_checked(self):
        bot = pr("bump", "", user={"type": "Bot"})
        self.assertEqual(run(bot), ([], [], "opened by a bot"))
        ours = {"repo": {"full_name": "o/r"}}
        for ref in ("staging", "main", "sync/main-to-staging-2026-01-01"):
            value = pr("sync", "", head={"ref": ref, **ours}, base=ours)
            self.assertEqual(run(value)[2], "a batch or sync pull request", ref)
        for way in ("into", "to"):
            self.assertIsNotNone(run(pr(f"Sync main {way} staging after 26.1", ""))[2])
        fork = pr("x", "", head={"ref": "sync/x", "repo": {"full_name": "f/r"}}, base=ours)
        self.assertIsNone(run(fork)[2])


class Warnings(unittest.TestCase):
    ui = [{"filename": "crates/ui-egui/src/menus.rs", "additions": 9, "deletions": 0}]

    def test_ui_source_without_notes_warns_and_does_not_fail(self):
        body = GOOD.replace("none, no user-visible change", "develop.md")
        failures, warnings, _ = run(pr(body=body), self.ui)
        self.assertEqual((failures, len(warnings)), ([], 2))

    def test_a_manual_page_quiets_its_warning_and_tests_are_not_ui_source(self):
        body = GOOD.replace("none, no user-visible change", "develop.md")
        page = [{"filename": "docs/manual-site/src/content/docs/develop.md"}]
        note = [{"filename": "docs/changelog/unreleased/2026-01-01-x.md"}]
        self.assertEqual(run(pr(body=body), self.ui + page + note)[1], [])
        tests = [{"filename": "crates/ui-egui/src/tests_menus.rs"}]
        self.assertEqual(run(pr(body=body), tests)[1], [])

    def test_a_note_and_a_manual_answer_quiet_them(self):
        note = {"filename": "docs/changelog/unreleased/2026-01-01-x.md"}
        self.assertEqual(run(pr(), self.ui + [note])[1], [])


class Hostile(unittest.TestCase):
    nasty = '$(rm -rf ~) `id` ${{ secrets.X }} "; exit 0; <script>\x00‮'

    def test_nothing_from_the_pull_request_reaches_the_report(self):
        failures, warnings, skipped = check.check(TEMPLATE, pr(self.nasty, self.nasty), CODE)
        out = check.report(failures, warnings, skipped)
        for piece in ("rm -rf", "secrets", "<script>", "‮"):
            self.assertNotIn(piece, out)
        self.assertTrue(failures)

    def test_wrong_types_and_huge_text_do_not_crash(self):
        for value in (None, [], 7, {"title": 5, "body": ["x"], "head": 3, "base": "y"}):
            for files in (None, 3, [None, 4, {"filename": 9}], [[{"filename": "a"}]]):
                check.check(TEMPLATE, value, files)
        for body in ("<!--" * 200_000, "```\n" * 100_000, "#" * 500_000, "- " * 200_000):
            check.check(TEMPLATE, pr("a" * 500_000, body), CODE)

    def test_the_command_reads_paged_files_and_reports_a_bad_input(self):
        with tempfile.TemporaryDirectory() as tmp:
            paths = [os.path.join(tmp, n) for n in ("t", "p", "f")]
            # Two pages, as `gh api --paginate` writes them: the second one must be read.
            pages = json.dumps(CODE) + json.dumps(Warnings.ui)
            for path, data in zip(paths, (TEMPLATE, json.dumps(pr()), pages)):
                with open(path, "w", encoding="utf-8") as f:
                    f.write(data)
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                self.assertEqual(check.main(paths), 0)
                self.assertIn("no release note", out.getvalue())
                with open(paths[1], "w", encoding="utf-8") as f:
                    f.write(json.dumps(pr("bad title")))
                self.assertEqual(check.main(paths), 1)
                with open(paths[1], "w", encoding="utf-8") as f:
                    f.write("[" * 100_000)
                self.assertEqual(check.main(paths), 2)
            self.assertIn("Nothing is missing", out.getvalue())


if __name__ == "__main__":
    unittest.main()
