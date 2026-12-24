-- The newest event a replay left out: the ones up to it with no delivery count as settled.
ALTER TABLE mcp_event_subscriptions ADD COLUMN replay_floor_event_id INTEGER NOT NULL DEFAULT 0;
