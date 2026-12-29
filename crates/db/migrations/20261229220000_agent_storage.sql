CREATE TABLE IF NOT EXISTS "agent_storage_files" (
    "id" integer PRIMARY KEY AUTOINCREMENT NOT NULL,
    "agent_id" integer NOT NULL REFERENCES "agents" ("id") ON DELETE CASCADE,
    "path" text NOT NULL,
    "storage_key" text NOT NULL UNIQUE,
    "content_type" text NOT NULL,
    "byte_size" integer NOT NULL CHECK ("byte_size" >= 0),
    "sha256" text NOT NULL,
    "created_at" text NOT NULL,
    "updated_at" text NOT NULL,
    UNIQUE ("agent_id", "path")
);
CREATE INDEX IF NOT EXISTS "index_agent_storage_files_on_agent_id_and_updated_at"
    ON "agent_storage_files" ("agent_id", "updated_at" DESC);
