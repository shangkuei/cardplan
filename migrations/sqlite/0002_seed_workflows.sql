-- The two built-in workflows. Must match cardplan_core::workflow::Workflow::builtins().

INSERT INTO workflow (id, name) VALUES (1, 'merge'), (2, 'deferrable');

INSERT INTO workflow_state (workflow_id, key, label, class, ord, is_initial) VALUES
  (1, 'todo',     '還沒開', 'open',   1, 1),
  (1, 'doing',    '進行中', 'active', 2, 0),
  (1, 'review',   '審查中', 'active', 3, 0),
  (1, 'merged',   '已合併', 'done',   4, 0),
  (2, 'todo',     '還沒開', 'open',   1, 1),
  (2, 'doing',    '進行中', 'active', 2, 0),
  (2, 'review',   '審查中', 'active', 3, 0),
  (2, 'done',     '完成',   'done',   4, 0),
  (2, 'deferred', '延後',   'parked', 5, 0);

INSERT INTO workflow_transition (workflow_id, from_key, to_key, session_ok) VALUES
  (1, 'todo',     'doing',    1),
  (1, 'doing',    'review',   1),
  (1, 'review',   'doing',    1),
  (1, 'review',   'merged',   1),
  (2, 'todo',     'doing',    1),
  (2, 'doing',    'review',   1),
  (2, 'review',   'doing',    1),
  (2, 'review',   'done',     1),
  (2, 'todo',     'deferred', 1),
  (2, 'deferred', 'todo',     1);
