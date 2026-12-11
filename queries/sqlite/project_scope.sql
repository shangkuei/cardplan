SELECT p.id,
       (?1 IS NULL OR ?2 = 'owner'
        OR EXISTS (SELECT 1 FROM token_scope s WHERE s.token_id = ?1 AND s.project_id = p.id))
  FROM project p WHERE p.slug = ?3
