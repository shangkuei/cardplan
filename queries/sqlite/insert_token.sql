INSERT INTO token (actor, hash, scope, created_at)
VALUES (?1, ?2, 'owner', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
RETURNING id
