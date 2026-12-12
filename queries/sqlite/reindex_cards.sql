SELECT id, project_id, fields FROM card WHERE id IN (SELECT value FROM json_each(?1))
