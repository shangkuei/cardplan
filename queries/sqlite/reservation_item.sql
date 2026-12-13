SELECT r.value, r.card_id, c.code, c.plan_id, c.project_id, p.slug, r.reserved_at, r.released_at
  FROM reservation r
  JOIN card c ON c.id = r.card_id
  JOIN project p ON p.id = c.project_id
 WHERE r.namespace = ?1 AND r.value_key = ?2
