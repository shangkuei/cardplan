SELECT substr(w.name, instr(w.name, '/') + 1), ws.key, ws.label, ws.class, ws.is_initial,
       ws.rules, w.version
  FROM workflow w
  JOIN workflow_state ws ON ws.workflow_id = w.id
 WHERE w.id = ?1
 ORDER BY ws.ord, ws.key
