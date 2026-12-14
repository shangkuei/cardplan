SELECT r.card_id, r.namespace, r.value, r.value_key
  FROM reservation r
  JOIN card c ON c.id = r.card_id
 WHERE c.plan_id = ?1 AND r.released_at IS NULL
 ORDER BY r.namespace, r.reserved_at, r.value_key, r.value
