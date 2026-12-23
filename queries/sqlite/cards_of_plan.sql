SELECT c.id, c.code, c.title, c.title_v, c.fields, c.project_id, c.plan_id, c.type, c.state,
       ws.class, c.archived,
       COALESCE(pw.workflow_id, p.workflow_id) IN (SELECT workflow_id FROM deciding_workflow)
  FROM card c
  LEFT JOIN plan p ON p.id = c.plan_id
  LEFT JOIN plan_workflow pw ON pw.plan_id = c.plan_id AND pw.type = c.type
  LEFT JOIN workflow_state ws
         ON ws.workflow_id = COALESCE(pw.workflow_id, p.workflow_id) AND ws.key = c.state
 WHERE c.plan_id = ?1
   AND (?2 IS NULL OR c.state = ?2)
   AND (?3 IS NULL OR c.type = ?3)
   AND NOT EXISTS (
         SELECT 1 FROM json_each(?4) f
          WHERE NOT EXISTS (
                  SELECT 1 FROM card_index i
                   WHERE i.card_id = c.id
                     AND i.path = json_extract(f.value, '$[0]')
                     AND i.value = json_extract(f.value, '$[1]')))
 ORDER BY c.id
