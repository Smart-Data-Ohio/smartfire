-- `destination` says where an answer goes even after the row it named is gone: the foreign keys
-- become NULL then, and a lost thread or room must not read as the agent's DM.
CREATE TABLE task_items (
  id INTEGER PRIMARY KEY,
  owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  stable_key TEXT NOT NULL,
  title TEXT NOT NULL,
  description TEXT,
  blocks_json TEXT NOT NULL DEFAULT '[]',
  sources_json TEXT NOT NULL DEFAULT '[]',
  destination TEXT NOT NULL DEFAULT 'dm' CHECK (destination IN ('dm', 'room', 'thread')),
  room_id INTEGER REFERENCES rooms(id) ON DELETE SET NULL,
  anchor_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  -- Keep a deleted thread distinct from a root that never had one.
  anchor_thread_id INTEGER,
  options_json TEXT NOT NULL DEFAULT '[]',
  multiple INTEGER NOT NULL DEFAULT 0,
  state TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed')),
  closure_reason TEXT CHECK (closure_reason IN ('answered', 'done', 'dismissed')),
  answer_option_ids_json TEXT,
  answer_body TEXT,
  answer_message_id INTEGER REFERENCES messages(id) ON DELETE SET NULL,
  version INTEGER NOT NULL DEFAULT 1,
  rank INTEGER NOT NULL,
  unread INTEGER NOT NULL DEFAULT 1,
  content_fingerprint TEXT NOT NULL,
  closed_at DATETIME,
  created_at DATETIME NOT NULL,
  updated_at DATETIME NOT NULL,
  UNIQUE (owner_id, agent_id, stable_key)
);
CREATE INDEX index_task_items_on_owner_state_rank ON task_items (owner_id, state, rank);
CREATE INDEX index_task_items_on_owner_unread ON task_items (owner_id, unread);
CREATE INDEX index_task_items_on_agent ON task_items (agent_id, state);
CREATE INDEX index_task_items_on_room ON task_items (room_id);
CREATE INDEX index_task_items_on_anchor_message ON task_items (anchor_message_id);
CREATE INDEX index_task_items_on_anchor_thread ON task_items (anchor_thread_id);
CREATE INDEX index_task_items_on_answer_message ON task_items (answer_message_id);

CREATE TABLE task_sources (
  task_item_id INTEGER NOT NULL REFERENCES task_items(id) ON DELETE CASCADE,
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  position INTEGER NOT NULL,
  PRIMARY KEY (task_item_id, message_id)
);
CREATE INDEX index_task_sources_on_message ON task_sources (message_id);

CREATE TABLE task_orders (
  owner_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  version INTEGER NOT NULL DEFAULT 1,
  updated_at DATETIME NOT NULL
);

CREATE TABLE task_receipts (
  owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL,
  task_item_id INTEGER NOT NULL REFERENCES task_items(id) ON DELETE CASCADE,
  action TEXT NOT NULL,
  payload_fingerprint TEXT NOT NULL,
  response_json TEXT NOT NULL,
  created_at DATETIME NOT NULL,
  PRIMARY KEY (owner_id, idempotency_key)
);
CREATE INDEX index_task_receipts_on_task_item ON task_receipts (task_item_id);

CREATE TABLE task_notices (
  id INTEGER PRIMARY KEY,
  owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  summary_json TEXT NOT NULL,
  deliver_after DATETIME NOT NULL,
  delivered_at DATETIME,
  created_at DATETIME NOT NULL,
  updated_at DATETIME NOT NULL
);
CREATE INDEX index_task_notices_on_agent ON task_notices (agent_id);
CREATE UNIQUE INDEX index_task_notices_pending ON task_notices (owner_id, agent_id)
  WHERE delivered_at IS NULL;
