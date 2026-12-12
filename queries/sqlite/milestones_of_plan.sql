SELECT m.code, m.title, m.body, m.lane_key,
       (SELECT json_group_array(card_id)
          FROM (SELECT d.card_id FROM milestone_dep d WHERE d.milestone_id = m.id ORDER BY d.card_id))
  FROM milestone m
 WHERE m.plan_id = ?1
 ORDER BY m.code
