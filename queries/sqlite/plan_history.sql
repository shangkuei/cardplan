SELECT c.id
  FROM card c
 WHERE c.plan_id = ?1
   AND (EXISTS (SELECT 1 FROM event e WHERE e.card_id = c.id AND e.kind = 'status'
                   AND COALESCE(e.payload ->> '$.op', '') <> 'state_map')
        OR EXISTS (SELECT 1 FROM decision d WHERE d.card_id = c.id))
 ORDER BY c.id
