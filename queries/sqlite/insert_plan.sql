INSERT INTO plan (id, project_id, slug, title, workflow_id, created_at, updated_at)
SELECT ?1, ?2, ?3, ?4, w.id, ?6, ?6 FROM workflow w 
 WHERE w.name = ?5 OR (w.project_id = ?2 AND w.name = ?2 || '/' || ?5)
