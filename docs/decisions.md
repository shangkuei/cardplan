# Owner decisions

Behaviour the owner has settled, written as how the code behaves. How reviews and merges use this file is in `AGENTS.md` › Workspace, and Pull requests › Reviewing and Merging. Entries change only on the owner's decision, through a docs PR.

## Status writes

- `pr_required` applies only to status writes, and only when the write changes the state or carries `pr`, the card's type turns on the PR-on-review behaviour, the resulting state is `review` and the PR is empty. The owner's force skips it. Creating a card, changing its type, content edits, archiving, merging and imports never check it.
- Moving a card into the active class without the owner's force requires its readiness to be `ready`. A move into the active class from the done or parked class (possible only in a custom workflow) is `not_ready`; the card first moves to an open-class state, or the owner uses force.
- A malformed body (unknown keys, wrong types, an empty `todo` or `ask` item, or one longer than a workflow note) is answered with `field_invalid` before the core's own checks (archived, merged, claim, `ifVersion`, transition). There is no limit on how many `todo` and `ask` items one write carries.
- If a card linked to or from the written card has a state outside its plan's workflow, or its plan's type settings don't parse, the status write answers 500 `internal` rather than skipping that card.
- With `ignoreGates`, the event's `skipped` flags hold the skipped cards' ids and states as stored. Filtering by the reader's plans happens when events are served.

## Links and archiving

- The archive rules (a visible unfinished card may not depend on an archived unfinished card, and `still_depended`) treat a link target as finished when it is closed: done or merged. This holds for finish links to decision cards too, even when the decision is no longer valid. Only the gate check on a move into the done class asks for a valid decision.

## Tokens

- A session token bound to single plans reads only those plans; a token bound to the whole project, or an owner token, reads every plan. `Caller::read_scope` resolves a caller to that scope.
- Replaying a token issue write returns the stored receipt (the token id and its metadata), never the secret.
- Token actor names may use letters and numbers of any script (with the vowel signs some scripts need), the ASCII space and printable ASCII, 1 to 64 characters after trimming ASCII spaces. Control and format characters, other separator characters, other marks, and the Hangul filler characters are refused.

## REST API

- Writes sent to the REST API with a bearer token record `via = "api"` on their events and receipts, whatever client sent them; the server does not trust a client's own claim.
- `cardplan-server serve` needs a listen address, from `--listen ADDR` or `listen` in its config file, and refuses to start without it; there is no default address.
- `cardplan-server serve --config FILE` reads a TOML file that may set only `db`, `listen` and `public_url` (strings, not empty and without leading or trailing whitespace, as for the flags); each flag wins over the file's key of the same name, a relative `db` in the file is taken from the file's directory, and any other key, `secret` included, stops the start: the secret is read from `CARDPLAN_SECRET` only, and a `secret` key is reported before anything else wrong in a file that parses. A setting that is missing, empty, padded with whitespace, of the wrong type, unknown or (for `public_url`) not a valid URL, from a flag or the file (a file value is checked even when a flag overrides it), an empty `--config`, and a config file that cannot be read or parsed, exit 2 with the usage text; an address that cannot be bound or a database that does not exist fails later, when the server starts.
- Project names and plan titles, after trimming, hold 1 to 200 characters that hide nothing: no control characters, no default-ignorable or other invisible format characters, variation selectors only right after a character that shows, the zero width joiner and non-joiner only between two non-ASCII characters that show (as Persian, Indic and Sinhala words use them) or, for the joiner, inside an emoji sequence, tag characters only inside a complete emoji tag sequence, and at least one character that shows. Symbols, emoji and punctuation of any script are accepted.
- A plan's card listing (`GET /api/v1/plans/{project}/{plan}/cards`) gives each card in the same shape as a single card read (`id`, `code`, `title`, `fields`, `versions`) plus `readiness` and `waits_on`, without what only a single read adds (the cards it blocks and the type's behaviours). Different filter parameters combine with AND. The listing includes archived cards like any other; no parameter leaves them out.
- A plan's statistics (`stats` in `GET /api/v1/plans` and `GET /api/v1/plans/{project}/{plan}`, and the counts `cardplan plan ls` and `cardplan plan show` print) leave out archived cards, as `next` and `blocked` do; an archived card counts in none of the buckets, `closed` included.
- Card reads do not fail because of one card's bad stored data; the server logs what it left out. In a listing, a card whose state has no class in its plan's workflow, any card with a start link to it, and any card with a start link to no card of the project, shows `readiness: null` and an empty `waits_on`, and no `readiness` filter matches it. A single read leaves out of `blocks` the sources whose state has no class or whose plan's type settings do not parse; when the card's own state has no class or its own plan's type settings do not parse, `blocks` is `null` (unknown) and, for the type settings, `behaviours` is empty. An `f.` filter on a data schema that does not merge for the plan answers `field_not_indexed`. A card whose fields are not a JSON object is left out of a listing, and reading it alone fails.
- Card codes match `^[A-Z][A-Z0-9]{0,15}$`: an uppercase ASCII letter, then up to 15 uppercase ASCII letters or digits.
- Card titles follow the same rule as project names and plan titles, and are stored trimmed.
- A plan whose status is `archived` takes no card writes: adding a card to it, and any write to one of its cards (status and note writes included), answers 422 `plan_archived`. Scope checks come first, and a write id that already has a receipt still replays it.
- Settling an inbox item (`POST /api/v1/inbox/{id}/done`) counts as a write to its card: when the card's plan is archived it answers 422 `plan_archived`, and `GET /api/v1/inbox` leaves out the items of archived plans.
- Editing an archived plan's settings (`PATCH /api/v1/plans/{project}/{plan}`) answers 422 `plan_archived`, after the scope check and before the body is read.
- Adding a card that links to a card whose state has no class in its plan's workflow, or whose plan's type settings do not parse, answers 500 `internal`, as status writes do.
- Editing a card's content (`PATCH /api/v1/cards/{project}/{code}`) is not refused because the card is archived or merged: its title, plan placement, type, links and data can still change.
- Editing a card's content answers 500 `internal` when one of its link targets, or a card with a link to it, has a state with no class in its plan's workflow or type settings that do not parse, as status writes and adding a card do. Cards further along the link graph never cause it.
- A card may be merged into a card that is itself merged: merges can chain, and only a loop of merges is refused.
- Merging a card into a card whose plan is archived answers 422 `plan_archived`, like any write to that plan's cards.
- A merge refused because its target card is archived answers 422 `card_archived` with a message only; `detail.cards` is empty.
- Archiving or unarchiving a card that is already as asked still checks `ifVersion.lifecycle`: a stale version answers 409 `version_conflict`, not 200.
- Archiving, unarchiving, merging and unmerging require `ifVersion.lifecycle`; a `workflow` version sent along is checked too (409 `version_conflict` when stale), since these writes can clear the claim or move the card back to the start.
- A stored link whose target is no card of the project cannot be named by `DELETE /api/v1/cards/{project}/{code}/links` (its `to` must be a card code of the project); it is cleared with `PATCH`, by replacing `links.items`.
- A card's `allowed_next` in `GET /api/v1/cards/{project}/{code}/prime` lists every move a status write without `force` or `ignoreGates` would accept from its state, apart from refusals that depend on the write's own content (such as `pr_required` or `decision_empty`). A card waiting on others (`readiness: wait`) loses only the moves into the active class; its other moves, such as one into a parked state, stay listed.
- A session holds an active card in `prime` only when it sends the claim id whose hash the card stores, in the `claim-id` request header; without it, or with another id, a session is offered no move on an active card. The owner needs no claim id.
- An endpoint that reads or writes fields a plugin defines is routed only when that plugin is registered in the server; without it the route answers 404. Endpoints that use only built-in data are always routed.

## Plan decisions

- Only the owner adds or supersedes a plan's decisions; a session token reads them where it reads the plan, and any write answers 403 `out_of_scope`.
- A stored decision never changes. `POST /api/v1/plans/{project}/{plan}/decisions` adds a decision with no source card; `PATCH /api/v1/plans/{project}/{plan}/decisions/{id}` supersedes decision `id`: it adds a new decision, with the plan's next number and the write's time, that takes the old one's `title`, `body` and `ref` where the body leaves them out, and points the old one's `superseded_by` at the new one. A body that changes nothing adds nothing. A decision a card recorded, or one already superseded, answers 422 `decision_locked`.
- `PATCH …/decisions/{id}` with `{superseded_by, ifVersion}` (and no `title`, `body` or `ref`) points decision `id` at a decision already in the plan instead of adding one. That decision may be any other decision of the plan, older, superseded, reopened or a card's, as long as following its `superseded_by` chain does not lead back to `id`. Naming another answers 422 `field_invalid` at `/superseded_by`, and sending `title`, `body` or `ref` with it answers `field_invalid` at that key.
- A path names a decision by its database `id`; the listing shows it next to the decision's number in the plan (`ord`).
- Adding or superseding a decision raises the plan's version. Superseding requires `ifVersion: {plan: n}`; adding checks it only when it is sent.

## Plan milestones and findings

- Only the owner adds or edits a plan's milestones and findings; a session token reads them where it reads the plan, and any write answers 403 `out_of_scope`. Neither is ever deleted.
- `PATCH /api/v1/plans/{project}/{plan}/milestones/{id}` and `…/findings/{id}` edit the row in place, name it by its database `id`, and require `ifVersion: {plan: n}`; adding one checks `ifVersion` only when it is sent. Every add, and every edit that changes a field, raises the plan's version; an edit that changes nothing writes nothing. A finding keeps its number in the plan.

## Reserved numbers

- A reserved number is kept as written, trimmed of leading and trailing whitespace: 1 to 64 characters, none of them control characters or characters that show nothing on their own (format characters, joiners, variation selectors, tag characters, the Hangul fillers and the blank Braille pattern), and at least one that shows; a number whose key (below) is `.` or `..` cannot sit in a URL path segment and is refused too. Anything else answers 422 `field_invalid` at `/value`.
- A namespace is a lowercase ASCII letter followed by up to 31 lowercase ASCII letters, digits or `-`, and is not `ls`, `release` or `help` (the CLI's `reserve` subcommands); anything else answers 422 `field_invalid` at `/namespace`. One namespace is shared by every project.
- Numbers compare by `cardplan_core::reservation::normalize_key()`: NFKC, every whitespace character removed, each character lower-cased and then upper-cased, then NFKC again. Case variants that upper-case differently (`ẞ` and `ß`) name one number.
- An archived card answers a new reservation with 422 `card_archived`, a merged card with 422 `card_merged`, after the archived-plan check and before the body's other fields. Their numbers can still be released. An archived card that is also merged answers `card_archived`.

## Data schemas

- `enum` applies to scalar fields only, and `maxLength` to string fields only.
- A later change to an existing schema layer is compatible only when it adds optional fields, adds enum values, or adds, removes or changes `x-indexed` or `x-role` (role checks still apply). Anything else, including loosening a limit or changing `title` or `description`, is refused. A plan's first extension of a project schema may also narrow `enum` or add `required`, as long as every card it applies to still passes.
- Field names match `[a-z][a-z0-9_]*` and may not be reserved names or plugin names.
- Only the project layer sets a schema's or a field's `title` and `description`.
- Conformance checks on a schema write (a plan's first extension, or a new project layer for a schema that type settings already list) cover every card the layer applies to, archived and merged cards included.

## Type settings

- A type settings write is checked against today's rules as a whole, so stored type settings that no longer pass them (an unknown behaviour, a schema with no project layer on a type in use, a layer that does not parse) cannot be rewritten through the API; admin tooling repairs them.
- When a type that has cards gains a schema, each of its cards (archived and merged included) is checked against that schema as merged in the card's plan; the write is refused, naming the cards, only when some hold values that don't fit.
- A type that has cards may not move from a plan layer to the project layer: the project and plan layers never define the same type name.
- A status, archive or unarchive write to a card whose type, as merged in the card's plan, lists a data schema with no project layer (possible only through stored type settings) answers 422 `schema_incompatible`, with one `unknown_schema` issue per such name (`detail` is the name, `path` is `/types/<type>/schemas/<index>`; no `plan` key, even when the type comes from a plan layer). A schema with only a plan layer counts as undefined. The refusal comes after the scope and archived-plan checks and before the core's own checks (an archived or merged card, claim, `ifVersion`, transition, an archive that changes nothing). The write is not applied; admin tooling repairs the type settings.
- Adding a card (`POST …/cards`) and every edit-path write (content `PATCH`, merge and unmerge, adding or removing a link) refuse the same way when the card's type lists such a schema, whether or not the body carries data under its name. An edit checks the card's current type and, on a type change, the new type, current type's issues first; so a type change does not move a card off such a type. The refusal comes after the scope and archived-plan checks, the body parse and the lookup of link and merge target codes (an unknown code still answers `field_invalid`), and before the core's own checks.
- A plan-file apply (and `?check=1`) refuses the same way when a card of the file has a type, as merged in the plan after the file's own schema layers, that lists such a schema; `detail.card` names the card. A new card checks its type; a stored card checks its current type and, when the file changes it, the new type, current type's issues first. A stored card's entry that changes nothing, or only gives numbers, is refused too, so the whole file is refused until the type settings are repaired (the reservation route still takes numbers for such a card). Cards are checked one at a time in code order, so the first refused card by code answers, with only its issues. It comes after the parts of the file applied before its cards (plan settings, lanes, phases, links and schema layers) and the checks over all card entries (such as their parse, codes taken by another plan, repeated numbers, link and merge code lookup), and before the file's milestones, decisions and findings and, for that card, its link checks, the core's own checks, the reservation of its numbers and its `versions`.

## Plan files

- `POST /api/v1/plans/{project}/{plan}/apply` upserts a plan's rows by their keys and never deletes one. A decision the file gives with the number of a stored decision with no card must match it: a different `title`, `body` or `ref`, a different `superseded_by`, or `superseded_by: null` for one already superseded answers 422 `decision_locked`, as does a number held by a decision a card recorded. A file may set `superseded_by` on a decision that has none. Setting one needs `?ifVersion` (422 `field_invalid` at `?ifVersion` without it), as a supersede does.
- A decision an apply adds takes the write's time; the file's `decided_at` is not read.
- `?ifVersion` on apply compares the plan's version only; schema layers carry their own versions. An export writes each plan layer as `{version, body}`, and an apply that changes a layer must name the version it read (left out or null for a layer the plan does not hold): another answers 409 `version_conflict` (`schema`, `versions: {schema: …}`). A changed layer is then written through the schema write rules; a schema write does not raise the plan's version.
- `?ifVersion=N` is optional on apply and on `?check=1`: when sent, a plan whose version is not N answers 409 `version_conflict` (`versions: {plan: …}`). Without it, the apply writes over whatever the plan holds; `?check=1` answers the version it read so an apply can send it.
- The order of lanes, phases and links in a file is not applied: stored rows keep their place and new ones go at the end. A plan edit (`PATCH …/plans/{project}/{plan}`) reorders them.
- An apply does not archive or unarchive a card. A card's `lifecycle.archived_at` that matches the stored state (set on an archived card, null or left out on another) is no change; one that would archive, unarchive or create the card archived answers 422 `field_invalid` at `/cards/{i}/fields/lifecycle/archived_at`. `cardplan card archive` and `unarchive` do that.
- An apply checks the plan's schema layers against the cards as stored, before the file's cards are applied. A file that narrows a layer and fixes the cards it would refuse is refused as a whole; apply the cards first, then the layer.
- A card whose stored `merged_into` names no card of the project exports `merged_into: null`, and writing `null` back is no change: an apply leaves the stored merge as it is, so the card still refuses new numbers as merged. Naming a card of the project there replaces it.
- An apply checks a number's `namespace` and `value` (422 `field_invalid`) before the card's archived or merged mark (422 `card_archived` / `card_merged`), since it parses a number to tell a new one from a live one. The reservation route checks the mark first.
- An export writes each card's `versions` (as a card read answers them). An apply checks every group (and the title) that a stored card's entry changes against the version the file holds for it, 0 for a group the file does not list; a group the entry names but leaves as stored is not checked, so a file applies again after its own apply. When the card edit's later checks (links, merges, type rules) refuse the write, the groups whose content the entry changes are checked first, so a stale file answers the conflict; refusals made before them (the archived state, an unknown type or field, a type that lists an undefined schema) answer as they do without versions. The workflow version is not checked: a write that moves it is refused as `card_active`. A mismatch answers 409 `version_conflict` naming the card, with `mismatches` and the card's current `versions`. A card entry without `versions` (or with null) is checked at the versions just read, so a hand-written file writes over later changes. A new card's `versions` are not read, so a file exported from another plan or server creates its cards.

## Storage

- Every timestamp column ends in `_at` and holds UTC ISO 8601 with milliseconds (`2026-12-11T06:06:04.123Z`). A recorded decision's `decided_at` is the time of the event that recorded it.
- The SQLite pool acquire timeout is the larger of `busy_timeout` and 5 seconds, so pool exhaustion waits at least 5 seconds before answering `busy`. Lock waits inside SQLite still use `busy_timeout`.
- A read request runs all its queries, the token check included, in one read transaction on one connection, so its answer is one committed state of the store; a write that commits meanwhile shows in the next request.

## CLI

- Everything the `cardplan` CLI prints is English: help, results, errors and table headers. The rule that UI labels are in Traditional Chinese does not apply to the CLI.
- The `cardplan` CLI's normal and build dependencies are `cardplan-core` and client crates only (`scripts/check-cli-deps.sh` checks them). Its tests may take `cardplan-server` and the crates it needs as dev-dependencies, to run the real CLI binary against a real server.
- The CLI's kept versions only move forward: a prime answer never lowers them. When a prime answers a version lower than the one kept before its request, the server's data was likely reset or rolled back, so the CLI keeps its version and warns on stderr, naming the key, both versions and `cardplan cache clear PROJECT/CODE`. It does not overwrite the kept version on its own.
- When a status or note write kept from an earlier run is sent first and the server refuses it with 403 or 409 `claim_lost`, the command ends like any other resend: exit 3, and `--json` prints the `replayed` object with that answer (`executed: false`); the explanation goes to stderr.
- The rerun line printed after a status or note write's unknown outcome carries the claim id that was sent (`--claim=…`), so it sends the same bytes under the same write id on a machine whose state is gone.
- A status or note write refused with 401 or 429 the first time it is sent is not kept (the server did not apply it): the command fails and is run again by hand. A kept write sent again and answered 401 or 429 stays kept.

## Imports

- An artifact snapshot whose plans hold the same card code twice is refused as a whole, since card codes are unique in a project; each repeat is listed as `duplicate` at its card document's `id`. The import never renames a code.
- An artifact import (`POST /api/v1/import/artifact/{project}`) records `via = "import"` and `actor = "artifact"` on its events and receipts, an exception to the REST API's `via = "api"`, and keeps each card's source time on its status event and in its audit; a card without a readable source time takes the write's time.
- A status-only artifact import (`?statusOnly=1&plan=PLAN`) keeps each card's source time on its status event, in its audit and on the decision it records, even when that time is earlier than the card's creation in cardplan, so `updated_at` may precede `created_at`.
- `cardplan import artifact` checks every card it reads back against the snapshot on content, state, note, time and start links, in a status-only import too, where content and links come from an earlier apply: a difference in any of them exits 1, though the import itself was written. A status-only plan's cards the snapshot does not list are reported and do not count.

## Web

- The web pages' labels are Traditional Chinese, except the word `session`, which stays in English as the CLI and token names use it: the overview's group of cards a session can take is headed 「可以交給 session」.
