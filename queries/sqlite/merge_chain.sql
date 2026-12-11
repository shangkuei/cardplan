WITH RECURSIVE chain(id, into_id) AS (
  SELECT ci.card_id, CAST(ci.value AS INTEGER)
    FROM card_index ci
    JOIN card t ON t.id = CAST(ci.value AS INTEGER)
   WHERE ci.card_id = ?1 AND ci.path = 'lifecycle.merged_into'
     AND t.project_id = (SELECT project_id FROM card WHERE id = ?1)
  UNION
  SELECT ci.card_id, CAST(ci.value AS INTEGER)
    FROM card_index ci
    JOIN chain c ON ci.card_id = c.into_id
    JOIN card t ON t.id = CAST(ci.value AS INTEGER)
   WHERE ci.path = 'lifecycle.merged_into'
     AND t.project_id = (SELECT project_id FROM card WHERE id = ?1)
)
SELECT id, into_id FROM chain
