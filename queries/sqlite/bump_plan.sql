UPDATE plan SET version = version + 1, updated_at = ?2
 WHERE id = (SELECT plan_id FROM card WHERE id = ?1)
