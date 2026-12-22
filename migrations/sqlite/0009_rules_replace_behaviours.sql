-- Workflow rules replace the behaviours of type settings. In every plan, a type with a
-- behaviour moves to the built-in workflow that adds the same rule to the one it follows,
-- and `handled_by` keeps who does its work.
--
-- Where no built-in has the same states and the rule, a type without cards whose workflow
-- has no rules takes one with the rule. Any other type would lose a rule: one with cards,
-- with both behaviours or one no built-in has (a plugin's, or a PR asked for only when
-- done), whose workflow has other rules, or named `default` (the key of the plan's own
-- workflow). For these the migration fails on the NOT NULL column and changes nothing;
-- the SELECT below names them.
CREATE TABLE type_with_behaviours (
  plan_id                      INTEGER NOT NULL,
  type                         TEXT    NOT NULL,
  workflow_with_the_same_rules INTEGER NOT NULL
) STRICT;

INSERT INTO type_with_behaviours
  SELECT o.plan_id, o.type, (
         SELECT id FROM workflow WHERE name = CASE
           WHEN o.type = 'default' OR o.other OR (o.pr AND o.decides) THEN NULL
           WHEN o.pr AND w.name IN ('merge', 'merge-pr') THEN 'merge-pr'
           WHEN o.pr AND w.name IN ('deferrable', 'deferrable-pr') THEN 'deferrable-pr'
           WHEN o.decides AND w.name IN ('deferrable', 'deferrable-decide') THEN 'deferrable-decide'
           WHEN EXISTS (SELECT 1 FROM card c WHERE c.plan_id = o.plan_id AND c.type = o.type) THEN NULL
           WHEN EXISTS (SELECT rules FROM workflow_state WHERE workflow_id = w.id AND rules <> '[]'
                        UNION ALL
                        SELECT rules FROM workflow_transition WHERE workflow_id = w.id AND rules <> '[]')
             THEN NULL
           WHEN o.pr THEN 'deferrable-pr'
           ELSE 'deferrable-decide' END)
    FROM (SELECT b.plan_id, b.type, b.workflow_id,
                 max(b.name = 'pr_on_review') AS pr, max(b.name = 'decision_on_done') AS decides,
                 max(b.name NOT IN ('pr_on_review', 'decision_on_done') OR b.stage = 'done') AS other
            FROM (SELECT p.id AS plan_id, t.key AS type,
                         coalesce(m.workflow_id, p.workflow_id) AS workflow_id,
                         CASE e.type WHEN 'object' THEN json_extract(e.value, '$.name')
                                     ELSE e.value END AS name,
                         CASE e.type WHEN 'object' THEN json_extract(e.value, '$.settings.stage')
                                     ELSE '' END AS stage
                    FROM schema_def d
                    JOIN plan p ON p.project_id = d.project_id
                               AND (d.plan_id IS NULL OR d.plan_id = p.id)
                    JOIN json_each(d.body, '$.types') t
                    JOIN json_each(d.body, t.fullkey || '.behaviours') e
                    LEFT JOIN plan_workflow m ON m.plan_id = p.id AND m.type = t.key
                   WHERE d.name = 'type') b
           WHERE b.name IS NOT NULL
           GROUP BY b.plan_id, b.type) o
    JOIN workflow w ON w.id = o.workflow_id;

INSERT OR REPLACE INTO plan_workflow (plan_id, type, workflow_id)
  SELECT plan_id, type, workflow_with_the_same_rules FROM type_with_behaviours;
UPDATE plan SET version = version + 1
 WHERE id IN (SELECT plan_id FROM type_with_behaviours);
DROP TABLE type_with_behaviours;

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
