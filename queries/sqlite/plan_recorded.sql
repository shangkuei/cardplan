SELECT DISTINCT d.card_id
  FROM decision d
  JOIN card c ON c.id = d.card_id
 WHERE c.plan_id = ?1
 ORDER BY d.card_id
