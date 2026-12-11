SELECT c.id, c.code, c.title, c.title_v, c.fields, c.project_id, c.plan_id, c.type, c.state,
       ws.class, c.archived
  FROM card c
  LEFT JOIN plan p ON p.id = c.plan_id
  LEFT JOIN workflow_state ws ON ws.workflow_id = p.workflow_id AND ws.key = c.state
 WHERE c.project_id = (SELECT id FROM project WHERE slug = ?1) AND c.code = ?2
