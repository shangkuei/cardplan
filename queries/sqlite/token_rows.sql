SELECT t.id, t.actor, t.scope, t.expires_at, t.revoked_at, t.created_at,
       COALESCE(t.revoked_at IS NULL
                AND (t.expires_at IS NULL
                     OR julianday(t.expires_at) > julianday(strftime('%Y-%m-%dT%H:%M:%fZ', 'now')))
                AND (t.scope = 'owner'
                     OR EXISTS (SELECT 1 FROM token_scope s WHERE s.token_id = t.id)), 0)
  FROM token t
 WHERE (?1 IS NULL OR t.id = ?1) AND (?2 IS NULL OR t.hash = ?2)
 ORDER BY t.id
