SELECT r.namespace, r.value, p.slug, pl.slug, c.code, r.reserved_at, r.released_at
  FROM reservation r
  JOIN card c ON c.id = r.card_id
  JOIN project p ON p.id = c.project_id
  JOIN plan pl ON pl.id = c.plan_id
 ORDER BY r.namespace, r.reserved_at, r.value
