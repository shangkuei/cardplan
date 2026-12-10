#!/usr/bin/env python3
"""Fail if an import fixture holds something that looks like a credential.

Usage: python3 scripts/import-fixtures/scan-secrets.py [dir]   (default fixtures/import)

Patterns cover common token shapes (GitHub, sk- style API keys, AWS, Slack,
JWTs, private keys, basic-auth URLs, key=value assignments of secret-named
fields). Exit 0 when clean, 1 with one line per hit (file, line, pattern
name; the matched text is never printed).
"""
import pathlib
import re
import sys

PATTERNS = {
    "github-token": re.compile(r"\b(gh[pousr]_[A-Za-z0-9]{30,}|github_pat_[A-Za-z0-9_]{40,})"),
    "api-key-sk": re.compile(r"\bsk-(ant-)?[A-Za-z0-9_-]{20,}"),
    "aws-access-key": re.compile(r"\b(AKIA|ASIA)[A-Z0-9]{16}\b"),
    "slack-token": re.compile(r"\bxox[abprs]-[A-Za-z0-9-]{10,}"),
    "jwt": re.compile(r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}"),
    "private-key": re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----"),
    "url-credentials": re.compile(r"[a-z][a-z0-9+.-]*://[^/\s:@\"']+:[^/\s@\"']+@"),
    "bearer": re.compile(r"\bBearer\s+[A-Za-z0-9._~+/-]{20,}"),
    "secret-assignment": re.compile(
        r"(?i)\b(password|passwd|secret|token|api[_-]?key|client[_-]?secret)\s*[=:]\s*[\"']?[A-Za-z0-9+/_.-]{12,}"
    ),
}


def main() -> int:
    root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "fixtures/import")
    hits = 0
    files = sorted(p for p in root.rglob("*") if p.is_file())
    for path in files:
        text = path.read_text(encoding="utf-8", errors="replace")
        for number, line in enumerate(text.splitlines(), 1):
            for name, pattern in PATTERNS.items():
                if pattern.search(line):
                    print(f"{path}:{number}: {name}")
                    hits += 1
    print(f"scan-secrets: {len(files)} files, {hits} hits", file=sys.stderr)
    return 1 if hits else 0


if __name__ == "__main__":
    sys.exit(main())
