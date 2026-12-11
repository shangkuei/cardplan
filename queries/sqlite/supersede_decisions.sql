UPDATE decision SET superseded_by = ?2
 WHERE card_id = ?1 AND id <> ?2 AND superseded_by IS NULL
RETURNING plan_id
