-- The workflow of a plan's cards of one type. Other types follow the plan's own workflow.
CREATE TABLE plan_workflow (
  plan_id     INTEGER NOT NULL REFERENCES plan(id),
  type        TEXT    NOT NULL,
  workflow_id INTEGER NOT NULL REFERENCES workflow(id),
  PRIMARY KEY (plan_id, type)
) STRICT;

-- Workflows whose finished cards record a decision. A migration that rebuilds
-- workflow_state drops this view first and creates it again.
CREATE VIEW deciding_workflow AS
  SELECT DISTINCT s.workflow_id
    FROM workflow_state s, json_tree(s.rules) r
   WHERE r.key = 'rule' AND r.atom = 'record_decision';
