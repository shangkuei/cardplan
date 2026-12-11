SELECT p.id, pl.id
  FROM project p
  LEFT JOIN plan pl ON pl.project_id = p.id AND pl.slug = ?2
 WHERE p.slug = ?1
