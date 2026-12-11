SELECT p.slug, pl.slug
  FROM token_scope s
  JOIN project p ON p.id = s.project_id
  LEFT JOIN plan pl ON pl.id = s.plan_id
 WHERE s.token_id = ?1
 ORDER BY p.slug, pl.slug IS NOT NULL, pl.slug
