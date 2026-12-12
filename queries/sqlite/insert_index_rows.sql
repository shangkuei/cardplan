INSERT INTO card_index (card_id, path, value)
SELECT value ->> 0, value ->> 1, value ->> 2 FROM json_each(?1)
