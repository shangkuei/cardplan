SELECT pl.id, p.slug, pl.slug, pl.title,
       (SELECT json_group_object(m.type, m.name)
          FROM (SELECT 'default' AS type, substr(w.name, instr(w.name, '/') + 1) AS name
                UNION ALL
                SELECT pw.type, substr(o.name, instr(o.name, '/') + 1)
                  FROM plan_workflow pw JOIN workflow o ON o.id = pw.workflow_id
                 WHERE pw.plan_id = pl.id) m), pl.status, pl.version, pl.created_at,
       pl.updated_at, pl.kicker, pl.lede, pl.revision, pl.lane_label, pl.preamble,
       pl.op_preamble, pl.project_id
  FROM plan pl
  JOIN project p ON p.id = pl.project_id
  JOIN workflow w ON w.id = pl.workflow_id
 WHERE pl.id = ?1
