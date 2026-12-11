UPDATE card
   SET title = COALESCE(?2, title), title_v = COALESCE(?3, title_v), fields = ?4
 WHERE id = ?1
RETURNING project_id
