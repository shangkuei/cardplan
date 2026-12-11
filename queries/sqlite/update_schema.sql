UPDATE schema_def SET body = ?4, version = ?5, updated_at = ?6
 WHERE project_id = ?1 AND plan_id IS ?2 AND name = ?3
   AND version = ?5 - 1
