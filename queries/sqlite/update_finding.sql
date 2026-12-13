UPDATE finding SET item = ?3, result = ?4, said = ?5,
       card_id = CASE WHEN ?7 THEN ?6 ELSE card_id END
 WHERE id = ?1 AND plan_id = ?2
