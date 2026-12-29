ALTER TABLE rooms ADD COLUMN posting_mode varchar NOT NULL DEFAULT 'normal'
  CHECK (posting_mode IN ('normal', 'human_only', 'agent_only', 'admin_only'));

-- Agents participating in a 1:1 direct message between two people. The room's member set and
-- direct_member_key stay the two people's. A removed row is kept: it also ends the owner-DM access
-- the agent would otherwise have there.
CREATE TABLE direct_room_agents (
  room_id integer NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
  agent_id integer NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  added_by_id integer NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at datetime(6) NOT NULL,
  removed_at datetime(6),
  PRIMARY KEY (room_id, agent_id)
);
CREATE INDEX index_direct_room_agents_on_agent_id ON direct_room_agents (agent_id);

-- Allow the @agents, @humans and @myagents kinds. SQLite can't alter a CHECK, so rebuild.
CREATE TABLE new_message_group_mentions (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('channel', 'here', 'everyone', 'agents', 'humans', 'myagents')),
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  added_by_edit boolean NOT NULL DEFAULT 0,
  PRIMARY KEY (message_id, kind, user_id)
);
INSERT INTO new_message_group_mentions (message_id, kind, user_id, added_by_edit)
  SELECT message_id, kind, user_id, added_by_edit FROM message_group_mentions;
DROP TABLE message_group_mentions;
ALTER TABLE new_message_group_mentions RENAME TO message_group_mentions;
CREATE INDEX index_message_group_mentions_on_user_id ON message_group_mentions(user_id);
