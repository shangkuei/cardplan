SELECT pl.id, p.slug, pl.slug, pl.title, w.name, pl.status, pl.version, pl.created_at,
       pl.updated_at
  FROM plan pl
  JOIN project p ON p.id = pl.project_id
  JOIN workflow w ON w.id = pl.workflow_id
 WHERE ?1 IS NULL OR p.slug = ?1
 ORDER BY p.slug, pl.slug
