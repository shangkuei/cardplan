INSERT INTO phase (plan_id, key, title, note, ord) VALUES (?1, ?2, ?3, ?4, ?5)
ON CONFLICT (plan_id, key) DO UPDATE SET title = excluded.title, note = excluded.note,
                                         ord = excluded.ord
