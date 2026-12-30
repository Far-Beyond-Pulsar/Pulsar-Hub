#!/usr/bin/env python3
"""Fail if a project template the Hub lists cannot be cloned.

Reads the repository addresses from `get_default_templates` and asks each one
for its HEAD without credentials, which is what a new user does.
"""
import os
import pathlib
import re
import subprocess
import sys

SOURCE = pathlib.Path(__file__).resolve().parent.parent / "crates/hub/src/core/types.rs"

body = SOURCE.read_text(encoding="utf-8").partition("fn get_default_templates")[2]
body = body.partition("\n}\n")[0]
urls = re.findall(r'"(https://[^"]+)"', body)
if not urls:
    sys.exit(f"no template addresses found in {SOURCE}; update this check")

env = dict(os.environ, GIT_TERMINAL_PROMPT="0")
bad = []
for url in urls:
    result = subprocess.run(
        ["git", "-c", "credential.helper=", "ls-remote", "--exit-code", url, "HEAD"],
        capture_output=True, text=True, env=env, timeout=60,
    )
    if result.returncode != 0:
        bad.append((url, result.stderr.strip()))

if bad:
    print("These templates are listed in the Hub but cannot be cloned:")
    for url, error in bad:
        print(f"  {url}\n    {error}")
    sys.exit(1)
print(f"ok: {len(urls)} template(s) can be cloned")
