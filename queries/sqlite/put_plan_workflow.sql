INSERT INTO plan_workflow (plan_id, type, workflow_id)
SELECT p.id, ?2, w.id
  FROM plan p
  JOIN workflow w
    ON w.name = ?3 OR (w.project_id = p.project_id AND w.name = p.project_id || '/' || ?3)
 WHERE p.id = ?1
