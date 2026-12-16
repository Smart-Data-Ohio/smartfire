CREATE TABLE notification_sounds (
  id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 32),
  volume INTEGER NOT NULL DEFAULT 100 CHECK (volume BETWEEN 0 AND 100),
  created_at datetime(6) NOT NULL,
  updated_at datetime(6) NOT NULL
);
CREATE INDEX index_notification_sounds_on_user_id ON notification_sounds (user_id);
