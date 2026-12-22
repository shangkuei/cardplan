-- The code moves into the card's fields, as every other value but the id and the title;
-- the column is derived from there.

-- `code` is now a reserved name. A data schema named `code` would lose its data here, and
-- one with a field named `code` could no longer be read: stop instead.
CREATE TABLE code_schema_in_use (
  n INTEGER NOT NULL CONSTRAINT no_data_schema_or_field_may_be_named_code CHECK (n = 0)
) STRICT;
INSERT INTO code_schema_in_use
  SELECT (SELECT count(*) FROM schema_def WHERE name = 'code'
             OR json_type(body, '$.properties.code') IS NOT NULL)
       + (SELECT count(*) FROM card WHERE json_type(fields, '$.code') IS NOT NULL);
DROP TABLE code_schema_in_use;

UPDATE card SET fields = json_set(fields, '$.code', json_object('_v', 1, 'value', code));
DROP INDEX card_code;
ALTER TABLE card DROP COLUMN code;
ALTER TABLE card ADD COLUMN code TEXT NOT NULL
  GENERATED ALWAYS AS (json_extract(fields, '$.code.value')) VIRTUAL;
CREATE UNIQUE INDEX card_code ON card(project_id, code);
