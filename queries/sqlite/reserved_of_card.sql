SELECT namespace, value
  FROM reservation
 WHERE card_id = ?1 AND released_at IS NULL
 ORDER BY namespace, reserved_at, value
