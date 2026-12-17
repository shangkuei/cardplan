SELECT id, kind, created_at, actor, via, from_state, to_state, note, pr_number
  FROM event
 WHERE card_id = ?1
 ORDER BY id DESC
 LIMIT ?2
