SELECT t.id, t.actor, t.scope, t.expires_at, t.revoked_at, t.created_at,
       COALESCE(t.revoked_at IS NULL
                AND (t.expires_at IS NULL OR julianday(t.expires_at) > julianday(?1))
                AND (t.scope = 'owner'
                     OR EXISTS (SELECT 1 FROM token_scope s WHERE s.token_id = t.id)), 0),
       COALESCE(t.expires_at IS NOT NULL AND julianday(t.expires_at) <= julianday(?1), 1)
  FROM token t WHERE t.hash = ?2
 ORDER BY t.id
