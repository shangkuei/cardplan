#!/usr/bin/env bash
# Fails if the cardplan CLI's dependency graph reaches any workspace crate other
# than cardplan-core, or any database / store crate.
set -euo pipefail

cd "$(dirname "$0")/.."

# Every crate cardplan can link, across all features and targets (normal + build edges).
tree="$(cargo tree -p cardplan --all-features --target all --edges normal,build \
  --prefix none --format '{p}' | awk '{print $1}' | sort -u)"

# Workspace members other than the CLI itself and cardplan-core.
members="$(cargo metadata --format-version 1 --no-deps \
  | python3 -I -c 'import json,sys; print("\n".join(p["name"] for p in json.load(sys.stdin)["packages"]))')"

fail=0
for m in $members; do
  case "$m" in cardplan|cardplan-core) continue ;; esac
  if grep -qx "$m" <<<"$tree"; then
    echo "error: cardplan depends on workspace crate '$m'; only cardplan-core is allowed" >&2
    fail=1
  fi
done

# Database drivers and store code, whatever crate pulls them in.
denied='^(sqlx.*|rusqlite|libsqlite3-sys|sqlite.*|tokio-postgres|postgres.*|diesel.*|sea-orm.*|worker.*|cardplan-store.*|cardplan-worker)$'
if bad="$(grep -E "$denied" <<<"$tree")"; then
  echo "error: cardplan's dependency graph contains store or database crates:" >&2
  sed 's/^/  /' <<<"$bad" >&2
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "ok: cardplan depends on cardplan-core and client crates only ($(wc -l <<<"$tree") crates checked)"
