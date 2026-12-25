-- 仅显式覆盖占一行。空主体用于全局、分组、连接的共享规则。密钥仅允许连接否决。
CREATE TABLE agent_rules (
    client TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN ('global','group','connection')),
    resource TEXT NOT NULL, rule TEXT NOT NULL CHECK(json_valid(rule)),
    CHECK(client='' OR kind='connection'),
    PRIMARY KEY(client,kind,resource)
);
CREATE TABLE agent_targets (
    connection TEXT PRIMARY KEY REFERENCES profiles(id) ON DELETE CASCADE,
    epoch INTEGER NOT NULL DEFAULT 1, blocked INTEGER NOT NULL DEFAULT 0,
    file_identity TEXT
);
CREATE TABLE agent_revocations (
    client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    PRIMARY KEY(client,connection)
);
CREATE TABLE agent_bindings (
    client TEXT NOT NULL REFERENCES agent_clients(id) ON DELETE CASCADE,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    epoch INTEGER NOT NULL, object TEXT NOT NULL, fields TEXT NOT NULL CHECK(json_valid(fields)),
    PRIMARY KEY(client,connection,epoch,object)
);
CREATE TRIGGER profile_created AFTER INSERT ON profiles BEGIN
    INSERT INTO agent_targets(connection) VALUES(NEW.id);
    UPDATE agent_policy SET revision=revision+1;
END;
CREATE TRIGGER profile_replaced AFTER UPDATE ON profiles WHEN
    OLD.path IS NOT NEW.path OR OLD.file_driver IS NOT NEW.file_driver OR OLD.network IS NOT NEW.network OR
    OLD.meilisearch IS NOT NEW.meilisearch OR OLD.redis IS NOT NEW.redis OR OLD.credential IS NOT NEW.credential OR
    OLD.ssh_credential IS NOT NEW.ssh_credential BEGIN
    UPDATE agent_targets SET epoch=epoch+1,blocked=1,file_identity=NULL WHERE connection=NEW.id;
    DELETE FROM agent_bindings WHERE connection=NEW.id;
    DELETE FROM agent_grants WHERE connection=NEW.id;
    UPDATE agent_policy SET revision=revision+1;
END;
CREATE TRIGGER profile_access_changed AFTER UPDATE OF read_only,name ON profiles WHEN
    OLD.read_only IS NOT NEW.read_only OR OLD.name IS NOT NEW.name BEGIN
    UPDATE agent_policy SET revision=revision+1;
END;
CREATE TRIGGER revoked_exact AFTER DELETE ON agent_grants WHEN
    EXISTS(SELECT 1 FROM agent_clients WHERE id=OLD.client) AND EXISTS(SELECT 1 FROM profiles WHERE id=OLD.connection) BEGIN
    INSERT OR IGNORE INTO agent_revocations VALUES(OLD.client,OLD.connection);
END;
CREATE TRIGGER restored_exact AFTER INSERT ON agent_grants BEGIN
    DELETE FROM agent_revocations WHERE client=NEW.client AND connection=NEW.connection;
END;
CREATE INDEX agent_write_unresolved ON agent_write_requests(client,connection,request_hash) WHERE state IN ('executing','unknown');
CREATE TRIGGER deleted_profile_requests AFTER DELETE ON profiles BEGIN
    INSERT OR IGNORE INTO agent_intents(id) VALUES('retired:'||OLD.id);
    DELETE FROM agent_rules WHERE kind='connection' AND resource=OLD.id;
    UPDATE agent_write_requests SET payload=NULL, state=CASE WHEN state='executing' THEN 'unknown'
        WHEN state IN ('pending','approved') THEN 'invalidated' ELSE state END WHERE connection=OLD.id;
END;
CREATE TRIGGER deleted_client_requests AFTER DELETE ON agent_clients BEGIN
    DELETE FROM agent_rules WHERE client=OLD.id;
    UPDATE agent_write_requests SET payload=NULL, state=CASE WHEN state='executing' THEN 'unknown'
        WHEN state IN ('pending','approved') THEN 'invalidated' ELSE state END WHERE client=OLD.id;
END;
CREATE TRIGGER deleted_group_rules AFTER DELETE ON agent_groups BEGIN
    DELETE FROM agent_rules WHERE kind='group' AND resource=OLD.id;
END;
