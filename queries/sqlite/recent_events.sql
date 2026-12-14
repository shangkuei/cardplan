SELECT e.id, e.kind, e.created_at, e.actor, e.via, p.slug, pl.slug, c.code, c.title,
       e.from_state, e.to_state, e.note
  FROM event e
  LEFT JOIN project p ON p.id = e.project_id
  LEFT JOIN plan pl ON pl.id = e.plan_id
  LEFT JOIN card c ON c.id = e.card_id
 ORDER BY e.id DESC
 LIMIT ?1
