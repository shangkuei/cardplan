INSERT INTO event (write_id, seq, kind, project_id, plan_id, card_id, versions, flags,
                   from_state, to_state, note, pr_number, payload, actor, token_id, via, created_at)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
RETURNING id
