# AGENTS.md

Instructions for agents (and people) working on cardplan.

## Workspace

| Path | Crate |
| --- | --- |
| `crates/core/` | `cardplan-core` (lib; must build for `wasm32-unknown-unknown`) |
| `bins/cardplan/` | `cardplan` (CLI; may depend only on `cardplan-core`) |
| `crates/server/` | `cardplan-server` (lib + bin) |

The design is kept outside this repository; the owner points each session to it. If the code and the design disagree, the design wins; say so in your PR.

## Checks (CI runs all of these)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-features --locked
cargo build -p cardplan-core --target wasm32-unknown-unknown --locked
scripts/check-cli-deps.sh   # cardplan links nothing but cardplan-core and client crates
.github/scripts/merge-gate/test.sh   # merge-gate status rules
```

Toolchain: latest stable (`rust-toolchain.toml`); CI: GitHub Actions (`.github/workflows/ci.yml`).

## Working conventions

- Tests first for every rule you implement (red, then green).
- Code, comments, commit messages and PR text in English; UI labels in Traditional Chinese (繁體中文).
- Commits, PR titles and PR bodies never mention plan item codes or the names of other projects.
- Data committed to this repository is seed data only.
- No design text (architecture, high-level or low-level design), design links or design document names in the repository.

## Pull requests

These rules apply to every PR, whoever or whatever opens it.

### Raising

- Branch from `main`. Name it `<type>/<short-topic>` (`feat/`, `fix/`, `chore/`, `docs/`, `test/`, `refactor/`); an agent session may use the branch name its harness assigns.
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
  - [ ] No plan item codes, other project names, design text or links, or non-seed data.
  - [ ] If `AGENTS.md` or `CLAUDE.md` changed: the instruction-file review (see *Reviewing*) ran on or after the last change to either file.
- Never push to a branch you did not open unless its author asked.

### Reviewing

- Before pushing, fetch `origin` and run local review rounds on `origin/main...HEAD`. Each round runs both local reviewers, each in a fresh context:
  - the `/code-review` skill as `/code-review high origin/main...HEAD` (it runs in a forked context), without `--comment` or `--fix` (findings are weighed before anything changes), and
  - a new `engineering-skills:code-reviewer` subagent, given only the base and head SHAs, the `--stat` file list and the requirements. It stays read-only and reports findings as blocking or non-blocking with `file:line`.

  Weigh every finding first: how likely the case is, what happens when it occurs, what the fix costs (complexity, risk, new state), and whether it is one instance of a class. Then classify it:
  - **Fix**: correct and in scope. Fix it and run the next round.
  - **Decline**: wrong, or rare and low impact with a fix that costs more than the failure. Record the evidence or the weighing.
  - **Defer**: valid but out of scope, or a systematic fix for a whole class. Open a follow-up issue listing the sites.
  - **Needs human**: a product or design choice, a conflict with an owner decision or the design, or a finding that returns after it was fixed or declined.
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
  - The `codex-review` commit status (`.github/workflows/merge-gate.yml`) mirrors this verdict for the current head: success when clean, failure on findings, pending otherwise. It does not track the owner's acceptance of declined or deferred findings.
- Every PR needs the owner's approval on its head commit before merge, unless it merges under the owner's auto-merge policy (see *Merging*). The session that authored a PR does not review or approve it.
- A PR reviewing agent (other than Codex) gets the base and head SHAs, the `--stat` file list and the requirements, not the author's session. It stays read-only, reports findings as blocking or non-blocking with `file:line`, and posts comment reviews only (verdict in the body), never approvals or request-changes reviews. A clean review whose file list doesn't match the PR's diff is a failed review; run it again.
- An approval covers its head commit. New commits need a fresh review of those commits.
- Answering review: ask about every unclear comment before changing anything; check each comment against the code; push back with evidence when it is wrong. Close each thread with fix, commit, push, a reply naming the commit SHA, then resolve.
- Owned paths (see `.github/CODEOWNERS`) always need the owner: CI config, scripts, toolchain and dependency manifests, migrations and seed data, deployment, Markdown and docs, and these policy files.

### Merging

A PR merges only when all of these are true on its head commit:

- [ ] Every required check is green on the head commit. Pending means wait.
- [ ] Any failed or red non-required check was classified (defect, flake, infrastructure, outdated pin, other) before a re-run, and the classification is in the PR. One re-run of a classified flake is fine; re-running until green is not.
- [ ] `main` is green, so a red base isn't blamed on this PR.
- [ ] Codex came back clean on this head commit (see *Reviewing*), or the owner explicitly waived the Codex review for this head commit, recorded in the PR. The owner accepting every Codex finding on this head counts as that waiver.
- [ ] The owner accepted every declined or deferred Codex finding, recorded in the PR.
- [ ] If `AGENTS.md` or `CLAUDE.md` changed, the instruction-file review ran on or after the last change to either file.
- [ ] The owner approved this head commit (or the PR meets the owner's auto-merge policy), and no review requests changes.
- [ ] Every review thread is resolved.
- [ ] The branch contains the `main` tip.
- [ ] Not a draft, and the title has no WIP or DO NOT MERGE marker.

Who merges: the owner; an agent with the owner's explicit instruction naming this PR; or GitHub native auto-merge, enabled as below. An instruction from an earlier conversation or for another PR does not carry over. An agent merges with the reviewed head SHA (`gh api -X PUT repos/shangkuei/cardplan/pulls/<n>/merge -f sha=<reviewed-sha> -f merge_method=squash`) so a later push makes the merge fail.

Native auto-merge: an agent may enable GitHub auto-merge on a PR only when the PR meets the owner's auto-merge policy, which the owner gives each session and which is not kept in this repository, and only on a ready PR from a branch of this repository once every item above holds except required checks still running. Never enable it on a PR that touches an owned path or has a declined or deferred Codex finding. Enable it against the reviewed head (`gh pr merge <n> --auto --squash --match-head-commit <reviewed-sha>`); that check runs only when it is enabled, and a later push does not disable it. So disable it before any push (a rebase included), moving the PR back to draft, or whenever the policy stops holding. A waived Codex review never qualifies: the owner merges that PR. The required `codex-review` and `merge-hold` statuses keep a pending auto-merge from merging a head that Codex has not found clean, or a PR labelled `no-auto-merge`; a label added after the last required check passed may come too late.

Fix red checks forward: a new commit on the same branch, with the PR back in draft until the fix is pushed and the raise checklist holds again. Don't amend pushed commits or force-push a branch under review, except to rebase onto `main`, and note the rebase in a PR comment. Never skip, disable or quarantine a test to get green.

Merge method: squash. The branch is deleted after merge.

### Known gaps

- Agent sessions push and open PRs with the owner's GitHub account, so the host cannot tell an agent's approval from the owner's, and the owner cannot approve those PRs on GitHub (an author can't approve their own PR). Until agents get their own bot or App identity, "the owner approved" means the owner's explicit go-ahead in the PR or the project thread, and the owner merges through the admin bypass, except PRs merged by native auto-merge (see *Merging*). This rule is prose only.
- Agent sessions can post commit statuses with the owner's token, so the `codex-review` and `merge-hold` statuses guard against mistakes, not against an agent. A workflow on any branch can post them too. Agents never post either status themselves and never add another workflow that does; changes to the merge-gate files go through the owner.
- For the same reason, a PR that touches a path in `.github/CODEOWNERS` cannot get the code owner's review, so it never auto-merges; the owner merges it through the admin bypass.
