SELECT name, plan_id, body, version FROM schema_def
 WHERE project_id = ?1 AND (plan_id IS NULL OR plan_id = ?2)
 ORDER BY COALESCE(plan_id, 0), name
