-- Connection settings (WAL, foreign keys, busy timeout) live in the connect options,
-- not here: migrations run inside a transaction.

CREATE TABLE project (
  id         INTEGER PRIMARY KEY,
  slug       TEXT NOT NULL UNIQUE,
  name       TEXT NOT NULL,
  repo       TEXT,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE workflow (
  id   INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE
) STRICT;

CREATE TABLE workflow_state (
  workflow_id INTEGER NOT NULL REFERENCES workflow(id),
  key         TEXT NOT NULL,
  label       TEXT NOT NULL,
  class       TEXT NOT NULL CHECK (class IN ('open','active','done','parked')),
  ord         INTEGER NOT NULL,
  is_initial  INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (workflow_id, key)
) STRICT;

CREATE TABLE workflow_transition (
  workflow_id INTEGER NOT NULL,
  from_key    TEXT NOT NULL,
  to_key      TEXT NOT NULL,
  session_ok  INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (workflow_id, from_key, to_key),
  FOREIGN KEY (workflow_id, from_key) REFERENCES workflow_state(workflow_id, key),
  FOREIGN KEY (workflow_id, to_key)   REFERENCES workflow_state(workflow_id, key)
) STRICT;

CREATE TABLE plan (
  id          INTEGER PRIMARY KEY,
  project_id  INTEGER NOT NULL REFERENCES project(id),
  slug        TEXT NOT NULL,
  title       TEXT NOT NULL,
  kicker      TEXT,
  lede        TEXT,
  revision    TEXT,
  workflow_id INTEGER NOT NULL REFERENCES workflow(id),
  lane_label  TEXT NOT NULL DEFAULT '波次',
  preamble    TEXT,
  op_preamble TEXT,
  status      TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','archived')),
  version     INTEGER NOT NULL DEFAULT 1,
  created_at  TEXT NOT NULL,
  updated_at  TEXT NOT NULL,
  UNIQUE (project_id, slug),
  UNIQUE (id, project_id)
) STRICT;

CREATE TABLE lane (
  plan_id INTEGER NOT NULL REFERENCES plan(id),
  key     TEXT NOT NULL,
  title   TEXT NOT NULL,
  note    TEXT,
  ord     INTEGER NOT NULL,
  PRIMARY KEY (plan_id, key)
) STRICT;

CREATE TABLE phase (
  plan_id INTEGER NOT NULL REFERENCES plan(id),
  key     TEXT NOT NULL,
  title   TEXT NOT NULL,
  note    TEXT,
  ord     INTEGER NOT NULL,
  PRIMARY KEY (plan_id, key)
) STRICT;

CREATE TABLE card (
  id         INTEGER PRIMARY KEY,
  code       TEXT NOT NULL,
  title      TEXT NOT NULL,
  title_v    INTEGER NOT NULL DEFAULT 1,
  fields     TEXT NOT NULL CHECK (json_valid(fields)),
  -- Derived from fields; writes set only title and fields.
  project_id INTEGER NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.plan.project_id')) VIRTUAL
             REFERENCES project(id),
  plan_id    INTEGER NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.plan.plan_id')) VIRTUAL,
  type       TEXT    NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.type.name')) VIRTUAL,
  state      TEXT    NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.workflow.state')) VIRTUAL,
  archived   INTEGER NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.lifecycle.archived_at') IS NOT NULL) VIRTUAL,
  updated_at TEXT    NOT NULL GENERATED ALWAYS AS (json_extract(fields, '$.audit.updated_at')) VIRTUAL,
  FOREIGN KEY (plan_id, project_id) REFERENCES plan(id, project_id)
) STRICT;
CREATE UNIQUE INDEX card_code    ON card(project_id, code);
CREATE INDEX        card_by_plan ON card(plan_id, archived, state);
CREATE INDEX        card_by_type ON card(project_id, type);
CREATE INDEX        card_recent  ON card(updated_at);

CREATE TABLE schema_def (
  id         INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES project(id),
  plan_id    INTEGER,
  name       TEXT NOT NULL,
  body       TEXT NOT NULL CHECK (json_valid(body)),
  version    INTEGER NOT NULL DEFAULT 1,
  updated_at TEXT NOT NULL,
  FOREIGN KEY (plan_id, project_id) REFERENCES plan(id, project_id)
) STRICT;
CREATE UNIQUE INDEX schema_def_name ON schema_def(project_id, COALESCE(plan_id, 0), name);

CREATE TABLE card_index (
  card_id INTEGER NOT NULL REFERENCES card(id),
  path    TEXT NOT NULL,
  value   TEXT NOT NULL,
  PRIMARY KEY (card_id, path, value)
) STRICT;
CREATE INDEX card_index_lookup ON card_index(path, value, card_id);

CREATE TABLE token (
  id         INTEGER PRIMARY KEY,
  actor      TEXT NOT NULL,
  hash       BLOB NOT NULL UNIQUE,
  scope      TEXT NOT NULL CHECK (scope IN ('owner','session')),
  expires_at TEXT,
  revoked_at TEXT,
  created_at TEXT NOT NULL
) STRICT;

CREATE TABLE token_scope (
  token_id   INTEGER NOT NULL REFERENCES token(id),
  project_id INTEGER NOT NULL REFERENCES project(id),
  plan_id    INTEGER,
  FOREIGN KEY (plan_id, project_id) REFERENCES plan(id, project_id)
) STRICT;
-- UNIQUE does not cover NULL, so each kind of binding has its own partial index.
CREATE UNIQUE INDEX token_scope_project ON token_scope(token_id, project_id) WHERE plan_id IS NULL;
CREATE UNIQUE INDEX token_scope_plan    ON token_scope(token_id, plan_id)    WHERE plan_id IS NOT NULL;

CREATE TABLE event (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  write_id   TEXT NOT NULL,
  seq        INTEGER NOT NULL DEFAULT 0,
  kind       TEXT NOT NULL,
  project_id INTEGER REFERENCES project(id),
  plan_id    INTEGER REFERENCES plan(id),
  card_id    INTEGER REFERENCES card(id),
  versions   TEXT,
  flags      TEXT,
  from_state TEXT,
  to_state   TEXT,
  note       TEXT,
  pr_number  INTEGER,
  payload    TEXT CHECK (payload IS NULL OR json_valid(payload)),
  actor      TEXT NOT NULL,
  token_id   INTEGER REFERENCES token(id),
  via        TEXT NOT NULL,
  at         TEXT NOT NULL,
  UNIQUE (write_id, seq)
) STRICT;
CREATE INDEX event_by_card ON event(card_id, at);
CREATE INDEX event_by_plan ON event(plan_id, id);

CREATE TABLE app_meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE write_receipt (
  write_id     TEXT PRIMARY KEY,
  project_id   INTEGER,
  token_id     INTEGER REFERENCES token(id),
  via          TEXT NOT NULL,
  request_hash BLOB NOT NULL,
  status       INTEGER NOT NULL CHECK (status BETWEEN 200 AND 299),
  response     TEXT NOT NULL,
  claim_hash   BLOB,
  created_at   TEXT NOT NULL
) STRICT;

CREATE TABLE inbox_item (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  card_id    INTEGER NOT NULL REFERENCES card(id),
  event_id   INTEGER NOT NULL REFERENCES event(id),
  seq        INTEGER NOT NULL DEFAULT 0,
  kind       TEXT NOT NULL CHECK (kind IN ('todo','ask')),
  text       TEXT NOT NULL,
  created_at TEXT NOT NULL,
  handled_at TEXT
) STRICT;
CREATE INDEX inbox_open ON inbox_item(created_at) WHERE handled_at IS NULL;
CREATE UNIQUE INDEX inbox_once ON inbox_item(event_id, seq);

CREATE TABLE milestone (
  id       INTEGER PRIMARY KEY,
  plan_id  INTEGER NOT NULL REFERENCES plan(id),
  code     TEXT NOT NULL,
  title    TEXT NOT NULL,
  body     TEXT,
  lane_key TEXT,
  UNIQUE (plan_id, code),
  FOREIGN KEY (plan_id, lane_key) REFERENCES lane(plan_id, key)
) STRICT;

CREATE TABLE milestone_dep (
  milestone_id INTEGER NOT NULL REFERENCES milestone(id),
  card_id      INTEGER NOT NULL REFERENCES card(id),
  PRIMARY KEY (milestone_id, card_id)
) STRICT;

CREATE TABLE decision (
  id            INTEGER PRIMARY KEY,
  plan_id       INTEGER NOT NULL REFERENCES plan(id),
  ord           INTEGER NOT NULL,
  title         TEXT NOT NULL,
  body          TEXT NOT NULL,
  decided_on    TEXT,
  ref           TEXT,
  card_id       INTEGER REFERENCES card(id),
  reopened_at   TEXT,
  superseded_by INTEGER REFERENCES decision(id),
  UNIQUE (plan_id, ord)
) STRICT;

CREATE TABLE reservation (
  namespace   TEXT NOT NULL,
  value       TEXT NOT NULL,
  value_key   TEXT NOT NULL,
  card_id     INTEGER NOT NULL REFERENCES card(id),
  reserved_at TEXT NOT NULL,
  released_at TEXT,
  PRIMARY KEY (namespace, value_key)
) STRICT;

CREATE TABLE finding (
  id      INTEGER PRIMARY KEY,
  plan_id INTEGER NOT NULL REFERENCES plan(id),
  ord     INTEGER NOT NULL,
  item    TEXT NOT NULL,
  result  TEXT NOT NULL CHECK (result IN ('pass','fail','new')),
  said    TEXT,
  card_id INTEGER REFERENCES card(id),
  UNIQUE (plan_id, ord)
) STRICT;

CREATE TABLE plan_link (
  plan_id INTEGER NOT NULL REFERENCES plan(id),
  ord     INTEGER NOT NULL,
  label   TEXT NOT NULL,
  url     TEXT NOT NULL,
  PRIMARY KEY (plan_id, ord)
) STRICT;
