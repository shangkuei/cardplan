SELECT w.name, ws.key, ws.label, ws.class, ws.is_initial, ws.is_review, ws.rules
  FROM plan p
  JOIN workflow w ON w.id = p.workflow_id
  JOIN workflow_state ws ON ws.workflow_id = w.id
 WHERE p.id = ?1
 ORDER BY ws.ord, ws.key
