-- Workflow rules replace the behaviours of type settings. A type with a behaviour follows
-- the built-in workflow with the same rule, in every plan that gives it no other, and
-- `handled_by` keeps who does its work.
INSERT OR IGNORE INTO plan_workflow (plan_id, type, workflow_id)
  SELECT p.id, t.key, ruled.id
    FROM schema_def d
    JOIN plan p ON p.project_id = d.project_id AND (d.plan_id IS NULL OR d.plan_id = p.id)
    JOIN workflow plain ON plain.id = p.workflow_id,
         json_each(d.body, '$.types') t,
         json_each(d.body, t.fullkey || '.behaviours') b
    JOIN workflow ruled ON ruled.name = plain.name ||
         CASE CASE b.type WHEN 'object' THEN json_extract(b.value, '$.name') ELSE b.value END
           WHEN 'pr_on_review' THEN '-pr' WHEN 'decision_on_done' THEN '-decide' END
   WHERE d.name = 'type';

UPDATE schema_def
   SET body = json_set(body, '$.types', json((
         SELECT json_group_object(t.key, CASE t.type
           WHEN 'object' THEN json_set(json_remove(t.value, '$.behaviours'), '$.handled_by',
             CASE WHEN EXISTS (
               SELECT 1 FROM json_tree(t.value, '$.behaviours') b WHERE b.atom = 'pr_on_review'
             ) THEN 'session' ELSE 'owner' END)
           ELSE json_quote(t.value) END)
           FROM json_each(schema_def.body, '$.types') t)))
 WHERE name = 'type' AND json_type(body, '$.types') = 'object';

-- A rule on the state says what a review state needs.
ALTER TABLE workflow_state DROP COLUMN is_review;
