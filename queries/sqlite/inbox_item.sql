SELECT i.card_id, c.project_id, c.plan_id, i.handled_at
  FROM inbox_item i
  JOIN card c ON c.id = i.card_id
 WHERE i.id = ?1
