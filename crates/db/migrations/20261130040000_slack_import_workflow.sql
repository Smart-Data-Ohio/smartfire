CREATE TABLE slack_workspace_users (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    slack_workspace_id INTEGER NOT NULL REFERENCES slack_workspaces(id) ON DELETE CASCADE,
    slack_user_id VARCHAR NOT NULL,
    display_name VARCHAR NOT NULL,
    email VARCHAR,
    is_bot BOOLEAN NOT NULL DEFAULT 0,
    is_deleted BOOLEAN NOT NULL DEFAULT 0,
    is_restricted BOOLEAN NOT NULL DEFAULT 0,
    raw_json TEXT NOT NULL,
    synced_at DATETIME(6) NOT NULL,
    UNIQUE (slack_workspace_id, slack_user_id)
);
CREATE INDEX index_slack_workspace_users_on_workspace ON slack_workspace_users (slack_workspace_id);

CREATE TABLE slack_catalog_scans (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    slack_workspace_id INTEGER NOT NULL REFERENCES slack_workspaces(id) ON DELETE CASCADE,
    slack_connection_id INTEGER REFERENCES slack_connections(id) ON DELETE SET NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    kind VARCHAR NOT NULL CHECK (kind IN ('workspace', 'personal')),
    include_private BOOLEAN NOT NULL DEFAULT 1,
    status VARCHAR NOT NULL DEFAULT 'running' CHECK (status IN ('running', 'completed', 'failed', 'cancelled')),
    checked_count INTEGER NOT NULL DEFAULT 0,
    total_count INTEGER NOT NULL DEFAULT 0,
    skipped_empty INTEGER NOT NULL DEFAULT 0,
    skipped_stale INTEGER NOT NULL DEFAULT 0,
    items JSON NOT NULL DEFAULT '[]',
    error TEXT,
    started_at DATETIME(6) NOT NULL,
    finished_at DATETIME(6),
    created_at DATETIME(6) NOT NULL,
    updated_at DATETIME(6) NOT NULL
);
CREATE INDEX index_slack_catalog_scans_on_scope ON slack_catalog_scans (slack_workspace_id, user_id, kind, id);

CREATE TABLE slack_import_coverages (
    id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL,
    slack_workspace_id INTEGER NOT NULL REFERENCES slack_workspaces(id) ON DELETE CASCADE,
    conversation_key VARCHAR NOT NULL,
    slack_conversation_id VARCHAR NOT NULL,
    slack_import_id INTEGER NOT NULL REFERENCES slack_imports(id) ON DELETE CASCADE,
    imported_by_user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    room_id INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    action VARCHAR NOT NULL CHECK (action IN ('create', 'merge')),
    window_preset VARCHAR NOT NULL CHECK (window_preset IN ('1w', '1m', '2m', '3m', '6m')),
    oldest_ts REAL NOT NULL,
    newest_ts REAL NOT NULL,
    messages_imported INTEGER NOT NULL DEFAULT 0,
    created_at DATETIME(6) NOT NULL,
    updated_at DATETIME(6) NOT NULL,
    UNIQUE (slack_import_id, conversation_key)
);
CREATE INDEX index_slack_import_coverages_on_conversation ON slack_import_coverages (slack_workspace_id, conversation_key);
CREATE INDEX index_slack_import_coverages_on_import ON slack_import_coverages (slack_import_id);
CREATE INDEX index_slack_import_coverages_on_room ON slack_import_coverages (room_id);
