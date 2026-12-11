SELECT scope,
       COALESCE(revoked_at IS NULL
                AND (expires_at IS NULL OR julianday(expires_at) > julianday(?2)), 0)
  FROM token WHERE id = ?1
