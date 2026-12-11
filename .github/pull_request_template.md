<!-- Title: type(scope): description or type: description (see AGENTS.md). No plan item codes, other project names, claude.ai links, design text or design links in this PR (see the docs/decisions.md exception in AGENTS.md). Keep every section; write "None" where it applies. -->

## Summary

<!-- What changed and why, in the project's terms. -->

## Linked issues

<!-- Closes #… / Refs #…, or None. -->

## Acceptance criteria

<!-- Each criterion as a checklist item, with the evidence that it holds. -->

## Evidence

<!-- Before and after on the same behavior: test output, measurements. Name each check you ran. -->

## Review rounds

<!-- Local review rounds run (/code-review and the code-reviewer subagent), the instruction-file review when AGENTS.md or CLAUDE.md changed (skills, verdict, the commit it ran on), the Codex review on each head SHA, and every declined or deferred finding with its reason. -->

## Not verified

<!-- Anything you could not check, and why. None if everything was checked. -->

## Merge risk

<!-- Who or what is affected. What does a revert recover? Anything a revert does not undo (migrations, published artifacts)? -->

## Checklist

- [ ] One concern; no unrelated changes in the diff
- [ ] Local checks pass; required checks pass on the head commit
- [ ] Touches an owned path (listed in CODEOWNERS below the catch-all): owner review requested
- [ ] To be merged by an agent without a per-PR go-ahead: qualifies under AGENTS.md › Merging, and the design check is stated under Acceptance criteria
- [ ] Opened by an agent: the authoring session is not the reviewer
- [ ] AGENTS.md or CLAUDE.md changed: instruction-file review ran on or after the last change to either file
- [ ] Before merge: Codex review clean on the head SHA (or the owner's waiver recorded), and the owner accepted any declined or deferred Codex finding
- [ ] Title follows `type(scope): description` or `type: description`; no plan item codes, other project names, claude.ai links, design text or design links (docs/decisions.md excepted) or non-seed data
