SELECT NULL, workflow_id FROM plan WHERE id = ?1
UNION ALL
SELECT type, workflow_id FROM plan_workflow WHERE plan_id = ?1
