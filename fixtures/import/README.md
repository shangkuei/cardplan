# Import fixtures

Seed data for the importer: small synthetic plans in the two source shapes
cardplan reads. Nothing here is captured from a real page.

| Directory | Shape | Contents |
|---|---|---|
| `db-plan/` | cards live in the page database | `cards.jsonl`, `status.jsonl`, `meta.jsonl` (collections), `source.json` |
| `html-plan/` | cards hard-coded in the page HTML, status in the database | `index.html`, `status.jsonl`, `cards.json` (generated), `source.json` |

`*.jsonl` files hold one database document per line in the shape the artifact
database lists it: `{"data": {...}, "id": ..., "updatedAt": ..., "version": ...}`.

The seed cards cover the cases the importer has to handle: an open card with
deps and asks, a closed card, a card merged into another, a deferred operator
card, optional fields (`decision`, `plan`, `order`, `status`), and every status
state.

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
