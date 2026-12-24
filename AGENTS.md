# AGENTS.md

Instructions for agents (and people) working on cardplan.

## Workspace

| Path | Crate |
| --- | --- |
| `crates/core/` | `cardplan-core` (lib; must build for `wasm32-unknown-unknown`) |
| `bins/cardplan/` | `cardplan` (CLI; may depend only on `cardplan-core`) |
| `crates/server/` | `cardplan-server` (lib + bin) |
| `crates/plugins/<name>/` | `cardplan-plugin-<name>` (lib; one optional card module, may depend only on `cardplan-core`; `cardplan-server` turns it on with its cargo feature `plugin-<name>`) |

The design is kept outside this repository; the owner points each session to it. If the code and the design disagree, the design wins, unless an entry in `docs/decisions.md` (as on `origin/main`) settles the point; say so in your PR, citing the entry when one applies.

## Checks (CI runs all of these)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo clippy -p cardplan-server --all-targets --no-default-features --locked -- -D warnings   # the server with its plugins off
cargo test --workspace --all-features --locked
cargo build -p cardplan-core --target wasm32-unknown-unknown --locked
scripts/check-cli-deps.sh   # cardplan links nothing but cardplan-core and client crates
scripts/check-plugin-deps.sh   # plugin crates link nothing but cardplan-core and what it links
.githooks/test-commit-msg.sh   # tests for the commit-msg hook (CI also runs the hook on the PR title)
```

Toolchain: latest stable (`rust-toolchain.toml`); CI: GitHub Actions (`.github/workflows/ci.yml`, `.github/workflows/pr-title.yml`). Enable the git hooks once per clone with `git config core.hooksPath .githooks` (this replaces `.git/hooks`); branch commits are checked only once it is set.

## Working conventions

- Tests first for every rule you implement (red, then green).
- Code, comments, commit messages and PR text in English; UI labels in Traditional Chinese (繁體中文).
- Commits, PR titles and PR bodies never mention plan item codes or the names of other projects, and carry no claude.ai links or `Claude-Session:` trailers.
- Data committed to this repository is seed data only.
- No design text (architecture, high-level or low-level design), design links or design document names in the repository. `docs/decisions.md` is the exception: it records low-level behaviour the owner settled, as statements of how the code behaves, without quoting, naming or linking the design.

## Pull requests

These rules apply to every PR, whoever or whatever opens it.

### Raising

- Branch from `main`. Name it `<type>/<short-topic>` (`feat/`, `fix/`, `chore/`, `docs/`, `test/`, `refactor/`); an agent session may use the branch name its harness assigns.
- Commit subjects and the PR title use `type(scope)!: description`, with one of these types: `feat, fix, docs, chore, refactor, test, perf, build, ci, style, revert`. The scope is optional; `!` (or a `BREAKING CHANGE:` footer) marks a breaking change. The PR title becomes the squash commit's subject on `main`, so it follows the format too, and a breaking PR's title carries `!`: the squash body replaces the branch commits, so their footers don't reach `main`. Git's own `Merge`, `Revert "…"`, `Reapply "…"`, `fixup!`, `squash!` and `amend!` subjects are fine on branch commits, but not as a PR title: retitle a GitHub revert PR `revert: …`. The `commit-msg` hook checks commit messages and the `pr-title` check checks the PR title.
- One concern per PR. Size counts changed code lines only; tests, docs, generated files and lockfiles don't count.
  - Up to 1,000 code lines by default. 500–1,000 is the usual size for a feature; smaller is fine.
  - 1,000–1,500 code lines: only with the owner's explicit approval for this PR, asked before it opens. Say in the body that it was approved.
  - Over 1,500: split into sequential PRs.
- Open as a draft. The draft state tracks the local work, in both directions:
  - **Ready** only once every item below holds on the pushed head.
  - **Back to draft** as soon as local work starts again (a review finding to weigh or fix, a bug, a red or pending local check), until the items hold again.

  Raise checklist:
  - [ ] Local checks pass (the commands under *Checks* above). Don't push a commit you know fails locally.
  - [ ] The body fills every section of `.github/pull_request_template.md`. A PR missing a section is not ready.
  - [ ] Anything not verified is named in the body, with the reason.
  - [ ] No unrelated changes (formatting, renames, drive-by fixes) in the diff.
  - [ ] The PR title follows the commit format.
  - [ ] No plan item codes, other project names, claude.ai links, design text or links (see the `docs/decisions.md` exception), or non-seed data.
  - [ ] If `AGENTS.md` or `CLAUDE.md` changed: the instruction-file review (see *Reviewing*) ran on or after the last change to either file.
- Never push to a branch you did not open unless its author asked.

### Reviewing

- Before pushing, fetch `origin` and run local review rounds on `origin/main...HEAD`. Each round runs both local reviewers, each in a fresh context:
  - the `/code-review` skill as `/code-review high origin/main...HEAD` (it runs in a forked context), without `--comment` or `--fix` (findings are weighed before anything changes), and
  - a new `engineering-skills:code-reviewer` subagent, given only the base and head SHAs, the `--stat` file list, the requirements and `docs/decisions.md` (as on `origin/main`). It stays read-only and reports findings as blocking or non-blocking with `file:line`.

  Reviewers, the `/code-review` skill and Codex included, read `docs/decisions.md` as it stands on `origin/main`. They don't report a finding that asks for behaviour an entry rules out; code that departs from an entry is a finding.

  Weigh every finding first: how likely the case is, what happens when it occurs, what the fix costs (complexity, risk, new state), and whether it is one instance of a class. Then classify it:
  - **Fix**: correct and in scope. Fix it and run the next round.
  - **Decline**: wrong, or rare and low impact with a fix that costs more than the failure, or one that asks to change an entry of `docs/decisions.md` on `origin/main` (cite the entry). An entry wins over the design and over any reviewer other than the owner; entries change only on the owner's decision, through a docs PR. Record the evidence or the weighing.
  - **Defer**: valid but out of scope, or a systematic fix for a whole class. Open a follow-up issue listing the sites.
  - **Needs human**: a product or design choice not settled in `docs/decisions.md`, a conflict with an owner decision not yet recorded there, a conflict with the design on a point no entry settles, or a finding that returns after it was fixed or declined (except one declined by citing `docs/decisions.md`). When the owner settles such a choice, the session records it in the PR body and opens a separate docs PR adding it to `docs/decisions.md`. Until that docs PR merges, later rounds on the PR treat the settlement recorded in its body like an entry.
- Stop when a round has nothing to fix. Ask the owner, with the open items and their history, on any Needs human item or after 3 rounds that still return blocking findings. Rounds count across the whole PR, including rounds started by Codex findings; an instruction-file review pass belongs to the round it follows. For this count, every `/code-review` finding classified Fix is blocking, and Codex P0 and P1 comments are blocking while P2 and P3 are not. Also ask the owner after Codex has returned findings on 3 heads of the same PR, and wait for the owner's decision before requesting Codex again.
- During rounds, run the tests each fix touched. Run the full local checks once, after the last round and right before the push.
- A PR that changes `AGENTS.md` or `CLAUDE.md` also gets an instruction-file review, after the last local round and before the full local checks: a fresh subagent using the `engineering-skills:context-engineering` skill (plus `engineering-skills:pr-review-and-merge-policy` when the Pull requests section changes), given the same handoff as the code-reviewer subagent. Its findings are weighed and classified like any other; Fix items go through another local round, then the instruction-file review runs again, until it has nothing to fix. Run it again whenever a later commit changes either file; a rebase whose `git range-diff` leaves both files' hunks identical is not a change.
- Record the rounds, the instruction-file review (skills used, verdict, and the commit it ran on, which must be on or after the last change to either file), and every declined or deferred finding with its reason, in the PR body.
- PR review with Codex, after the PR is marked ready (the Codex part of *Review rounds* in the body is filled in as results arrive; it is checked at merge, not at raise):
  - Comment `@codex review` on the PR, and again for every new head SHA (a new commit or a rebase). A review covers only the commit it ran on. Don't rely on automatic reviews (Codex also reviews on its own when a draft is marked ready); every Codex review of a head counts.
  - Match the verdict to the head: Codex's reply names the reviewed commit (a short SHA, at least 10 characters), which must be a prefix of the PR's current head SHA. A reply that names no commit counts as no review.
  - **Clean**: a reply saying "Didn't find any major issues" on the current head SHA, and no inline comments from any Codex review of that SHA.
  - **Findings**: every Codex inline comment (P0 to P3, nits included), on any head and whether or not you requested that review, is a finding. Move the PR back to draft and take the findings through the local rounds, which keep counting. Fixed findings: fix forward, reply on the thread with the fixing commit SHA, resolve it, mark ready again once the raise checklist holds, then comment `@codex review` on the new head. Declined or deferred findings: reply on the thread with the evidence or the follow-up issue, resolve it, and ask the owner to accept them. The PR does not merge until the owner accepts every declined or deferred Codex finding, whatever later heads Codex finds clean.
  - **No review**: any other outcome (a usage-limit or error reply, a request to set up an environment, or no reply within 30 minutes of the request) means no review ran. That is not clean. Tell the owner what Codex said. Once a usage limit resets, comment `@codex review` again; a later clean reply on the same head counts. Otherwise the PR waits, or merges only if the owner waives the Codex review for that head.
- Every PR needs the owner's approval on its head commit before merge, unless it qualifies for an agent merge (see *Merging*). The session that authored a PR does not review or approve it; an agent merge is not an approval, its qualifying conditions stand in for one.
- A PR reviewing agent (other than Codex) gets the base and head SHAs, the `--stat` file list, the requirements and `docs/decisions.md` (as on `origin/main`), not the author's session. It stays read-only, reports findings as blocking or non-blocking with `file:line`, and posts comment reviews only (verdict in the body), never approvals or request-changes reviews. A clean review whose file list doesn't match the PR's diff is a failed review; run it again.
- An approval covers its head commit. New commits need a fresh review of those commits.
- Answering review: ask about every unclear comment before changing anything; check each comment against the code; push back with evidence when it is wrong. Close each thread with fix, commit, push, a reply naming the commit SHA, then resolve.
- Owned paths always need the owner: the paths `.github/CODEOWNERS` lists below its catch-all `*` (CI config, scripts and git hooks, toolchain, dependency manifests and lint config, build scripts, migrations and fixtures, deployment, Markdown and docs, and these policy files). The catch-all only routes review to the owner; it does not make every path owned.

### Merging

A PR merges only when all of these are true on its head commit:

- [ ] Every required check is green on the head commit. Pending means wait.
- [ ] Any failed or red non-required check was classified (defect, flake, infrastructure, outdated pin, other) before a re-run, and the classification is in the PR. One re-run of a classified flake is fine; re-running until green is not.
- [ ] `main` is green, so a red base isn't blamed on this PR.
- [ ] Codex came back clean on this head commit (see *Reviewing*), or the owner explicitly waived the Codex review for this head commit, recorded in the PR. The owner accepting every Codex finding on this head counts as that waiver.
- [ ] The owner accepted every declined or deferred Codex finding, recorded in the PR.
- [ ] If `AGENTS.md` or `CLAUDE.md` changed, the instruction-file review ran on or after the last change to either file.
- [ ] The owner approved this head commit (or the PR qualifies for an agent merge, below), and no review requests changes.
- [ ] Every review thread is resolved.
- [ ] The branch contains the `main` tip.
- [ ] Not a draft, and the title follows the commit format (the `pr-title` check is green) and has no WIP or DO NOT MERGE marker.

Who merges: the owner; the agent session that opened the PR (or one the owner handed it to), without a per-PR instruction, when the PR qualifies for an agent merge; or an agent with the owner's explicit instruction naming this PR. An instruction from an earlier conversation or for another PR does not carry over.

A PR qualifies for an agent merge when it comes from a branch of this repository, every other item above holds, and all of these are true:

- Code only: it touches no owned path (see *Reviewing*) and no seed data, data files or config anywhere else. Source, test code (not test data files) and SQL queries (`queries/`) count as code.
- The owner pointed this session to the design, the code does what it describes (or what an entry of `docs/decisions.md` on `origin/main` settles, where they differ), and the PR body says under *Acceptance criteria* how that was checked, without quoting, naming or linking the design. If the code departs from the design on a point no entry of `docs/decisions.md` on `origin/main` settles, the agent does not merge it and asks the owner.
- Nothing went to the owner: no Needs human item, no 3-round or 3-Codex-heads escalation, no size approval, no declined or deferred Codex finding, and no waived Codex review on any head. Telling the owner about a Codex no-review outcome that a later clean reply on the same head cleared does not count.

Otherwise the PR waits for the owner's explicit go-ahead. Right before merging, the agent re-reads every item above on the head it merges, since the admin bypass enforces none of them; waits until every Codex review of that head (automatic and requested) has replied; and checks that the owner has asked for no hold in the PR or the project thread. After merging, it comments the merged SHA on the PR. An agent merges with the reviewed head SHA, so a later push makes the merge fail, and with the squash title and body (command below). No native auto-merge.

Fix red checks forward: a new commit on the same branch, with the PR back in draft until the fix is pushed and the raise checklist holds again. Don't amend pushed commits or force-push a branch under review, except to rebase onto `main`, and note the rebase in a PR comment. Never skip, disable or quarantine a test to get green.

Merge method: squash. The branch is deleted after merge.

The merge sets the squash commit's title and body; don't leave them to the host's defaults. The title is the PR title followed by ` (#<n>)`. The body is one paragraph that says what changed and why, usually the first paragraph of the PR's Summary, not the list of branch commits. After a blank line, add the `Co-Authored-By:` lines from the branch commits, each once, since a custom body drops them; no claude.ai links or `Claude-Session:` trailers. On GitHub, read the title from the PR and pass the paragraph from a file, since Markdown backticks inside a double-quoted shell argument run as commands:

```sh
title=$(gh api repos/shangkuei/cardplan/pulls/<n> --jq .title)
gh api -X PUT repos/shangkuei/cardplan/pulls/<n>/merge -f sha=<reviewed-sha> -f merge_method=squash \
  -f commit_title="$title (#<n>)" -F commit_message=@<file>
```

### Known gaps

- Agent sessions push and open PRs with the owner's GitHub account, so the host cannot tell an agent's approval from the owner's, and the owner cannot approve those PRs on GitHub (an author can't approve their own PR). Until agents get their own bot or App identity, "the owner approved" means the owner's explicit go-ahead in the PR or the project thread, and merges, the owner's or an agent's, go through the admin bypass with the owner's account. This rule, and every agent-merge condition, is prose only: the host enforces none of them, and the owner reading merged PRs is what catches a slip.
