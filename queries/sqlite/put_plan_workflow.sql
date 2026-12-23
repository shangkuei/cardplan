INSERT INTO plan_workflow (plan_id, type, workflow_id)
SELECT ?1, ?2, id FROM workflow WHERE name = ?3
