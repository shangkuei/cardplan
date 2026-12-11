# Owner decisions

Behaviour the owner has settled, written as how the code behaves. How reviews and merges use this file is in `AGENTS.md` › Workspace, and Pull requests › Reviewing and Merging. Entries change only on the owner's decision, through a docs PR.

## Status writes

- `pr_required` applies only to status writes, and only when the write changes the state or carries `pr`, the card's type turns on the PR-on-review behaviour, the resulting state is `review` and the PR is empty. The owner's force skips it. Creating a card, changing its type, content edits, archiving, merging and imports never check it.
- Moving a card into the active class without the owner's force requires its readiness to be `ready`. A move into the active class from the done or parked class (possible only in a custom workflow) is `not_ready`; the card first moves to an open-class state, or the owner uses force.

## Links and archiving

- The archive rules (a visible unfinished card may not depend on an archived unfinished card, and `still_depended`) treat a link target as finished when it is closed: done or merged. This holds for finish links to decision cards too, even when the decision is no longer valid. Only the gate check on a move into the done class asks for a valid decision.

## Tokens

- A session token bound to single plans reads only those plans; a token bound to the whole project, or an owner token, reads every plan. `Caller::read_scope` resolves a caller to that scope.
- Replaying a token issue write returns the stored receipt (the token id and its metadata), never the secret.
- Token actor names may use letters and numbers of any script (with the vowel signs some scripts need), the ASCII space and printable ASCII, 1 to 64 characters after trimming ASCII spaces. Control and format characters, other separator characters, other marks, and the Hangul filler characters are refused.

## Data schemas

- `enum` applies to scalar fields only, and `maxLength` to string fields only.
- A later change to an existing schema layer is compatible only when it adds optional fields, adds enum values, or adds, removes or changes `x-indexed` or `x-role` (role checks still apply). Anything else, including loosening a limit or changing `title` or `description`, is refused. A plan's first extension of a project schema may also narrow `enum` or add `required`, as long as every card it applies to still passes.
- Field names match `[a-z][a-z0-9_]*` and may not be reserved names or plugin names.
- Only the project layer sets a schema's or a field's `title` and `description`.

## Storage

- The SQLite pool acquire timeout is the larger of `busy_timeout` and 5 seconds, so pool exhaustion waits at least 5 seconds before answering `busy`. Lock waits inside SQLite still use `busy_timeout`.
