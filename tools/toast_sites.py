#!/usr/bin/env python3
"""List every place the app raises an on-screen message, and keep `crates/ui-egui/toasts.json` true to the source.

    python3 tools/toast_sites.py            update toasts.json: new sites are added, gone ones dropped, classes kept
    python3 tools/toast_sites.py --list     print every site with file:line (the file has no line numbers)
    python3 tools/toast_sites.py --check    exit 1 when toasts.json differs from the source, or a site has no class

Reads source only; runs nothing. A site is a call of one of the entry points below, outside test code (`tests_*.rs`,
`headless.rs`, `tests/`, and anything after a file's `#[cfg(test)] mod`). Each gets a key (file, function, entry point and
the message's first string literal, numbered when the same one repeats), so an edit above a site doesn't change its entry.

Classes (`CLASSES`): `failure` (something went wrong), `refusal` (the app declined a request and says why), `guidance`
(tells the person what to do next), `progress` (work started or still going), `result` (reports what a finished action
did), `button` (a message with a button), `sticky` (stays until dismissed), `pill` (repeats what the on-screen pill
already says), `script` (raised on request of a control-channel script or a test button). Entry points that fix the class (`toast_error`, `report`, `toast_with_action`, `Toast::sticky`, and
`Toast::new` / `toast_as` with an Error kind) get it by themselves; the plain `toast` calls are classed by hand, and the
script keeps what was written. A new site is `unclassified` until someone reads it.
"""
import json
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))
LIST = os.path.join(ROOT, "crates", "ui-egui", "toasts.json")
SCAN = ["crates", "apps"]
CLASSES = ["failure", "refusal", "guidance", "progress", "result", "button", "sticky", "pill", "script"]
TEST_FILE = re.compile(r"(^|/)(tests_[^/]*\.rs|tests\.rs|headless\.rs)$|/tests/")

# entry point -> (index of the text argument, class it fixes or None). Arguments are counted after the receiver.
CALLS = {
    "toast": (1, None),
    "toast_error": (1, "failure"),
    "toast_as": (2, None),
    "toast_with_action": (1, "button"),
    "report": (1, "failure"),
    "show_toast": (0, None),
    "clear_toast": (0, None),
}
CALL_RE = re.compile(r"(?<![A-Za-z0-9_])(?:\.\s*)?(toast_with_action|toast_error|toast_as|clear_toast|show_toast|report|toast)\s*\(")
CTOR_RE = re.compile(r"(?<![A-Za-z0-9_])Toast\s*::\s*(new|sticky)\s*\(")
FN_RE = re.compile(r"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)")


def mask(src):
    """Same length as `src`, with comments blanked and string contents replaced by `\0`-free filler, so a paren or a
    keyword inside a string or comment is never taken for code. Strings keep their quotes; their text is read from `src`."""
    out = list(src)
    i, n = 0, len(src)
    while i < n:
        c = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j < 0 else j
            for k in range(i, j):
                out[k] = " "
            i = j
        elif src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif src.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            for k in range(i, j):
                if out[k] != "\n":
                    out[k] = " "
            i = j
        elif c == "r" and re.match(r'r#*"', src[i:i + 12]) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            hashes = len(re.match(r"r(#*)", src[i:]).group(1))
            start = i + 1 + hashes + 1
            end = src.find('"' + "#" * hashes, start)
            end = n if end < 0 else end
            for k in range(start, end):
                if out[k] != "\n":
                    out[k] = "x"
            i = end + 1 + hashes
        elif c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            for k in range(i + 1, min(j, n)):
                if out[k] != "\n":
                    out[k] = "x"
            i = j + 1
        elif c == "'":
            m = re.match(r"'(\\.[^']{0,8}|[^\\'])'", src[i:i + 12])
            if m:
                for k in range(i + 1, i + len(m.group(0)) - 1):
                    out[k] = "x"
                i += len(m.group(0))
            else:
                i += 1
        else:
            i += 1
    return "".join(out)


def split_args(masked, start):
    """`start` is just past the opening paren. Returns ([(a, b)] argument spans, index past the closing paren)."""
    depth, i, a, spans = 1, start, start, []
    n = len(masked)
    while i < n and depth:
        c = masked[i]
        if c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
            if depth == 0:
                if masked[a:i].strip():
                    spans.append((a, i))
                break
        elif c == "," and depth == 1:
            spans.append((a, i))
            a = i + 1
        elif c == "<" and False:
            pass
        i += 1
    return spans, i + 1


def first_literal(src, a, b):
    m = re.search(r'"((?:[^"\\]|\\.)*)"', src[a:b], re.S)
    return re.sub(r"\s+", " ", m.group(1)).strip() if m else None


def expr_label(src, a, b):
    return "<" + re.sub(r"\s+", " ", src[a:b]).strip()[:60] + ">"


def is_test_cut(src):
    m = re.search(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub\s+)?mod\s", src)
    return m.start() if m else len(src)


def sites_in(path, rel):
    with open(path, encoding="utf-8", errors="replace") as f:
        src = f.read()
    src = src[:is_test_cut(src)]
    masked = mask(src)
    fns = [(m.start(), m.group(1)) for m in FN_RE.finditer(masked)]
    out = []

    def enclosing(pos):
        name = "<module>"
        for p, nm in fns:
            if p > pos:
                break
            name = nm
        return name

    def line(pos):
        return src.count("\n", 0, pos) + 1

    for m in CTOR_RE.finditer(masked):
        spans, _ = split_args(masked, m.end())
        kind = m.group(1)
        if kind == "sticky":
            ta, cls, call = 1, "sticky", "Toast::sticky"
        else:
            ta, cls, call = 1, None, "Toast::new"
            if spans and re.search(r"ToastKind\s*::\s*Error", masked[spans[0][0]:spans[0][1]]):
                cls = "failure"
        if len(spans) > ta:
            a, b = spans[ta]
            text = first_literal(src, a, b) or expr_label(src, a, b)
        else:
            text = "<?>"
        out.append((m.start(), call, text, cls, enclosing(m.start())))

    for m in CALL_RE.finditer(masked):
        name = m.group(1)
        before = masked[max(0, m.start() - 4):m.start() + 1]
        if re.search(r"\bfn\s+$", masked[max(0, m.start() - 8):m.start()] + masked[m.start():m.start() + 0]):
            continue
        if re.search(r"\bfn\s*$", masked[max(0, m.start() - 8):m.start(1)]):
            continue
        spans, _ = split_args(masked, m.end())
        first = masked[spans[0][0]:spans[0][1]].strip() if spans else ""
        # the entry points take the egui context first; `report(key)` on the eye strip and the like are not ours
        if name in ("toast", "toast_error", "toast_as", "toast_with_action", "report") and not re.search(r"\bctx\b|\bcontext\b|egui_ctx|\bc\b", first):
            continue
        idx, cls = CALLS[name]
        if name == "show_toast" and re.search(r"Toast\s*::\s*(new|sticky)\s*\(", masked[spans[0][0]:spans[0][1]] if spans else ""):
            continue  # counted at its constructor
        call = name
        if name == "toast_as" and len(spans) > 1 and re.search(r"ToastKind\s*::\s*Error", masked[spans[1][0]:spans[1][1]]):
            cls = "failure"
        if name == "clear_toast":
            cls = "clear"
        if len(spans) > idx:
            a, b = spans[idx]
            if name == "report":
                text = expr_label(src, a, b)
            else:
                text = first_literal(src, a, b) or expr_label(src, a, b)
        else:
            text = "<?>"
        out.append((m.start(1), call, text, cls, enclosing(m.start())))

    out.sort()
    return [(line(p), call, text, cls, fn) for p, call, text, cls, fn in out]


def survey():
    found = []
    for top in SCAN:
        for dp, dns, fns in os.walk(os.path.join(ROOT, top)):
            dns[:] = [d for d in dns if d not in ("target", "node_modules", ".git")]
            for fn in fns:
                if not fn.endswith(".rs"):
                    continue
                path = os.path.join(dp, fn)
                rel = os.path.relpath(path, ROOT)
                if TEST_FILE.search("/" + rel):
                    continue
                for ln, call, text, cls, enc in sites_in(path, rel):
                    found.append({"file": rel, "line": ln, "fn": enc, "call": call, "text": text, "auto": cls})
    found.sort(key=lambda s: (s["file"], s["line"]))
    seen = {}
    for s in found:
        k = f'{s["file"]}::{s["fn"]}::{s["call"]}::{s["text"]}'
        seen[k] = seen.get(k, 0) + 1
        s["key"] = k if seen[k] == 1 else f"{k}#{seen[k]}"
    return found


def load():
    try:
        with open(LIST, encoding="utf-8") as f:
            return {s["key"]: s for s in json.load(f)["sites"]}
    except (OSError, ValueError, KeyError):
        return {}


def merged(found, old):
    sites = []
    for s in found:
        prev = old.get(s["key"], {})
        cls = s["auto"] or prev.get("class") or "unclassified"
        row = {"key": s["key"], "class": cls}
        if prev.get("note"):
            row["note"] = prev["note"]
        if prev.get("mixed"):
            row["mixed"] = prev["mixed"]
        sites.append(row)
    return sites


def main(argv):
    mode = "update"
    if "--list" in argv:
        mode = "list"
    elif "--check" in argv:
        mode = "check"
    found = survey()
    old = load()
    if mode == "list":
        for s in found:
            cls = s["auto"] or old.get(s["key"], {}).get("class") or "unclassified"
            print(f'{s["file"]}:{s["line"]}\t{s["call"]}\t{cls}\t{s["text"]}')
        print(f"{len(found)} site(s)", file=sys.stderr)
        return 0
    sites = merged(found, old)
    doc = json.dumps({"comment": "Every place the app raises an on-screen message, with its class. Made by tools/toast_sites.py; classes are edited by hand.", "classes": CLASSES + ["clear"], "sites": sites}, indent=1, ensure_ascii=False) + "\n"
    if mode == "check":
        problems = []
        new = {s["key"] for s in sites}
        for k in sorted(new - set(old)):
            problems.append(f"not on the list: {k}")
        for k in sorted(set(old) - new):
            problems.append(f"on the list, not in the source: {k}")
        for s in sites:
            if s["class"] == "unclassified":
                problems.append(f'no class: {s["key"]}')
        print("\n".join(problems) or "toasts.json is current")
        return 1 if problems else 0
    with open(LIST, "w", encoding="utf-8") as f:
        f.write(doc)
    counts = {}
    for s in sites:
        counts[s["class"]] = counts.get(s["class"], 0) + 1
    print(f"{len(sites)} site(s): " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
