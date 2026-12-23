-- A workflow of a project's own is stored as `<project id>/<name>`, so `workflow.name`
-- stays unique and never meets a built-in's name, which has no slash. Clients see the
-- part after the slash. A built-in belongs to no project; a migration that adds one must
-- first handle a project that has a workflow of that name, since plans find both by it.
ALTER TABLE workflow ADD COLUMN project_id INTEGER REFERENCES project(id);
ALTER TABLE workflow ADD COLUMN version INTEGER NOT NULL DEFAULT 1;
CREATE INDEX workflow_by_project ON workflow(project_id);
