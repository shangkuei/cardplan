UPDATE card
   SET fields = json_set(fields, '$.workflow.state', ?3,
                         '$.workflow._v', COALESCE(json_extract(fields, '$.workflow._v'), 0) + 1,
                         '$.audit.created_at', COALESCE(fields ->> '$.audit.created_at',
                                                        fields ->> '$.audit.updated_at', ?4),
                         '$.audit.created_by', COALESCE(fields ->> '$.audit.created_by',
                                                        fields ->> '$.audit.updated_by', ?5),
                         '$.audit.updated_at', ?4, '$.audit.updated_by', ?5)
 WHERE id IN (SELECT value FROM json_each(?1)) AND project_id = ?2
