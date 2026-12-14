SELECT card_id, released_at IS NOT NULL FROM reservation WHERE namespace = ?1 AND value_key = ?2
