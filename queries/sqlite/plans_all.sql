SELECT pl.id, p.slug, pl.slug, pl.title,
       (SELECT json_group_object(m.type, m.name)
          FROM (SELECT 'default' AS type, substr(w.name, instr(w.name, '/') + 1) AS name
                UNION ALL
                SELECT pw.type, substr(o.name, instr(o.name, '/') + 1)
                  FROM plan_workflow pw JOIN workflow o ON o.id = pw.workflow_id
                 WHERE pw.plan_id = pl.id) m), pl.status, pl.version, pl.created_at,
       pl.updated_at
  FROM plan pl
  JOIN project p ON p.id = pl.project_id
  JOIN workflow w ON w.id = pl.workflow_id
 WHERE ?1 IS NULL OR p.slug = ?1
 ORDER BY p.slug, pl.slug
