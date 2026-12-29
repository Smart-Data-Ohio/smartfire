DROP TRIGGER personal_agent_grant_insert;
DROP TRIGGER personal_agent_grant_update;
DROP TRIGGER personal_agent_kind_update;

CREATE TABLE new_rooms (
    "id" integer PRIMARY KEY AUTOINCREMENT NOT NULL,
    "created_at" datetime(6) NOT NULL,
    "creator_id" bigint NOT NULL,
    "deleted_at" datetime(6),
    "destroy_enqueued_at" datetime(6),
    "direct_member_key" varchar,
    "icon_name" varchar,
    "inbound_email_token" varchar,
    "name" varchar,
    "pins_changed_at" datetime(6),
    "type" varchar NOT NULL,
    "updated_at" datetime(6) NOT NULL,
    "client_room_id" varchar,
    topic TEXT,
    workspace_category_id INTEGER REFERENCES workspace_categories(id) ON DELETE SET NULL,
    workspace_position INTEGER,
    announcement INTEGER NOT NULL DEFAULT 0,
    voice_bitrate INTEGER,
    voice_user_limit INTEGER
);
INSERT INTO new_rooms (
    id, created_at, creator_id, deleted_at,
    destroy_enqueued_at, direct_member_key, icon_name, inbound_email_token,
    name, pins_changed_at, type, updated_at,
    client_room_id, topic, workspace_category_id, workspace_position,
    announcement, voice_bitrate, voice_user_limit
)
SELECT
    id, created_at, creator_id, deleted_at,
    destroy_enqueued_at, direct_member_key, icon_name, inbound_email_token,
    name, pins_changed_at, CASE WHEN type = 'Rooms::Board' THEN 'Rooms::Closed' ELSE type END, updated_at,
    client_room_id, topic, workspace_category_id, workspace_position,
    announcement, voice_bitrate, voice_user_limit
FROM rooms;
UPDATE sqlite_sequence
SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'rooms'), 0))
WHERE name = 'new_rooms';
DROP TABLE rooms;
ALTER TABLE new_rooms RENAME TO rooms;
CREATE UNIQUE INDEX "index_rooms_on_direct_member_key" ON "rooms" ("direct_member_key") WHERE direct_member_key IS NOT NULL AND deleted_at IS NULL;
CREATE UNIQUE INDEX "index_rooms_on_inbound_email_token" ON "rooms" ("inbound_email_token");
CREATE UNIQUE INDEX "index_rooms_on_creator_id_and_client_room_id" ON "rooms" ("creator_id", "client_room_id") WHERE client_room_id IS NOT NULL;
CREATE INDEX index_rooms_on_workspace_category_id_and_position ON rooms (workspace_category_id, workspace_position);

CREATE TABLE new_channel_threads (
    "id" integer PRIMARY KEY AUTOINCREMENT NOT NULL,
    "auto_archive_after_minutes" integer DEFAULT 4320 NOT NULL,
    "closed_at" datetime(6),
    "created_at" datetime(6) NOT NULL,
    "creator_id" integer NOT NULL,
    "last_activity_at" datetime(6) NOT NULL,
    "locked_at" datetime(6),
    "messages_count" integer DEFAULT 0 NOT NULL,
    "name" varchar NOT NULL,
    "parent_message_id" integer,
    "room_id" integer NOT NULL,
    "updated_at" datetime(6) NOT NULL,
    visibility TEXT NOT NULL DEFAULT 'public',
    CONSTRAINT "fk_rails_f494e709ed" FOREIGN KEY ("creator_id") REFERENCES "users" ("id"),
    CONSTRAINT "fk_rails_bb889ed91c" FOREIGN KEY ("parent_message_id") REFERENCES "messages" ("id") ON DELETE SET NULL,
    CONSTRAINT "fk_rails_f33ab22d2f" FOREIGN KEY ("room_id") REFERENCES "rooms" ("id")
);
INSERT INTO new_channel_threads (
    id, auto_archive_after_minutes, closed_at, created_at,
    creator_id, last_activity_at, locked_at, messages_count,
    name, parent_message_id, room_id, updated_at,
    visibility
)
SELECT
    id, auto_archive_after_minutes, closed_at, created_at,
    creator_id, last_activity_at, locked_at, messages_count,
    name, parent_message_id, room_id, updated_at,
    visibility
FROM channel_threads;
UPDATE sqlite_sequence
SET seq = max(seq, coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'channel_threads'), 0))
WHERE name = 'new_channel_threads';
DROP TABLE channel_threads;
ALTER TABLE new_channel_threads RENAME TO channel_threads;
CREATE INDEX "index_channel_threads_on_creator_id" ON "channel_threads" ("creator_id");
CREATE UNIQUE INDEX "index_channel_threads_on_parent_message_id" ON "channel_threads" ("parent_message_id") WHERE parent_message_id IS NOT NULL;
CREATE INDEX "index_channel_threads_on_room_id_and_closed_at_and_locked_at" ON "channel_threads" ("room_id", "closed_at", "locked_at");
CREATE INDEX "index_channel_threads_on_room_id_and_last_activity_at" ON "channel_threads" ("room_id", "last_activity_at");
CREATE TRIGGER channel_thread_visibility_immutable
BEFORE UPDATE OF visibility ON channel_threads
WHEN NEW.visibility != OLD.visibility
BEGIN
  SELECT RAISE(ABORT, 'Thread visibility cannot change after creation');
END;
CREATE TRIGGER channel_thread_visibility_valid
BEFORE INSERT ON channel_threads
WHEN NEW.visibility NOT IN ('public', 'private')
BEGIN
  SELECT RAISE(ABORT, 'Invalid thread visibility');
END;

DROP TABLE board_sla_nudges;
DROP TABLE board_sla_rules;
DROP TABLE board_stale_digests;
DROP TABLE board_tag_assignments;
DROP TABLE board_tags;
DROP TABLE thread_tags;
DROP TABLE work_handoffs;
DROP TABLE work_thread_events;
DROP TABLE work_thread_links;

ALTER TABLE messages DROP COLUMN board_post_opener;
ALTER TABLE agents DROP COLUMN daily_board_post_cap;
DROP INDEX index_agent_steps_on_channel_thread_id;
ALTER TABLE agent_steps DROP COLUMN channel_thread_id;

CREATE TRIGGER personal_agent_grant_insert
BEFORE INSERT ON agent_grants
WHEN EXISTS (SELECT 1 FROM agents WHERE id=NEW.agent_id AND kind='personal')
 AND (NEW.capability NOT IN ('read_messages','post_messages','react')
      OR NEW.room_id IS NULL OR EXISTS (SELECT 1 FROM rooms WHERE id=NEW.room_id AND type='Rooms::Direct'))
BEGIN SELECT RAISE(ABORT, 'Personal agent grants must name a non-direct room and a chat capability'); END;
CREATE TRIGGER personal_agent_grant_update
BEFORE UPDATE OF agent_id, capability, room_id ON agent_grants
WHEN (NEW.agent_id IS NOT OLD.agent_id OR NEW.capability IS NOT OLD.capability OR NEW.room_id IS NOT OLD.room_id)
 AND EXISTS (SELECT 1 FROM agents WHERE id=NEW.agent_id AND kind='personal')
 AND (NEW.capability NOT IN ('read_messages','post_messages','react')
      OR NEW.room_id IS NULL OR EXISTS (SELECT 1 FROM rooms WHERE id=NEW.room_id AND type='Rooms::Direct'))
BEGIN SELECT RAISE(ABORT, 'Personal agent grants must name a non-direct room and a chat capability'); END;
CREATE TRIGGER personal_agent_kind_update
BEFORE UPDATE OF kind ON agents
WHEN NEW.kind='personal' AND OLD.kind!='personal' AND EXISTS (
 SELECT 1 FROM agent_grants g LEFT JOIN rooms r ON r.id=g.room_id WHERE g.agent_id=NEW.id
 AND (g.capability NOT IN ('read_messages','post_messages','react') OR g.room_id IS NULL OR r.type='Rooms::Direct'))
BEGIN SELECT RAISE(ABORT, 'Personal agent has incompatible grants'); END;
