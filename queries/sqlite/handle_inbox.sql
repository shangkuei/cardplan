UPDATE inbox_item SET handled_at = COALESCE(handled_at, ?2) WHERE id = ?1
RETURNING handled_at
