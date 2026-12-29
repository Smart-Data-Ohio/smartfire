ALTER TABLE users ADD COLUMN agent_ping_trust_mode TEXT NOT NULL DEFAULT 'inherit'
  CHECK (agent_ping_trust_mode IN ('inherit', 'everyone', 'trusted'));

CREATE TABLE user_agent_ping_trust (
  owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  trusted_user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at DATETIME NOT NULL,
  PRIMARY KEY (owner_id, trusted_user_id),
  CHECK (owner_id <> trusted_user_id)
);

ALTER TABLE agents ADD COLUMN listen_to_everyone INTEGER NOT NULL DEFAULT 0;
ALTER TABLE agents ADD COLUMN last_poll_at DATETIME DEFAULT NULL;
ALTER TABLE agents ADD COLUMN presence_listens_json TEXT DEFAULT NULL;
ALTER TABLE agents ADD COLUMN presence_cursor INTEGER DEFAULT NULL;
ALTER TABLE agents ADD COLUMN presence_cursor_since DATETIME DEFAULT NULL;
ALTER TABLE agents ADD COLUMN presence_waiting INTEGER DEFAULT NULL;
ALTER TABLE agents ADD COLUMN presence_waiting_since DATETIME DEFAULT NULL;
ALTER TABLE agents ADD COLUMN runtime_json TEXT DEFAULT NULL;

CREATE TABLE agent_invites (
  id INTEGER PRIMARY KEY,
  owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  code_digest TEXT NOT NULL UNIQUE,
  label TEXT,
  wake_policy TEXT NOT NULL DEFAULT 'anyone',
  listen_to_everyone INTEGER NOT NULL DEFAULT 0,
  default_room_ids_json TEXT NOT NULL DEFAULT '[]',
  default_capabilities_json TEXT NOT NULL DEFAULT '[]',
  max_uses INTEGER,
  uses_count INTEGER NOT NULL DEFAULT 0,
  expires_at DATETIME,
  revoked_at DATETIME,
  created_at DATETIME NOT NULL,
  updated_at DATETIME NOT NULL
);

CREATE TABLE agent_invite_redemptions (
  invite_id INTEGER NOT NULL REFERENCES agent_invites(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  PRIMARY KEY (invite_id, agent_id)
);
