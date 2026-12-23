INSERT INTO workflow (name, project_id) VALUES (?1 || '/' || ?2, ?1) RETURNING id
