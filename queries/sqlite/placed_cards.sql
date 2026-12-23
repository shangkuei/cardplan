SELECT c.id, c.plan_id, c.type, c.state, COALESCE(json_extract(c.fields, '$.workflow._v'), 0)
  FROM card c
  JOIN plan p ON p.id = c.plan_id
  LEFT JOIN plan_workflow pw ON pw.plan_id = c.plan_id AND pw.type = c.type
 WHERE p.project_id = ?1
   AND (?2 IS NULL OR p.id = ?2)
   AND (?3 IS NULL OR COALESCE(pw.workflow_id, p.workflow_id) =
         (SELECT id FROM workflow WHERE project_id = ?1 AND name = ?1 || '/' || ?3))
 ORDER BY c.id
