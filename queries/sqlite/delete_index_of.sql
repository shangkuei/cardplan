DELETE FROM card_index WHERE card_id IN (SELECT value FROM json_each(?1))
