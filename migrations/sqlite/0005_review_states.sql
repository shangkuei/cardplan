-- A workflow says which of its states are review states.
ALTER TABLE workflow_state ADD COLUMN is_review INTEGER NOT NULL DEFAULT 0
  CHECK (is_review = 0 OR (is_review = 1 AND class = 'active'));
UPDATE workflow_state SET is_review = 1 WHERE key = 'review' AND class = 'active';
