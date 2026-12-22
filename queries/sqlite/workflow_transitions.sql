SELECT from_key, to_key, session_ok, owner_ok, rules
  FROM workflow_transition
 WHERE workflow_id = ?1
 ORDER BY from_key, to_key
