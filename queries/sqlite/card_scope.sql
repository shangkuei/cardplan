SELECT c.id,
       (?1 IS NULL OR ?2 = 'owner'
        OR EXISTS (SELECT 1 FROM token_scope s
                    WHERE s.token_id = ?1 AND s.project_id = ?3
                      AND (s.plan_id IS NULL OR s.plan_id = c.plan_id)))
  FROM card c WHERE c.project_id = ?3 AND c.code = ?4
