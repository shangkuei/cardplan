SELECT id, dimension, key, title, body, ord, starts_on, ends_on, closed_at, version
  FROM card_group
 ORDER BY dimension, ord, id
