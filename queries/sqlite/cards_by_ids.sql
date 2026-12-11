SELECT c.id, c.code, c.title, c.title_v, c.fields, c.project_id, c.plan_id, c.type, c.state,
       ws.class, c.archived
  FROM card c
  LEFT JOIN plan p ON p.id = c.plan_id
  LEFT JOIN workflow_state ws ON ws.workflow_id = p.workflow_id AND ws.key = c.state
 WHERE c.id IN (SELECT value FROM json_each(?1)) AND c.project_id = ?2
 ORDER BY c.id
