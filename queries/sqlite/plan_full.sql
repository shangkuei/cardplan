SELECT pl.id, p.slug, pl.slug, pl.title, w.name, pl.status, pl.version, pl.created_at,
       pl.updated_at, pl.kicker, pl.lede, pl.revision, pl.lane_label, pl.preamble,
       pl.op_preamble, pl.project_id
  FROM plan pl
  JOIN project p ON p.id = pl.project_id
  JOIN workflow w ON w.id = pl.workflow_id
 WHERE pl.id = ?1
