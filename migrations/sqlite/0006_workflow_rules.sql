-- States and transitions carry rules, as a JSON list of {"rule": name, …settings}.
ALTER TABLE workflow_state ADD COLUMN rules TEXT NOT NULL DEFAULT '[]'
  CHECK (json_valid(rules) AND json_type(rules) = 'array');

-- A transition may start in any state ('*'), which the old foreign key refuses, and
-- says whether the owner may take it without force.
CREATE TABLE workflow_transition_new (
  workflow_id INTEGER NOT NULL REFERENCES workflow(id),
  from_key    TEXT NOT NULL,
  to_key      TEXT NOT NULL,
  session_ok  INTEGER NOT NULL DEFAULT 1,
  owner_ok    INTEGER NOT NULL DEFAULT 1,
  rules       TEXT NOT NULL DEFAULT '[]'
    CHECK (json_valid(rules) AND json_type(rules) = 'array'),
  PRIMARY KEY (workflow_id, from_key, to_key),
  FOREIGN KEY (workflow_id, to_key) REFERENCES workflow_state(workflow_id, key),
  CHECK (session_ok OR owner_ok)
) STRICT;
INSERT INTO workflow_transition_new (workflow_id, from_key, to_key, session_ok)
  SELECT workflow_id, from_key, to_key, session_ok FROM workflow_transition;
DROP TABLE workflow_transition;
ALTER TABLE workflow_transition_new RENAME TO workflow_transition;

-- The built-in workflows with rules: the states and transitions of the two without.
-- Must match cardplan_core::workflow::Workflow::builtins().
INSERT INTO workflow (name) VALUES ('merge-pr'), ('deferrable-pr'), ('deferrable-decide');

INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial, is_review, rules)
  SELECT n.id, s.key, s.label, s.class, s.ord, s.is_initial, s.is_review,
         CASE
           WHEN n.name IN ('merge-pr', 'deferrable-pr') AND (s.is_review OR s.class = 'done')
             THEN '[{"rule":"require_field","field":"workflow.pr"}]'
           WHEN n.name = 'deferrable-decide' AND s.class = 'done'
             THEN '[{"rule":"record_decision"}]'
           ELSE '[]'
         END
    FROM workflow n
    JOIN workflow o ON o.name = CASE n.name WHEN 'merge-pr' THEN 'merge' ELSE 'deferrable' END
    JOIN workflow_state s ON s.workflow_id = o.id
   WHERE n.name IN ('merge-pr', 'deferrable-pr', 'deferrable-decide');

INSERT INTO workflow_transition (workflow_id, from_key, to_key, session_ok, owner_ok)
  SELECT n.id, t.from_key, t.to_key, t.session_ok, t.owner_ok
    FROM workflow n
    JOIN workflow o ON o.name = CASE n.name WHEN 'merge-pr' THEN 'merge' ELSE 'deferrable' END
    JOIN workflow_transition t ON t.workflow_id = o.id
   WHERE n.name IN ('merge-pr', 'deferrable-pr', 'deferrable-decide');
