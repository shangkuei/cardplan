SELECT title, body, decided_at, ref, card_id, reopened_at IS NOT NULL
  FROM decision
 WHERE plan_id = ?1 AND superseded_by IS NULL
 ORDER BY ord
