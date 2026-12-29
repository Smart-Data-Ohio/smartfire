CREATE TABLE IF NOT EXISTS "user_summary_preferences" (
    "user_id" integer PRIMARY KEY NOT NULL REFERENCES "users" ("id") ON DELETE CASCADE,
    "summary_agent_id" integer REFERENCES "agents" ("id") ON DELETE SET NULL,
    "summary_prompt" text NOT NULL DEFAULT '',
    "updated_at" text NOT NULL
);

CREATE TABLE IF NOT EXISTS "summary_requests" (
    "id" integer PRIMARY KEY AUTOINCREMENT NOT NULL,
    "room_id" integer NOT NULL REFERENCES "rooms" ("id") ON DELETE CASCADE,
    "thread_id" integer NOT NULL REFERENCES "channel_threads" ("id") ON DELETE CASCADE,
    "requester_id" integer NOT NULL REFERENCES "users" ("id") ON DELETE CASCADE,
    "agent_id" integer NOT NULL REFERENCES "agents" ("id") ON DELETE CASCADE,
    "scope" text NOT NULL CHECK ("scope" IN ('thread', 'block', 'spin_off_draft')),
    "scope_key" text NOT NULL,
    "through_message_id" integer,
    "source_ids_json" text NOT NULL,
    "source_fingerprint" text NOT NULL,
    "cache_key" text NOT NULL,
    "instructions" text NOT NULL DEFAULT '',
    "idempotency_key" text,
    "request_fingerprint" text,
    "status" text NOT NULL CHECK ("status" IN ('pending', 'ready', 'failed', 'cancelled', 'expired', 'invalidated')),
    "body" text,
    "error_message" text,
    "model_label" text,
    "dm_room_id" integer REFERENCES "rooms" ("id") ON DELETE SET NULL,
    "dm_message_id" integer REFERENCES "messages" ("id") ON DELETE SET NULL,
    "expires_at" text NOT NULL,
    "created_at" text NOT NULL,
    "updated_at" text NOT NULL,
    "completed_at" text
);
CREATE UNIQUE INDEX IF NOT EXISTS "index_summary_requests_on_requester_idempotency"
    ON "summary_requests" ("requester_id", "idempotency_key")
    WHERE "idempotency_key" IS NOT NULL;
CREATE INDEX IF NOT EXISTS "index_summary_requests_on_thread_scope"
    ON "summary_requests" ("thread_id", "scope_key", "id" DESC);
CREATE INDEX IF NOT EXISTS "index_summary_requests_on_cache_key_status"
    ON "summary_requests" ("cache_key", "status");
CREATE INDEX IF NOT EXISTS "index_summary_requests_on_requester_status"
    ON "summary_requests" ("requester_id", "status");
CREATE INDEX IF NOT EXISTS "index_summary_requests_on_dm_message_id"
    ON "summary_requests" ("dm_message_id")
    WHERE "dm_message_id" IS NOT NULL;

CREATE TABLE IF NOT EXISTS "thread_spin_offs" (
    "id" integer PRIMARY KEY AUTOINCREMENT NOT NULL,
    "source_room_id" integer NOT NULL REFERENCES "rooms" ("id") ON DELETE CASCADE,
    "source_thread_id" integer REFERENCES "channel_threads" ("id") ON DELETE SET NULL,
    "source_message_id" integer NOT NULL REFERENCES "messages" ("id") ON DELETE CASCADE,
    "child_room_id" integer NOT NULL REFERENCES "rooms" ("id") ON DELETE CASCADE,
    "child_message_id" integer NOT NULL UNIQUE REFERENCES "messages" ("id") ON DELETE CASCADE,
    "child_thread_id" integer REFERENCES "channel_threads" ("id") ON DELETE SET NULL,
    "creator_id" integer NOT NULL REFERENCES "users" ("id") ON DELETE CASCADE,
    "title" text NOT NULL,
    "title_renamed" integer NOT NULL DEFAULT 0,
    "draft_request_id" integer REFERENCES "summary_requests" ("id") ON DELETE SET NULL,
    "post_draft_brief" integer NOT NULL DEFAULT 0,
    "created_at" text NOT NULL,
    "updated_at" text NOT NULL
);
CREATE INDEX IF NOT EXISTS "index_thread_spin_offs_on_source_message_id"
    ON "thread_spin_offs" ("source_message_id");
CREATE INDEX IF NOT EXISTS "index_thread_spin_offs_on_source_thread_id"
    ON "thread_spin_offs" ("source_thread_id");
CREATE INDEX IF NOT EXISTS "index_thread_spin_offs_on_draft_request_id"
    ON "thread_spin_offs" ("draft_request_id");
