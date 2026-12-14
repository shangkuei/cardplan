SELECT f.id, f.ord, f.item, f.result, f.said, f.card_id, c.code, c.plan_id
  FROM finding f
  JOIN plan p ON p.id = f.plan_id
  LEFT JOIN card c ON c.id = f.card_id AND c.project_id = p.project_id
 WHERE f.plan_id = ?1
 ORDER BY f.ord
