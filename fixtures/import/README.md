# Import fixtures

Seed data for the importer: small synthetic plans in the two source shapes
cardplan reads. Nothing here is captured from a real page.

| Directory | Shape | Contents |
|---|---|---|
| `db-plan/` | cards live in the page database | `cards.jsonl`, `status.jsonl`, `meta.jsonl` (collections), `source.json` |
| `html-plan/` | cards hard-coded in the page HTML, status in the database | `index.html`, `status.jsonl`, `cards.json` (generated), `source.json` |

`*.jsonl` files hold one database document per line in the shape the artifact
database lists it: `{"data": {...}, "id": ..., "updatedAt": ..., "version": ...}`.

`db-plan/` follows a structure-only profile of a real database-backed plan, so
the importer meets what real data holds:

- open cards with deps and asks; closed cards (title, titleEn, kind only); a
  closed card that kept `category`; cards merged into another, and a full card
  that also has `mergedInto`
- `kind` values `code`, `op` and `operator` (both spellings occur), `review`,
  `decision`, `docs`; near-duplicate categories (`test`/`tests`,
  `write`/`writes`)
- `effort` and `model` as enum-like values and as free text
- optional fields: `priority`, `decision`, `decision_zh`, `decisions`, `plan`,
  `planText`, `order` (an integer), `inventory`, `phase1_zh`, a stale
  card-level `status`, and a hand-written `data.updatedAt` that differs from
  the document's
- two id prefixes; a card with no status document; status states `todo`,
  `doing`, `review`, `deferred`, `done`
- document `updatedAt` with 1 to 6 fractional digits (trailing zeros trimmed);
  versions from 1 to 77

## Regenerating

```sh
node scripts/import-fixtures/extract-html-plan.mjs          # rewrite html-plan/cards.json
node scripts/import-fixtures/extract-html-plan.mjs --check  # fail if it is out of date
python3 scripts/import-fixtures/scan-secrets.py             # fail on anything token-shaped
```

The extractor evaluates only the literal declarations at the top of the page's
script (`STATES`, `STATE_WORD`, `ITEMS`, `MILESTONES`, `DECISIONS`) in an empty
`vm` context, and joins each item with its `<script type="text/plain"
id="prompt-X">` block.
