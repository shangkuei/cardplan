UPDATE plan
   SET title = ?3, kicker = ?4, lede = ?5, revision = ?6,
       workflow_id = (SELECT id FROM workflow
                       WHERE name = ?7 OR (project_id = ?2 AND name = ?2 || '/' || ?7)),
       lane_label = ?8, preamble = ?9, op_preamble = ?10,
       version = version + 1, updated_at = ?11
 WHERE id = ?1 AND project_id = ?2
