SELECT name, plan_id, body, version FROM schema_def
 WHERE project_id = ?1
 ORDER BY COALESCE(plan_id, 0), name
