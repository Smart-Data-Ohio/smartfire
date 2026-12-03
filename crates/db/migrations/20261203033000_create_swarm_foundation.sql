-- PR1: Enrolled boards, tasks, attempts, fenced leases, immutable exact-version items,
-- redactable payloads, exposures, epochs, reports, task events, receipts, review approvals.

CREATE TABLE swarm_boards (
  room_id INTEGER PRIMARY KEY,
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
  enabled_at_ms INTEGER NOT NULL CHECK (enabled_at_ms >= 0),
  policy_version INTEGER NOT NULL DEFAULT 1 CHECK (policy_version >= 1)
) STRICT;

CREATE TABLE swarm_board_agents (
  board_id INTEGER NOT NULL REFERENCES swarm_boards(room_id) ON DELETE RESTRICT,
  agent_id INTEGER NOT NULL,
  enrolled_by_user_id INTEGER NOT NULL,
  enrolled_ms INTEGER NOT NULL CHECK (enrolled_ms >= 0),
  revoked_ms INTEGER CHECK (revoked_ms IS NULL OR revoked_ms >= enrolled_ms),
  auth_generation INTEGER NOT NULL DEFAULT 1 CHECK (auth_generation >= 1),
  PRIMARY KEY (board_id, agent_id)
) STRICT;
CREATE INDEX index_swarm_board_agents_active
  ON swarm_board_agents(agent_id, board_id) WHERE revoked_ms IS NULL;

-- Fix 6: Enforce workspace-only enrollment even though personal_agent_grant triggers only guard agent_grants.
CREATE TRIGGER swarm_board_agents_workspace_insert
BEFORE INSERT ON swarm_board_agents
WHEN NEW.revoked_ms IS NULL AND NOT EXISTS (
  SELECT 1 FROM agents a JOIN users u ON u.id = a.user_id
  WHERE a.id = NEW.agent_id AND a.kind = 'workspace' AND a.suspended_at IS NULL AND u.status = 0
)
BEGIN SELECT RAISE(ABORT, 'Only active workspace agents can enroll in a swarm board'); END;

CREATE TRIGGER swarm_board_agents_workspace_update
BEFORE UPDATE OF agent_id, revoked_ms ON swarm_board_agents
WHEN NEW.revoked_ms IS NULL AND NOT EXISTS (
  SELECT 1 FROM agents a JOIN users u ON u.id = a.user_id
  WHERE a.id = NEW.agent_id AND a.kind = 'workspace' AND a.suspended_at IS NULL AND u.status = 0
)
BEGIN SELECT RAISE(ABORT, 'Only active workspace agents can re-enroll in a swarm board'); END;

CREATE TRIGGER agents_personal_block_enrolled
BEFORE UPDATE OF kind ON agents
WHEN NEW.kind = 'personal' AND EXISTS (
  SELECT 1 FROM swarm_board_agents WHERE agent_id = NEW.id AND revoked_ms IS NULL
)
BEGIN SELECT RAISE(ABORT, 'Revoke swarm board enrollment before converting agent to personal'); END;

CREATE TABLE swarm_agent_epochs (
  agent_id INTEGER NOT NULL,
  epoch INTEGER NOT NULL CHECK (epoch >= 1),
  opened_ms INTEGER NOT NULL CHECK (opened_ms >= 0),
  sealed_ms INTEGER CHECK (sealed_ms IS NULL OR sealed_ms >= opened_ms),
  family TEXT CHECK (family IS NULL OR (length(family) BETWEEN 1 AND 64 AND family = lower(family))),
  runner_id TEXT,
  coverage TEXT NOT NULL CHECK (coverage IN ('unknown', 'managed', 'isolated')),
  inherits_epoch INTEGER,
  inherits_seq INTEGER,
  last_seq INTEGER NOT NULL DEFAULT 0 CHECK (last_seq >= 0),
  PRIMARY KEY (agent_id, epoch),
  FOREIGN KEY (agent_id, inherits_epoch) REFERENCES swarm_agent_epochs(agent_id, epoch) ON DELETE RESTRICT,
  CHECK ((inherits_epoch IS NULL) = (inherits_seq IS NULL)),
  CHECK (inherits_epoch IS NULL OR inherits_epoch < epoch),
  CHECK (inherits_seq IS NULL OR inherits_seq >= 0)
) STRICT;
CREATE UNIQUE INDEX index_swarm_agent_epochs_active
  ON swarm_agent_epochs(agent_id) WHERE sealed_ms IS NULL;

CREATE TABLE swarm_items (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  room_id INTEGER NOT NULL,
  thread_id INTEGER,
  task_id INTEGER,
  attempt INTEGER CHECK (attempt IS NULL OR attempt >= 1),
  kind TEXT NOT NULL CHECK (kind IN (
    'request','inform','propose','decide','report','message',
    'board_revision','artifact','verification_packet','system'
  )),
  origin TEXT NOT NULL CHECK (origin IN ('managed','legacy','human','system')),
  source_kind TEXT NOT NULL CHECK (source_kind IN ('message','thread','attachment','act','brief','event')),
  source_id TEXT NOT NULL CHECK (length(source_id) > 0),
  -- Fix 4: Monotonic source_revision prevents A -> B -> A edit collisions; content_digest stays for byte verification.
  source_revision INTEGER NOT NULL CHECK (source_revision >= 1),
  content_digest BLOB NOT NULL CHECK (length(content_digest) = 32),
  created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
  stakes TEXT NOT NULL DEFAULT 'normal' CHECK (stakes IN ('low','normal','high')),
  author_user_id INTEGER,
  agent_id INTEGER,
  epoch INTEGER,
  through_seq INTEGER CHECK (through_seq IS NULL OR through_seq >= 0),
  family TEXT,
  codec INTEGER NOT NULL DEFAULT 1 CHECK (codec >= 1),
  UNIQUE (source_kind, source_id, source_revision),
  FOREIGN KEY (agent_id, epoch) REFERENCES swarm_agent_epochs(agent_id, epoch) ON DELETE RESTRICT,
  CHECK ((agent_id IS NULL) = (epoch IS NULL) AND (epoch IS NULL) = (through_seq IS NULL)),
  CHECK ((task_id IS NULL) = (attempt IS NULL)),
  CHECK (origin <> 'managed' OR agent_id IS NOT NULL)
) STRICT;
CREATE INDEX index_swarm_items_room ON swarm_items(room_id, id);
CREATE INDEX index_swarm_items_thread ON swarm_items(thread_id, id) WHERE thread_id IS NOT NULL;
CREATE INDEX index_swarm_items_agent_epoch ON swarm_items(agent_id, epoch, id) WHERE agent_id IS NOT NULL;

CREATE TABLE swarm_item_payloads (
  item_id INTEGER PRIMARY KEY REFERENCES swarm_items(id) ON DELETE RESTRICT,
  body TEXT,
  storage_key TEXT,
  redacted_ms INTEGER CHECK (redacted_ms IS NULL OR redacted_ms >= 0),
  CHECK (
    (redacted_ms IS NULL AND ((body IS NOT NULL) <> (storage_key IS NOT NULL)))
    OR (redacted_ms IS NOT NULL AND body IS NULL AND storage_key IS NULL)
  )
) STRICT;

CREATE TABLE swarm_item_links (
  item_id INTEGER NOT NULL REFERENCES swarm_items(id) ON DELETE RESTRICT,
  source_item_id INTEGER NOT NULL REFERENCES swarm_items(id) ON DELETE RESTRICT,
  kind TEXT NOT NULL CHECK (kind IN ('reply','forward','citation','artifact','brief_source')),
  PRIMARY KEY (item_id, source_item_id, kind),
  CHECK (source_item_id < item_id)
) STRICT;
CREATE INDEX index_swarm_item_links_source ON swarm_item_links(source_item_id, item_id);

CREATE TABLE agent_exposures (
  agent_id INTEGER NOT NULL,
  epoch INTEGER NOT NULL CHECK (epoch >= 1),
  seq INTEGER NOT NULL CHECK (seq >= 1),
  source_kind TEXT NOT NULL CHECK (source_kind IN ('read','poll','sse','webhook','claim','verify','artifact')),
  source_id INTEGER NOT NULL REFERENCES swarm_items(id) ON DELETE RESTRICT,
  occurrence BLOB NOT NULL CHECK (length(occurrence) BETWEEN 1 AND 64),
  admitted_ms INTEGER NOT NULL CHECK (admitted_ms >= 0),
  PRIMARY KEY (agent_id, epoch, seq),
  UNIQUE (agent_id, epoch, source_kind, occurrence, source_id),
  FOREIGN KEY (agent_id, epoch) REFERENCES swarm_agent_epochs(agent_id, epoch) ON DELETE RESTRICT
) STRICT;
CREATE INDEX index_agent_exposures_source
  ON agent_exposures(source_id, admitted_ms, agent_id, epoch, seq);

CREATE TRIGGER swarm_exposure_insert_seq
BEFORE INSERT ON agent_exposures
WHEN NOT EXISTS (
  SELECT 1 FROM swarm_agent_epochs
  WHERE agent_id = NEW.agent_id AND epoch = NEW.epoch
    AND sealed_ms IS NULL AND last_seq + 1 = NEW.seq
)
BEGIN SELECT RAISE(ABORT, 'Exposure seq must equal active epoch last_seq + 1'); END;

CREATE TRIGGER swarm_exposure_after_insert
AFTER INSERT ON agent_exposures
BEGIN
  UPDATE swarm_agent_epochs SET last_seq = NEW.seq
  WHERE agent_id = NEW.agent_id AND epoch = NEW.epoch;
END;

CREATE TRIGGER agent_exposures_no_update BEFORE UPDATE ON agent_exposures
BEGIN SELECT RAISE(ABORT, 'agent_exposures is append-only'); END;
CREATE TRIGGER agent_exposures_no_delete BEFORE DELETE ON agent_exposures
BEGIN SELECT RAISE(ABORT, 'agent_exposures is append-only'); END;

CREATE TRIGGER swarm_items_no_update BEFORE UPDATE ON swarm_items
BEGIN SELECT RAISE(ABORT, 'swarm_items is append-only'); END;
CREATE TRIGGER swarm_items_no_delete BEFORE DELETE ON swarm_items
BEGIN SELECT RAISE(ABORT, 'swarm_items is append-only'); END;

CREATE TRIGGER swarm_item_payloads_one_way_redact
BEFORE UPDATE ON swarm_item_payloads
WHEN NEW.item_id <> OLD.item_id OR OLD.redacted_ms IS NOT NULL OR NEW.redacted_ms IS NULL
  OR NEW.body IS NOT NULL OR NEW.storage_key IS NOT NULL
BEGIN SELECT RAISE(ABORT, 'swarm_item_payloads only allows one-way redaction'); END;
CREATE TRIGGER swarm_item_payloads_no_delete BEFORE DELETE ON swarm_item_payloads
BEGIN SELECT RAISE(ABORT, 'swarm_item_payloads cannot be deleted; redact instead'); END;

-- Keep the current attempt deadline indexed without indexing historical attempts.
CREATE TABLE swarm_tasks (
  thread_id INTEGER PRIMARY KEY,
  board_id INTEGER NOT NULL REFERENCES swarm_boards(room_id) ON DELETE RESTRICT,
  parent_id INTEGER,
  request_item_id INTEGER NOT NULL UNIQUE REFERENCES swarm_items(id) ON DELETE RESTRICT,
  attempt INTEGER NOT NULL DEFAULT 1 CHECK (attempt >= 1),
  current_deadline_ms INTEGER NOT NULL,
  phase TEXT NOT NULL DEFAULT 'open' CHECK (phase IN ('open','verifying','review','closed','expired')),
  stakes TEXT NOT NULL DEFAULT 'normal' CHECK (stakes IN ('low','normal','high')),
  pool INTEGER NOT NULL DEFAULT 1 CHECK (pool IN (0, 1)),
  hold_reason TEXT,
  started_ms INTEGER CHECK (started_ms IS NULL OR started_ms >= 0),
  retired_ms INTEGER CHECK (retired_ms IS NULL OR retired_ms >= 0),
  revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
  current_report_id INTEGER,
  active_approval_id INTEGER UNIQUE,
  UNIQUE (board_id, thread_id),
  FOREIGN KEY (board_id, parent_id) REFERENCES swarm_tasks(board_id, thread_id) ON DELETE RESTRICT,
  FOREIGN KEY (thread_id, attempt, current_deadline_ms) REFERENCES swarm_task_attempts(task_id, attempt, deadline_ms) DEFERRABLE INITIALLY DEFERRED,
  FOREIGN KEY (thread_id, attempt, current_report_id) REFERENCES swarm_reports(task_id, attempt, id) DEFERRABLE INITIALLY DEFERRED,
  CHECK (parent_id IS NULL OR parent_id <> thread_id),
  CHECK (hold_reason IS NULL OR phase = 'open'),
  CHECK ((phase IN ('verifying','review','closed')) = (current_report_id IS NOT NULL))
) STRICT;
CREATE INDEX index_swarm_tasks_open
  ON swarm_tasks(board_id, thread_id) WHERE phase = 'open' AND hold_reason IS NULL AND retired_ms IS NULL;

CREATE INDEX index_swarm_tasks_deadline
  ON swarm_tasks(current_deadline_ms, thread_id) WHERE phase = 'open' AND retired_ms IS NULL;

CREATE TABLE swarm_task_attempts (
  task_id INTEGER NOT NULL REFERENCES swarm_tasks(thread_id) ON DELETE RESTRICT,
  attempt INTEGER NOT NULL CHECK (attempt >= 1),
  opened_ms INTEGER NOT NULL CHECK (opened_ms >= 0),
  deadline_ms INTEGER NOT NULL CHECK (deadline_ms > opened_ms),
  request_item_id INTEGER NOT NULL REFERENCES swarm_items(id) ON DELETE RESTRICT,
  opened_by_user_id INTEGER,
  reason TEXT NOT NULL CHECK (reason IN ('initial','reopen')),
  PRIMARY KEY (task_id, attempt),
  UNIQUE (task_id, attempt, deadline_ms)
) STRICT;

CREATE TABLE swarm_leases (
  task_id INTEGER NOT NULL,
  generation INTEGER NOT NULL CHECK (generation >= 1),
  attempt INTEGER NOT NULL CHECK (attempt >= 1),
  agent_id INTEGER NOT NULL,
  epoch INTEGER NOT NULL CHECK (epoch >= 1),
  enrollment_generation INTEGER NOT NULL CHECK (enrollment_generation >= 1),
  runner_id TEXT,
  key_id INTEGER NOT NULL CHECK (key_id >= 1),
  started_ms INTEGER NOT NULL CHECK (started_ms >= 0),
  until_ms INTEGER NOT NULL CHECK (until_ms > started_ms),
  ended_ms INTEGER CHECK (ended_ms IS NULL OR ended_ms >= started_ms),
  end_reason TEXT CHECK (end_reason IN ('release','expired','reported','authority_lost','retired')),
  PRIMARY KEY (task_id, generation),
  -- Fix 1: Unique (task_id, attempt, generation) so swarm_reports composite FK binds attempt + generation together!
  UNIQUE (task_id, attempt, generation),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT,
  FOREIGN KEY (agent_id, epoch) REFERENCES swarm_agent_epochs(agent_id, epoch) ON DELETE RESTRICT,
  CHECK ((ended_ms IS NULL) = (end_reason IS NULL))
) STRICT;
CREATE UNIQUE INDEX index_swarm_leases_live ON swarm_leases(task_id) WHERE ended_ms IS NULL;
CREATE INDEX index_swarm_leases_expiry ON swarm_leases(until_ms, task_id) WHERE ended_ms IS NULL;

CREATE TABLE swarm_reports (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER NOT NULL,
  attempt INTEGER NOT NULL CHECK (attempt >= 1),
  item_id INTEGER NOT NULL UNIQUE REFERENCES swarm_items(id) ON DELETE RESTRICT,
  generation INTEGER CHECK (generation IS NULL OR generation >= 1),
  kind TEXT NOT NULL CHECK (kind IN ('done','partial','infeasible','failed','blocked')),
  evidence TEXT CHECK (evidence IS NULL OR (json_valid(evidence) AND json_type(evidence) = 'object')),
  submitted_ms INTEGER NOT NULL CHECK (submitted_ms >= 0),
  UNIQUE (task_id, attempt, id),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT,
  -- Fix 1: Composite FK proves a report for attempt N can ONLY reference a lease generation from attempt N!
  FOREIGN KEY (task_id, attempt, generation) REFERENCES swarm_leases(task_id, attempt, generation) ON DELETE RESTRICT,
  CHECK (kind NOT IN ('partial','infeasible') OR evidence IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX index_swarm_reports_one_per_lease
  ON swarm_reports(task_id, generation) WHERE generation IS NOT NULL;

CREATE TABLE swarm_task_events (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id INTEGER NOT NULL,
  attempt INTEGER NOT NULL,
  actor_user_id INTEGER,
  actor_agent_id INTEGER,
  kind TEXT NOT NULL CHECK (kind IN (
    'create','claim','renew','release','lease_expire','report','settle',
    'reopen','deadline','edges','hold','reassign','retire'
  )),
  from_phase TEXT CHECK (from_phase IS NULL OR from_phase IN ('open','verifying','review','closed','expired')),
  to_phase TEXT CHECK (to_phase IS NULL OR to_phase IN ('open','verifying','review','closed','expired')),
  item_id INTEGER REFERENCES swarm_items(id) ON DELETE RESTRICT,
  detail TEXT NOT NULL CHECK (json_valid(detail) AND json_type(detail) = 'object'),
  at_ms INTEGER NOT NULL CHECK (at_ms >= 0),
  FOREIGN KEY (task_id, attempt) REFERENCES swarm_task_attempts(task_id, attempt) ON DELETE RESTRICT
) STRICT;

CREATE TABLE swarm_receipts (
  principal_kind TEXT NOT NULL CHECK (principal_kind IN ('user','agent','runner')),
  principal_id TEXT NOT NULL,
  operation TEXT NOT NULL,
  command_key BLOB NOT NULL CHECK (length(command_key) BETWEEN 1 AND 64),
  request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
  room_id INTEGER,
  task_id INTEGER,
  lease_generation INTEGER,
  item_id INTEGER REFERENCES swarm_items(id) ON DELETE RESTRICT,
  response TEXT NOT NULL CHECK (json_valid(response) AND json_type(response) = 'object'),
  created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
  PRIMARY KEY (principal_kind, principal_id, operation, command_key)
) STRICT;

CREATE TABLE swarm_review_approvals (
  approval_id INTEGER PRIMARY KEY,
  report_id INTEGER REFERENCES swarm_reports(id) ON DELETE RESTRICT,
  proposal_item_id INTEGER REFERENCES swarm_items(id) ON DELETE RESTRICT,
  case_id INTEGER,
  created_ms INTEGER NOT NULL CHECK (created_ms >= 0),
  CHECK (
    (report_id IS NOT NULL) + (proposal_item_id IS NOT NULL) + (case_id IS NOT NULL) = 1
  )
) STRICT;

CREATE TRIGGER swarm_reports_no_update BEFORE UPDATE ON swarm_reports
BEGIN SELECT RAISE(ABORT, 'swarm_reports is append-only'); END;
CREATE TRIGGER swarm_reports_no_delete BEFORE DELETE ON swarm_reports
BEGIN SELECT RAISE(ABORT, 'swarm_reports is append-only'); END;

-- Re-establishing access cannot revive any fence issued before access was lost.
CREATE TRIGGER swarm_agent_authority_lost
AFTER UPDATE OF paused_at, suspended_at ON agents
WHEN (OLD.paused_at IS NULL AND NEW.paused_at IS NOT NULL)
  OR (OLD.suspended_at IS NULL AND NEW.suspended_at IS NOT NULL)
BEGIN
  UPDATE swarm_leases
  SET ended_ms=MAX(started_ms,CAST(unixepoch(NEW.updated_at,'subsec')*1000 AS INTEGER)),
    end_reason='authority_lost'
  WHERE agent_id=NEW.id AND ended_ms IS NULL;
END;

CREATE TRIGGER swarm_agent_deleted
BEFORE DELETE ON agents
BEGIN
  UPDATE swarm_leases
  SET ended_ms=MAX(started_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)),
    end_reason='authority_lost'
  WHERE agent_id=OLD.id AND ended_ms IS NULL;
  UPDATE swarm_board_agents
  SET revoked_ms=MAX(enrolled_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)),
    auth_generation=auth_generation+1
  WHERE agent_id=OLD.id AND revoked_ms IS NULL;
END;

CREATE TRIGGER swarm_membership_removed
AFTER DELETE ON memberships
BEGIN
  UPDATE swarm_leases
  SET ended_ms=MAX(started_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)),
    end_reason='authority_lost'
  WHERE ended_ms IS NULL AND agent_id=(SELECT id FROM agents WHERE user_id=OLD.user_id)
    AND task_id IN (SELECT thread_id FROM swarm_tasks WHERE board_id=OLD.room_id);
END;

CREATE TRIGGER swarm_user_authority_lost
AFTER UPDATE OF status ON users
WHEN OLD.status=0 AND NEW.status!=0
BEGIN
  UPDATE swarm_leases
  SET ended_ms=MAX(started_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)),
    end_reason='authority_lost'
  WHERE ended_ms IS NULL AND agent_id IN (SELECT id FROM agents WHERE user_id=NEW.id);
END;
