#!/usr/bin/env bash
# Runs every case in cases.json through verdict.jq and compares the states.
set -euo pipefail

dir=$(cd "$(dirname "$0")" && pwd)
failed=0
count=$(jq length "$dir/cases.json")

for ((i = 0; i < count; i++)); do
  name=$(jq -r ".[$i].name" "$dir/cases.json")
  want=$(jq -c ".[$i].expect" "$dir/cases.json")
  got=$(jq -c ".[$i].input" "$dir/cases.json" | jq -c -f "$dir/verdict.jq" | jq -c '{codex: .codex.state, hold: .hold.state}') || got="error"
  if [[ "$got" == "$want" ]]; then
    echo "ok   - $name"
  else
    echo "FAIL - $name: want $want, got $got"
    failed=$((failed + 1))
  fi
done

echo "$((count - failed)) passed, $failed failed"
[[ $failed -eq 0 ]]
