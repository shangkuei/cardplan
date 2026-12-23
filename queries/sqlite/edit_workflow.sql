UPDATE workflow SET version = ?3
 WHERE project_id = ?1 AND name = ?1 || '/' || ?2 AND version = ?3 - 1
RETURNING id
