SELECT json_extract(fields, '$.audit') FROM card WHERE id = ?1
