SELECT i.id, i.kind, i.text, i.created_at, c.code, c.title, p.slug, pl.slug,
       CASE WHEN json_type(c.fields, '$.workflow.pr') = 'integer'
            THEN json_extract(c.fields, '$.workflow.pr') END,
       e.note
  FROM inbox_item i
  JOIN card c ON c.id = i.card_id
  JOIN project p ON p.id = c.project_id
  JOIN plan pl ON pl.id = c.plan_id
  JOIN event e ON e.id = i.event_id
 WHERE i.handled_at IS NULL AND pl.status = 'active'
 ORDER BY i.created_at DESC, i.event_id DESC, i.seq
