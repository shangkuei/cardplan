SELECT ci.card_id, ?1, substr(ci.path, 7)
  FROM card_index ci
  JOIN card s ON s.id = ci.card_id
 WHERE ci.path IN ('links.start', 'links.finish')
   AND ci.value = CAST(?1 AS TEXT)
   AND s.project_id = (SELECT project_id FROM card WHERE id = ?1)
 ORDER BY 1, 3
