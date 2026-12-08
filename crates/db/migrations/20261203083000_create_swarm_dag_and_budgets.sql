-- PR2: DAG dependencies (bounded cycle check, Done-only satisfaction) + Delegation budgets (full hop conservation)

CREATE TABLE swarm_dependencies (
  board_id INTEGER NOT NULL,
  task_id INTEGER NOT NULL,
  requires_id INTEGER NOT NULL,
  added_by_user_id INTEGER NOT NULL,
  created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
  PRIMARY KEY (board_id, task_id, requires_id),
  FOREIGN KEY (board_id, task_id) REFERENCES swarm_tasks(board_id, thread_id) ON DELETE RESTRICT,
  FOREIGN KEY (board_id, requires_id) REFERENCES swarm_tasks(board_id, thread_id) ON DELETE RESTRICT,
  CHECK (task_id <> requires_id)
) STRICT;
CREATE INDEX index_swarm_dependencies_reverse ON swarm_dependencies(board_id, requires_id, task_id);

-- Fix 3: Bounded O(min(V, 512)) recursive cycle check (UNION deduplicates node_id cleanly across diamonds,
-- LIMIT 513 caps total visited nodes even against raw SQL, and Rust preflight returns the exact cycle path).
CREATE TRIGGER swarm_dependencies_guard
BEFORE INSERT ON swarm_dependencies
WHEN
  (SELECT count(*) FROM swarm_dependencies WHERE board_id = NEW.board_id AND task_id = NEW.task_id) >= 64
  OR (SELECT count(*) FROM swarm_dependencies WHERE board_id = NEW.board_id AND requires_id = NEW.requires_id) >= 128
  OR EXISTS (
    SELECT 1 FROM swarm_tasks
    WHERE board_id = NEW.board_id AND thread_id IN (NEW.task_id, NEW.requires_id) AND retired_ms IS NOT NULL
  )
  OR (
    WITH RECURSIVE walk(node_id) AS (
      SELECT NEW.requires_id
      UNION
      SELECT d.requires_id
      FROM walk w
      JOIN swarm_dependencies d ON d.board_id = NEW.board_id AND d.task_id = w.node_id
      LIMIT 513
    )
    SELECT (SELECT count(*) FROM walk) > 512
        OR EXISTS (SELECT 1 FROM walk WHERE node_id = NEW.task_id)
  )
BEGIN
  SELECT RAISE(ABORT, 'Dependency rejected: cycle, traversal bound, degree cap, or retired task');
END;

CREATE TABLE swarm_budgets (
  task_id INTEGER NOT NULL,
  attempt INTEGER NOT NULL CHECK (attempt >= 1),
  tokens INTEGER CHECK (tokens IS NULL OR tokens >= 0),
  wall_secs INTEGER NOT NULL CHECK (wall_secs > 0),
  messages INTEGER NOT NULL CHECK (messages >= 0),
  hops INTEGER NOT NULL CHECK (hops >= 0),
  tokens_left INTEGER CHECK (tokens_left IS NULL OR tokens_left >= 0),
  wall_secs_left INTEGER NOT NULL CHECK (wall_secs_left >= 0),
  messages_left INTEGER NOT NULL CHECK (messages_left >= 0),
  hops_left INTEGER NOT NULL CHECK (hops_left >= 0),
  token_meter TEXT NOT NULL CHECK (token_meter IN ('runner_attested', 'unmetered')),
  PRIMARY KEY (task_id, attempt),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT,
  CHECK ((tokens IS NULL) = (tokens_left IS NULL)),
  CHECK (tokens IS NULL OR tokens_left <= tokens),
  CHECK (wall_secs_left <= wall_secs),
  CHECK (messages_left <= messages),
  CHECK (hops_left <= hops)
) STRICT;

CREATE VIEW swarm_dependency_states AS
SELECT d.board_id, d.task_id, d.requires_id, t.phase, r.kind AS report_kind,
       (t.retired_ms IS NULL AND t.phase = 'closed' AND r.kind IS 'done') AS satisfied
FROM swarm_dependencies d
JOIN swarm_tasks t ON t.thread_id = d.requires_id
LEFT JOIN swarm_reports r ON r.id = t.current_report_id;

CREATE INDEX index_swarm_tasks_children ON swarm_tasks(board_id, parent_id, thread_id)
WHERE parent_id IS NOT NULL AND retired_ms IS NULL;

CREATE TABLE swarm_budget_entries (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER NOT NULL,
  attempt INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('initial','carve_out','carve_in','usage','reopen')),
  child_task_id INTEGER,
  actor_user_id INTEGER,
  actor_agent_id INTEGER,
  tokens_delta INTEGER,
  wall_secs_delta INTEGER NOT NULL,
  messages_delta INTEGER NOT NULL,
  hops_delta INTEGER NOT NULL,
  detail TEXT NOT NULL CHECK (json_valid(detail) AND json_type(detail) = 'object'),
  at_ms INTEGER NOT NULL CHECK (at_ms >= 0),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT
) STRICT;

CREATE INDEX index_swarm_budget_entries_attempt ON swarm_budget_entries(task_id, attempt, id);

CREATE TRIGGER swarm_budget_entries_no_update BEFORE UPDATE ON swarm_budget_entries
BEGIN SELECT RAISE(ABORT, 'swarm_budget_entries is append-only'); END;

CREATE TRIGGER swarm_budget_entries_no_delete BEFORE DELETE ON swarm_budget_entries
BEGIN SELECT RAISE(ABORT, 'swarm_budget_entries is append-only'); END;

CREATE TABLE swarm_output_counters (
  task_id INTEGER NOT NULL,
  attempt INTEGER NOT NULL,
  talk_count INTEGER NOT NULL DEFAULT 0 CHECK (talk_count >= 0),
  output_count INTEGER NOT NULL DEFAULT 0 CHECK (output_count >= 0),
  talk_limit INTEGER NOT NULL DEFAULT 6 CHECK (talk_limit >= 0),
  held_ms INTEGER CHECK (held_ms IS NULL OR held_ms >= 0),
  cleared_by_user_id INTEGER,
  cleared_ms INTEGER CHECK (cleared_ms IS NULL OR cleared_ms >= 0),
  PRIMARY KEY (task_id, attempt),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT
) STRICT;
