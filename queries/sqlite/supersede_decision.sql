UPDATE decision SET superseded_by = ?3
 WHERE id = ?1 AND plan_id = ?2 AND card_id IS NULL AND superseded_by IS NULL
