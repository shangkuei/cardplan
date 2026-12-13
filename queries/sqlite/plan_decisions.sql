SELECT d.id, d.ord, d.title, d.body, d.decided_at, d.ref, d.card_id,
       d.reopened_at IS NOT NULL, d.superseded_by, c.code, c.plan_id
  FROM decision d
  JOIN plan p ON p.id = d.plan_id
  LEFT JOIN card c ON c.id = d.card_id AND c.project_id = p.project_id
 WHERE d.plan_id = ?1
 ORDER BY d.ord
