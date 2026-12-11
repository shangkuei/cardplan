SELECT scope,
       COALESCE(revoked_at IS NULL
                AND (expires_at IS NULL OR julianday(expires_at) > julianday(?2))
                AND (scope = 'owner'
                     OR EXISTS (SELECT 1 FROM token_scope s WHERE s.token_id = token.id)), 0)
  FROM token WHERE id = ?1
