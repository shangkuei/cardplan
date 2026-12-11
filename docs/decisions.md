# Owner decisions

Behaviour the owner has settled. Reviewers and agents decline a finding that asks to change one of these, citing the entry; only the owner changes or removes an entry. When the owner settles a behaviour question during review, add an entry in a separate docs PR.

## Status writes

- `pr_required` is checked only on status writes that change the state or carry `pr`. Creating a card, changing its type, content edits, archiving, merging and imports do not check it.
- Moving a card into the active class without the owner's force requires its readiness to be `ready`. A move into the active class from the done or parked class (possible only in a custom workflow) is `not_ready`; the card goes back to its open state first, or the owner uses force.

## Links and archiving

- The archive rules (a visible unfinished card may not depend on an archived unfinished card, and `still_depended`) treat a link target as finished when it is closed (done or merged). This also holds for finish links to decision cards whose decision is no longer valid; the stricter gate rule applies only to the done move itself.

## Tokens

- A session token bound to single plans reads only those plans; a token bound to the whole project reads every plan in it. Read routes filter by the caller's read scope.
- Replaying a token issue write returns the token id only, never the secret. Recovering from a lost response is the CLI's job, not the server's.
- Token actor names may use any Unicode characters.

## Data schemas

- `enum` and `maxLength` apply to scalar fields only.
- Only the listed schema changes are compatible; no other loosening is accepted.
- Field names may not be reserved names.
- Only the project layer sets a schema's `title` and `description`.

## Storage

- The SQLite pool acquire timeout has a fixed floor of 5 seconds and is separate from the SQLite lock wait, which still uses `busy_timeout`. Pool exhaustion waits at least 5 seconds before answering `busy`.
