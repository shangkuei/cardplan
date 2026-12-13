SELECT d.milestone_id, d.card_id, c.code, c.plan_id
  FROM milestone_dep d
  JOIN milestone m ON m.id = d.milestone_id
  JOIN plan p ON p.id = m.plan_id
  LEFT JOIN card c ON c.id = d.card_id AND c.project_id = p.project_id
 WHERE m.plan_id = ?1
 ORDER BY d.milestone_id, d.card_id
