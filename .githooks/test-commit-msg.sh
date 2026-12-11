#!/usr/bin/env bash
# Tests for .githooks/commit-msg: each case is "expected-exit<TAB>message".
set -u
hook="$(dirname "$0")/commit-msg"
tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT
fail=0
while IFS=$'\t' read -r want msg; do
  printf '%b' "$msg" > "$tmp"
  python3 "$hook" "$tmp" >/dev/null 2>&1
  got=$?
  [ "$got" -ne 0 ] && got=1
  if [ "$got" != "$want" ]; then echo "FAIL (want $want, got $got): $msg"; fail=1; fi
done <<'CASES'
0	feat(core): add the links module
0	fix: refuse an empty title
0	feat(server)!: drop the v1 routes
0	docs(agents): set the commit format\n\nBody.\n\nCo-Authored-By: Claude <noreply@anthropic.com>
0	# comment\nci: run the title check
0	Revert "feat(core): add the links module"
1	Add the links module to core
1	feat add the links module
1	feature(core): add the links module
1	feat(core):add the links module
1	fix: refuse an empty title\n\nClaude-Session: https://claude.ai/code/session_x
1	docs: see https://claude.ai/project/x
CASES
[ "$fail" -eq 0 ] && echo "commit-msg tests passed"
exit "$fail"
