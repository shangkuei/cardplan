DELETE FROM phase WHERE plan_id = ?1 AND key NOT IN (SELECT value FROM json_each(?2))
