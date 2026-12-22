SELECT g.group_id, p.id, p.slug
  FROM card_group_project g
  JOIN project p ON p.id = g.project_id
 ORDER BY g.group_id, p.slug
