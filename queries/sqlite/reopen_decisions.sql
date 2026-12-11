UPDATE decision SET reopened_at = ?2
 WHERE card_id = ?1 AND superseded_by IS NULL AND reopened_at IS NULL
RETURNING plan_id
