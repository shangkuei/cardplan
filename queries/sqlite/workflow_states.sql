SELECT w.name, ws.key, ws.label, ws.class, ws.is_initial, ws.is_review, ws.rules
  FROM workflow w
  JOIN workflow_state ws ON ws.workflow_id = w.id
 WHERE w.id = ?1
 ORDER BY ws.ord, ws.key
