SELECT m.code, m.title, m.body, m.lane_key,
       (SELECT json_group_array(d.card_id) FROM milestone_dep d WHERE d.milestone_id = m.id)
  FROM milestone m
 WHERE m.plan_id = ?1
 ORDER BY m.code
