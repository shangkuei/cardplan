#!/usr/bin/env bash
# Tests for .githooks/commit-msg: each case is "expected-exit<TAB>mode<TAB>message",
# where mode is "commit" (git commit -m or -F), "editor" (git commit with an editor)
# or "title" (--pr-title, as CI runs it).
set -u
# Ignore the developer's own git config (core.commentChar and the like).
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_COUNT=2 GIT_CONFIG_KEY_0=core.commentChar GIT_CONFIG_VALUE_0='#' GIT_CONFIG_KEY_1=core.commentString GIT_CONFIG_VALUE_1='#'
hook="$(dirname "$0")/commit-msg"
tmp="$(mktemp)"
trap 'rm -f "$tmp" "$tmp.err"' EXIT
fail=0
while IFS=$'\t' read -r want mode msg; do
  printf '%b' "$msg" > "$tmp"
  case "$mode" in
    title) "$hook" --pr-title "$tmp" >/dev/null 2>"$tmp.err" ;;
    editor) GIT_EDITOR=vi "$hook" "$tmp" >/dev/null 2>"$tmp.err" ;;
    *) GIT_EDITOR=: "$hook" "$tmp" >/dev/null 2>"$tmp.err" ;;
  esac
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
0	editor	ci: run the title check\n# Please enter the commit message for your changes.
0	editor	\n# Please enter the commit message for your changes.
1	commit	#12 fix totals
1	commit	Merge the links module
0	commit	Merge branch 'main' into feat/x
0	commit	Revert "feat(core): add the links module"
0	commit	Reapply "feat(core): add the links module"
0	commit	amend! feat(core): add the links module
0	commit	feat(core,server): share the links type
1	commit	  feat: x
1	commit	fix: x\n\n  Claude-Session: https://example.com/s
0	editor	test: cover links\n# ------------------------ >8 ------------------------\n+see https://claude.ai/code/x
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
0	editor	# type(scope): description\nfeat: typed under a template
1	commit	# type(scope): description\nfeat: typed under a template
0	commit	Merge remote-tracking branches 'origin/a' and 'origin/b'
CASES
[ "$fail" -eq 0 ] && echo "commit-msg tests passed"
exit "$fail"
