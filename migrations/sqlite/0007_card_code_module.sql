-- The code moves into the card's fields, as every other value but the id and the title;
-- the column is derived from there.

-- A data schema named `code`, or its data, would be overwritten: stop instead.
CREATE TABLE code_schema_in_use (n INTEGER NOT NULL CHECK (n = 0)) STRICT;
INSERT INTO code_schema_in_use
  SELECT (SELECT count(*) FROM schema_def WHERE name = 'code')
       + (SELECT count(*) FROM card WHERE json_type(fields, '$.code') IS NOT NULL);
DROP TABLE code_schema_in_use;

UPDATE card SET fields = json_set(fields, '$.code', json_object('_v', 1, 'value', code));
DROP INDEX card_code;
ALTER TABLE card DROP COLUMN code;
ALTER TABLE card ADD COLUMN code TEXT NOT NULL
  GENERATED ALWAYS AS (json_extract(fields, '$.code.value')) VIRTUAL;
CREATE UNIQUE INDEX card_code ON card(project_id, code);
