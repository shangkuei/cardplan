#!/usr/bin/env bash
# Sets the codex-review and merge-hold commit statuses on a pull request's
# current head, from the Codex reviews and labels on that pull request.
#
# Needs: GH_TOKEN, GITHUB_REPOSITORY, and PR_NUMBER or HEAD_SHA (the open pull
# request with that head is looked up; workflow_run gives no number for forks).
# DRY_RUN=1 prints the statuses instead of posting them.
set -euo pipefail

: "${GITHUB_REPOSITORY:?}"
dir=$(cd "$(dirname "$0")" && pwd)
repo=$GITHUB_REPOSITORY
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Fetches every page of a list endpoint into one JSON array.
fetch_all() {
  local path=$1 out=$2 page=1 chunk
  echo '[]' >"$out"
  while :; do
    chunk="$work/chunk.json"
    gh api "$path?per_page=100&page=$page" >"$chunk"
    jq -s 'add' "$out" "$chunk" >"$out.next" && mv "$out.next" "$out"
    [[ $(jq length "$chunk") -lt 100 ]] && break
    page=$((page + 1))
  done
}

if [[ -z ${PR_NUMBER:-} ]]; then
  : "${HEAD_SHA:?PR_NUMBER or HEAD_SHA is required}"
  fetch_all "repos/$repo/pulls" "$work/open.json"
  PR_NUMBER=$(jq -r --arg sha "$HEAD_SHA" \
    '[.[] | select(.head.sha == $sha and .base.ref == .base.repo.default_branch)][0].number // empty' "$work/open.json")
  if [[ -z $PR_NUMBER ]]; then
    echo "No open pull request has head $HEAD_SHA; nothing to do."
    exit 0
  fi
fi

gh api "repos/$repo/pulls/$PR_NUMBER" >"$work/pr.json"
if [[ $(jq -r .state "$work/pr.json") != open ]]; then
  echo "Pull request #$PR_NUMBER is not open; nothing to do."
  exit 0
fi
# Statuses belong to the commit, so only pull requests into the default branch
# may set them; another pull request with the same head must not overwrite them.
if [[ $(jq -r .base.ref "$work/pr.json") != "$(jq -r .base.repo.default_branch "$work/pr.json")" ]]; then
  echo "Pull request #$PR_NUMBER does not target the default branch; nothing to do."
  exit 0
fi
head=$(jq -r .head.sha "$work/pr.json")
url=$(jq -r .html_url "$work/pr.json")

fetch_all "repos/$repo/issues/$PR_NUMBER/comments" "$work/comments.json"
fetch_all "repos/$repo/pulls/$PR_NUMBER/reviews" "$work/reviews.json"
fetch_all "repos/$repo/pulls/$PR_NUMBER/comments" "$work/review_comments.json"

jq -n \
  --arg head "$head" \
  --slurpfile pr "$work/pr.json" \
  --slurpfile comments "$work/comments.json" \
  --slurpfile reviews "$work/reviews.json" \
  --slurpfile review_comments "$work/review_comments.json" \
  '{head: $head, labels: [$pr[0].labels[].name], comments: $comments[0],
    reviews: $reviews[0], review_comments: $review_comments[0]}' |
  jq -f "$dir/verdict.jq" >"$work/verdict.json"

post() {
  local context=$1 key=$2 state description
  state=$(jq -r ".$key.state" "$work/verdict.json")
  description=$(jq -r ".$key.description" "$work/verdict.json")
  echo "$context on $head: $state ($description)"
  if [[ ${DRY_RUN:-} != 1 ]]; then
    gh api -X POST "repos/$repo/statuses/$head" \
      -f state="$state" -f context="$context" \
      -f description="$description" -f target_url="$url" >/dev/null
  fi
}

post codex-review codex
post merge-hold hold
