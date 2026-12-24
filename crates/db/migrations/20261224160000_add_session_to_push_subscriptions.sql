-- The session that last enrolled the subscription. NULL: saved before this column. No foreign key:
-- ending a session must not depend on its subscriptions, and session ids are never reused.
ALTER TABLE push_subscriptions ADD COLUMN session_id INTEGER;
CREATE INDEX index_push_subscriptions_on_session_id ON push_subscriptions (session_id);
