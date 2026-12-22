SELECT t.from_key, t.to_key, t.session_ok, t.owner_ok, t.rules
  FROM plan p
  JOIN workflow_transition t ON t.workflow_id = p.workflow_id
 WHERE p.id = ?1
 ORDER BY t.from_key, t.to_key
