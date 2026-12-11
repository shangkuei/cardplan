INSERT INTO decision (plan_id, ord, title, body, decided_on, card_id)
SELECT c.plan_id,
       COALESCE((SELECT max(ord) FROM decision WHERE plan_id = c.plan_id), 0) + 1,
       ?2, ?3, ?4, c.id
  FROM card c
 WHERE c.id = ?1
RETURNING id, plan_id
