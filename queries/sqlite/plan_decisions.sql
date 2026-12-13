SELECT id, ord, title, body, decided_at, ref, card_id, reopened_at IS NOT NULL,
       superseded_by
  FROM decision
 WHERE plan_id = ?1
 ORDER BY ord
