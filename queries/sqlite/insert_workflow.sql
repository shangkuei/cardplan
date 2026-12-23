INSERT INTO workflow (name, project_id)
SELECT ?1 || '/' || ?2, ?1
 WHERE NOT EXISTS (SELECT 1 FROM workflow WHERE name = ?2)
RETURNING id
