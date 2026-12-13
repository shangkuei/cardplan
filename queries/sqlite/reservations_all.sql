SELECT r.namespace, r.value, p.slug, pl.slug, c.code, r.reserved_at, r.released_at
  FROM reservation r
  JOIN card c ON c.id = r.card_id
  JOIN project p ON p.id = c.project_id
  JOIN plan pl ON pl.id = c.plan_id
 WHERE (?1 IS NULL OR r.namespace = ?1)
   AND (?2 IS NULL OR (p.slug = ?2 AND c.code = ?3))
 ORDER BY r.namespace, r.reserved_at, r.value_key, r.value
