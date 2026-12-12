SELECT 'card', NULL, NULL WHERE EXISTS (SELECT 1 FROM card WHERE plan_id = ?1)
UNION
SELECT 'lane', json_extract(fields, '$.plan.lane'), NULL
  FROM card WHERE plan_id = ?1 AND json_extract(fields, '$.plan.lane') IS NOT NULL
UNION
SELECT 'phase', json_extract(fields, '$.plan.phase'), NULL
  FROM card WHERE plan_id = ?1 AND json_extract(fields, '$.plan.phase') IS NOT NULL
UNION
SELECT 'lane', lane_key, NULL FROM milestone WHERE plan_id = ?1 AND lane_key IS NOT NULL
