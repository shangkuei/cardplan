#!/usr/bin/env bash
# Fails if a crate under crates/plugins/ links anything that cardplan-core does not
# already link: another workspace crate, or an outside crate core does not use.
set -euo pipefail

cd "$(dirname "$0")/.."

# Every crate $1 can link, itself included, across all features and targets (normal +
# build edges; a plugin's tests may use more).
links() {
  cargo tree --locked -p "$1" --all-features --target all --edges normal,build \
    --prefix none --format '{p}' | awk '{print $1}' | sort -u
}

plugins="$(cargo metadata --locked --format-version 1 --no-deps | python3 -I -c '
import json, os, sys
meta = json.load(sys.stdin)
root = os.path.join(meta["workspace_root"], "crates", "plugins", "")
print("\n".join(p["name"] for p in meta["packages"] if p["manifest_path"].startswith(root)))')"
if [ -z "$plugins" ]; then
  echo "error: found no crate under crates/plugins/ to check" >&2
  exit 1
fi

core="$(links cardplan-core)"

fail=0
for plugin in $plugins; do
  tree="$(links "$plugin")"
  if extra="$(grep -vxF -e "$core" -e "$plugin" <<<"$tree")"; then
    echo "error: $plugin links crates that cardplan-core does not; a plugin may depend only on cardplan-core:" >&2
    sed 's/^/  /' <<<"$extra" >&2
    fail=1
  fi
done

if [ "$fail" -ne 0 ]; then
  exit 1
fi
echo "ok: plugin crates link only cardplan-core and what it links ($(wc -w <<<"$plugins") plugins checked)"
