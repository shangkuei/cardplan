SELECT c.id, c.code, c.title, c.title_v, c.fields, c.project_id, c.plan_id, c.type, c.state,
       ws.class, c.archived,
       COALESCE(pw.workflow_id, p.workflow_id) IN (SELECT workflow_id FROM deciding_workflow)
  FROM card c
  LEFT JOIN plan p ON p.id = c.plan_id
  LEFT JOIN plan_workflow pw ON pw.plan_id = c.plan_id AND pw.type = c.type
  LEFT JOIN workflow_state ws
         ON ws.workflow_id = COALESCE(pw.workflow_id, p.workflow_id) AND ws.key = c.state
 WHERE c.project_id = (SELECT id FROM project WHERE slug = ?1) AND c.code = ?2
