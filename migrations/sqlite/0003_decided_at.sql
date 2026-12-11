-- Every timestamp column ends in _at.
ALTER TABLE decision RENAME COLUMN decided_on TO decided_at;
