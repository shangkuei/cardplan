UPDATE card_group SET title = ?4, body = ?5, ord = ?6, starts_on = ?7, ends_on = ?8,
       closed_at = ?9, version = version + 1
 WHERE id = ?1 AND dimension = ?2 AND key = ?3
