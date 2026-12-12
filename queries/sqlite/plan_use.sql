SELECT 'card', NULL, NULL WHERE EXISTS (SELECT 1 FROM card WHERE plan_id = ?1)
UNION
SELECT 'lane', CAST(json_extract(fields, '$.plan.lane') AS TEXT), NULL
  FROM card WHERE plan_id = ?1 AND json_extract(fields, '$.plan.lane') IS NOT NULL
UNION
SELECT 'phase', CAST(json_extract(fields, '$.plan.phase') AS TEXT), NULL
  FROM card WHERE plan_id = ?1 AND json_extract(fields, '$.plan.phase') IS NOT NULL
UNION
SELECT 'lane', lane_key, NULL FROM milestone WHERE plan_id = ?1 AND lane_key IS NOT NULL
