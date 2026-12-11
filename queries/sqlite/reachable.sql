WITH RECURSIVE reach(id) AS (
  SELECT ?1
  UNION
  SELECT CAST(ci.value AS INTEGER)
    FROM card_index ci
    JOIN reach r ON ci.card_id = r.id
    JOIN card t ON t.id = CAST(ci.value AS INTEGER)
   WHERE ci.path IN ('links.start', 'links.finish')
     AND t.project_id = (SELECT project_id FROM card WHERE id = ?1)
)
SELECT ci.card_id, CAST(ci.value AS INTEGER), substr(ci.path, 7)
  FROM card_index ci
  JOIN reach r ON ci.card_id = r.id
  JOIN card t ON t.id = CAST(ci.value AS INTEGER)
 WHERE ci.path IN ('links.start', 'links.finish')
   AND t.project_id = (SELECT project_id FROM card WHERE id = ?1)
 ORDER BY 1, 2, 3
