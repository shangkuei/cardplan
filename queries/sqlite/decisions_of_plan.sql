SELECT title, body
  FROM decision
 WHERE plan_id = ?1 AND superseded_by IS NULL AND reopened_at IS NULL
 ORDER BY ord
