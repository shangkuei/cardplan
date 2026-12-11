#!/usr/bin/env bash
# Tests for .githooks/commit-msg: each case is "expected-exit<TAB>mode<TAB>message",
# where mode is "commit" (the git hook) or "title" (--pr-title, as CI runs it).
set -u
hook="$(dirname "$0")/commit-msg"
tmp="$(mktemp)"
trap 'rm -f "$tmp" "$tmp.err"' EXIT
fail=0
while IFS=$'\t' read -r want mode msg; do
  printf '%b' "$msg" > "$tmp"
  if [ "$mode" = title ]; then "$hook" --pr-title "$tmp" >/dev/null 2>"$tmp.err"
  else "$hook" "$tmp" >/dev/null 2>"$tmp.err"; fi
  got=$?
  if grep -q Traceback "$tmp.err"; then echo "CRASH: $msg"; fail=1; fi
  [ "$got" -ne 0 ] && got=1
  if [ "$got" != "$want" ]; then echo "FAIL (want $want, got $got, $mode): $msg"; fail=1; fi
done <<'CASES'
0	commit	feat(core): add the links module
0	commit	fix: refuse an empty title
0	commit	feat(server)!: drop the v1 routes
0	commit	docs(agents): set the commit format\n\nBody.\n\nCo-Authored-By: Claude <noreply@anthropic.com>
1	commit	# comment\nci: run the title check
0	commit	ci: run the title check\n# Please enter the commit message for your changes.
1	commit	\n# Please enter the commit message for your changes.
1	commit	#12 fix totals
0	commit	Merge the links module
0	commit	Merge branch 'main' into feat/x
0	commit	Revert "feat(core): add the links module"
0	commit	Reapply "feat(core): add the links module"
0	commit	amend! feat(core): add the links module
0	commit	feat(core,server): share the links type
1	commit	  feat: x
1	commit	fix: x\n\n  Claude-Session: https://example.com/s
0	commit	test: cover links\n# ------------------------ >8 ------------------------\n+see https://claude.ai/code/x
1	commit	Add the links module to core
1	commit	feat add the links module
1	commit	feature(core): add the links module
1	commit	feat(core):add the links module
1	commit	fix: refuse an empty title\n\nClaude-Session: https://claude.ai/code/session_x
1	commit	docs: see https://claude.ai/project/x
1	commit	fix: x\n\n# session https://claude.ai
0	title	feat(core): add the links module
1	title	
1	title	Revert "feat(core): add the links module"
1	title	Merge the links module
1	title	fixup! core tweaks
0	title	docs: state the claude.ai link rule
1	title	docs: see https://claude.ai
1	commit	feat:  x
1	title	feat: 
1	commit	feat(): x
1	commit	feat(a b): x
1	commit	# type(scope): description\nfeat: typed under a template
0	commit	Merge remote-tracking branches 'origin/a' and 'origin/b'
0	commit	Merge https://github.com/foo/bar
0	commit	Revert abc1234 ("feat: x", 2026-01-01)
1	commit	\n# Please enter the commit message for your changes.\n# ------------------------ >8 ------------------------\n+WIP
0	commit	\n\n
CASES
[ "$fail" -eq 0 ] && echo "commit-msg tests passed"
exit "$fail"
