SELECT EXISTS (SELECT 1 FROM decision
                WHERE card_id = ?1 AND superseded_by IS NULL AND reopened_at IS NULL)
