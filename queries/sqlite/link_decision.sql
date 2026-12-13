UPDATE decision SET superseded_by = ?3
 WHERE id = ?1 AND plan_id = ?2 AND card_id IS NULL AND superseded_by IS NULL
   AND EXISTS (SELECT 1 FROM decision b
                WHERE b.id = ?3 AND b.plan_id = ?2 AND b.ord > decision.ord
                  AND b.superseded_by IS NULL AND b.reopened_at IS NULL)
