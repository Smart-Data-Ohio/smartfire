ALTER TABLE messages ADD COLUMN group_mentions_enabled boolean;
CREATE TABLE message_group_mentions (
  message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('channel', 'here', 'everyone')),
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  added_by_edit boolean NOT NULL DEFAULT 0,
  PRIMARY KEY (message_id, kind, user_id)
);
CREATE INDEX index_message_group_mentions_on_user_id ON message_group_mentions(user_id);
