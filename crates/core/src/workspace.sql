-- 桌面端在独占初始化事务内运行。DBSP 标记和版本一起识别正式工作区。
PRAGMA application_id = 0x44425350;
PRAGMA user_version = 1;

CREATE TABLE profiles (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL, read_only INTEGER NOT NULL,
    network TEXT, credential TEXT, ssh_credential TEXT, group_id TEXT REFERENCES agent_groups(id) ON DELETE SET NULL,
    file_driver TEXT NOT NULL DEFAULT 'sqlite', meilisearch TEXT, redis TEXT
);
CREATE TABLE agent_groups (
    id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE retired_credentials (handle TEXT PRIMARY KEY);
CREATE TABLE agent_intents (id TEXT PRIMARY KEY);
CREATE TABLE agent_clients (
    id TEXT PRIMARY KEY, name TEXT NOT NULL, paused INTEGER NOT NULL DEFAULT 0,
    generation INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE agent_credentials (
    client TEXT PRIMARY KEY REFERENCES agent_clients(id) ON DELETE CASCADE,
    token_hash BLOB NOT NULL, expires_at INTEGER
);
CREATE TABLE agent_grants (
    id TEXT PRIMARY KEY, client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    scope TEXT NOT NULL CHECK(json_valid(scope)), UNIQUE(client, connection)
);
CREATE TABLE agent_policy (
    id INTEGER PRIMARY KEY CHECK(id = 1), settings TEXT NOT NULL CHECK(json_valid(settings)),
    revision INTEGER NOT NULL DEFAULT 0, policy_revision INTEGER NOT NULL DEFAULT 0
);
INSERT INTO agent_policy (id,settings) VALUES (1, '{"paused":false,"ceiling":"query","defaultAccess":"structure","overrides":{},"sensitiveTerms":[],"write":"disabled"}');
-- Rules are configuration drafts scoped to one key and one hierarchy node.
-- Object/field grants remain in agent_grants and are deliberately never copied.
CREATE TABLE agent_scope_policies (
    client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    scope_type TEXT NOT NULL CHECK(scope_type IN ('group','connection')),
    scope_id TEXT NOT NULL, settings TEXT NOT NULL CHECK(json_valid(settings)),
    follows_parent INTEGER NOT NULL DEFAULT 0 CHECK(follows_parent IN (0,1)),
    parent_revision INTEGER NOT NULL DEFAULT 0, revision INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(client,scope_type,scope_id)
);
CREATE TRIGGER remove_profile_scope_policy AFTER DELETE ON profiles BEGIN
    DELETE FROM agent_scope_policies WHERE scope_type='connection' AND scope_id=OLD.id;
END;
CREATE TRIGGER remove_group_scope_policy AFTER DELETE ON agent_groups BEGIN
    DELETE FROM agent_scope_policies WHERE scope_type='group' AND scope_id=OLD.id;
END;
CREATE TRIGGER reset_profile_policy AFTER DELETE ON profiles BEGIN
    UPDATE agent_policy SET settings=json_remove(settings,'$.overrides."' || OLD.id || '"'), revision=revision+1, policy_revision=policy_revision+1;
END;
CREATE TRIGGER grant_added AFTER INSERT ON agent_grants BEGIN
    UPDATE agent_clients SET generation = generation + 1 WHERE id = NEW.client;
    UPDATE agent_policy SET revision = revision + 1;
END;
CREATE TRIGGER grant_changed AFTER UPDATE ON agent_grants BEGIN
    UPDATE agent_clients SET generation = generation + 1 WHERE id = NEW.client;
    UPDATE agent_policy SET revision = revision + 1;
END;
CREATE TRIGGER grant_removed AFTER DELETE ON agent_grants BEGIN
    UPDATE agent_clients SET generation = generation + 1 WHERE id = OLD.client;
    UPDATE agent_policy SET revision = revision + 1;
END;
CREATE TABLE agent_audit (
    id INTEGER PRIMARY KEY, created_at TEXT DEFAULT CURRENT_TIMESTAMP,
    grant_id TEXT NOT NULL, operation TEXT NOT NULL, succeeded INTEGER NOT NULL,
    connection TEXT, elapsed_ms INTEGER, returned_rows INTEGER
);
CREATE TABLE query_history (
    id INTEGER PRIMARY KEY, connection TEXT NOT NULL, target TEXT NOT NULL,
    finished_at INTEGER NOT NULL DEFAULT (unixepoch()), status TEXT NOT NULL,
    elapsed_ms INTEGER NOT NULL, returned_rows INTEGER NOT NULL
);
CREATE INDEX client_audit ON agent_audit(grant_id,id);
CREATE TABLE workspace_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    query_history_enabled INTEGER NOT NULL CHECK (query_history_enabled IN (0, 1)),
    preferences TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(preferences)),
    revision INTEGER NOT NULL DEFAULT 0
);
INSERT INTO workspace_settings (id, query_history_enabled) VALUES (1, 1);
CREATE TABLE agent_http (
    id INTEGER PRIMARY KEY CHECK (id=1), enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    port INTEGER NOT NULL CHECK(port=0 OR port BETWEEN 1024 AND 65535)
);
INSERT INTO agent_http VALUES(1,0,0);
CREATE TABLE agent_write_requests (
    id TEXT PRIMARY KEY, client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    session TEXT NOT NULL, request_hash TEXT NOT NULL, target TEXT NOT NULL,
    generation INTEGER NOT NULL, policy_revision INTEGER NOT NULL,
    scope_hash TEXT NOT NULL, payload TEXT CHECK(payload IS NULL OR json_valid(payload)),
    state TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    expires_at INTEGER NOT NULL, affected INTEGER, execution_started_at INTEGER
);
CREATE INDEX agent_write_pending ON agent_write_requests(state,expires_at);
CREATE TABLE agent_write_leases (
    id TEXT PRIMARY KEY, client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    request_id TEXT NOT NULL REFERENCES agent_write_requests(id) ON DELETE CASCADE,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    scope_hash TEXT NOT NULL, generation INTEGER NOT NULL, policy_revision INTEGER NOT NULL,
    session TEXT, expires_at INTEGER NOT NULL
);
CREATE TABLE agent_changes (
    id INTEGER PRIMARY KEY, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    client TEXT, connection TEXT, operation TEXT NOT NULL
);
CREATE TRIGGER trim_agent_changes AFTER INSERT ON agent_changes BEGIN
    DELETE FROM agent_changes WHERE id <= NEW.id - 10000;
END;
CREATE TRIGGER log_grant_add AFTER INSERT ON agent_grants BEGIN
    INSERT INTO agent_changes(client,connection,operation) SELECT NEW.client,NEW.connection,
        printf('授予范围 · %d 个对象 · %d 个字段 · %d 个可读', count(*), sum(json_array_length(value,'$.fields')), sum(json_extract(value,'$.query'))) FROM json_each(NEW.scope,'$.objects');
END;
CREATE TRIGGER log_grant_change AFTER UPDATE OF scope ON agent_grants WHEN OLD.scope<>NEW.scope BEGIN
    INSERT INTO agent_changes(client,connection,operation) SELECT NEW.client,NEW.connection,
        printf('变更范围 · %d 个对象 · %d 个字段 · %d 个可读', count(*), sum(json_array_length(value,'$.fields')), sum(json_extract(value,'$.query'))) FROM json_each(NEW.scope,'$.objects');
END;
CREATE TRIGGER log_grant_remove AFTER DELETE ON agent_grants BEGIN
    INSERT INTO agent_changes(client,connection,operation) VALUES(OLD.client,OLD.connection,printf('撤销范围 · %d 个对象',json_array_length(OLD.scope,'$.objects')));
END;
