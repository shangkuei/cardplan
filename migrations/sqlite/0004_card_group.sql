-- Named groups of cards, such as cycles, shared by the projects they are open to. What a
-- dimension means is up to its users.
CREATE TABLE card_group (
  id        INTEGER PRIMARY KEY,
  dimension TEXT NOT NULL,                    -- 'cycle'
  key       TEXT NOT NULL,                    -- '2026-w52'; cards name a group by it
  title     TEXT NOT NULL,
  body      TEXT,
  ord       INTEGER NOT NULL,
  starts_on TEXT,                             -- YYYY-MM-DD
  ends_on   TEXT,                             -- YYYY-MM-DD
  closed_at TEXT,                             -- set while the group is closed
  version   INTEGER NOT NULL DEFAULT 1,       -- raised by every edit that changes it
  UNIQUE (dimension, key)
) STRICT;

CREATE TABLE card_group_project (             -- the projects a group is open to
  group_id   INTEGER NOT NULL REFERENCES card_group(id),
  project_id INTEGER NOT NULL REFERENCES project(id),
  PRIMARY KEY (group_id, project_id)
) STRICT;
