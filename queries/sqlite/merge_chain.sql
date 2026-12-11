WITH RECURSIVE chain(id, into_id) AS (
  SELECT ci.card_id, CAST(ci.value AS INTEGER)
    FROM card_index ci
   WHERE ci.card_id = ?1 AND ci.path = 'lifecycle.merged_into'
  UNION
  SELECT ci.card_id, CAST(ci.value AS INTEGER)
    FROM card_index ci
    JOIN chain c ON ci.card_id = c.into_id
   WHERE ci.path = 'lifecycle.merged_into'
)
SELECT id, into_id FROM chain
