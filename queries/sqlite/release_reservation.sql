UPDATE reservation SET released_at = COALESCE(released_at, ?3)
 WHERE namespace = ?1 AND value_key = ?2
RETURNING released_at
