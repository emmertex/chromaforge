#!/usr/bin/env python3
"""Stream an xtask CI command while retaining only its final lines for a failure summary."""
from __future__ import annotations

import argparse
from collections import deque
from pathlib import Path
import subprocess
import sys


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tail-file", required=True, type=Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a command is required")

    tail: deque[str] = deque(maxlen=100)
    process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    assert process.stdout is not None
    for line in process.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        tail.append(line.rstrip("\r\n"))
    result = process.wait()

    try:
        args.tail_file.parent.mkdir(parents=True, exist_ok=True)
        args.tail_file.write_text("\n".join(tail) + ("\n" if tail else ""), encoding="utf-8")
    except OSError as error:
        print(f"Could not save CI output tail: {error}", file=sys.stderr)

    # Put a bounded failure tail directly on the GitHub check annotation. This remains queryable
    # through the API even when Actions' large raw log archive is not yet available.
    if result != 0 and tail:
        diagnostic = "\n".join(list(tail)[-30:])[-8000:]
        diagnostic = diagnostic.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
        print(f"::error title=Linux cargo CI failure details::{diagnostic}", flush=True)
    return result


if __name__ == "__main__":
    raise SystemExit(main())
