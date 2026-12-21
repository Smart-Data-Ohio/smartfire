CREATE TABLE direct_agent_requests (
  id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
  agent_id INTEGER NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  created_at datetime(6) NOT NULL,
  UNIQUE (room_id, agent_id)
);
CREATE INDEX index_direct_agent_requests_on_agent_id ON direct_agent_requests (agent_id);

CREATE TABLE direct_agent_approvals (
  request_id INTEGER NOT NULL REFERENCES direct_agent_requests(id) ON DELETE CASCADE,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at datetime(6) NOT NULL,
  PRIMARY KEY (request_id, user_id)
);

-- Consent covers one exact group. Even leaving and rejoining requires a fresh request.
CREATE TRIGGER direct_agent_member_added AFTER INSERT ON memberships
BEGIN
  DELETE FROM direct_agent_requests WHERE room_id = NEW.room_id;
END;
CREATE TRIGGER direct_agent_member_removed AFTER DELETE ON memberships
BEGIN
  DELETE FROM direct_agent_requests WHERE room_id = OLD.room_id;
END;
CREATE TRIGGER direct_agent_member_changed AFTER UPDATE OF room_id, user_id ON memberships
WHEN NEW.room_id != OLD.room_id OR NEW.user_id != OLD.user_id
BEGIN
  DELETE FROM direct_agent_requests WHERE room_id IN (OLD.room_id, NEW.room_id);
END;
CREATE TRIGGER direct_agent_identity_changed AFTER UPDATE OF owner_id, user_id, kind ON agents
WHEN NEW.owner_id IS NOT OLD.owner_id OR NEW.user_id != OLD.user_id OR NEW.kind != OLD.kind
BEGIN
  DELETE FROM direct_agent_requests WHERE agent_id = OLD.id;
END;
