-- 仅在新工作区初始化。按签发顺序选会话，续期不改变顺序。
CREATE TABLE desktop_leases (
    issued INTEGER PRIMARY KEY AUTOINCREMENT,
    connection TEXT NOT NULL REFERENCES profiles(id) ON DELETE CASCADE,
    instance TEXT NOT NULL,
    session TEXT NOT NULL UNIQUE,
    pid INTEGER NOT NULL,
    process_start INTEGER NOT NULL,
    boot TEXT NOT NULL,
    last_sleep INTEGER NOT NULL,
    last_wake INTEGER NOT NULL,
    checked INTEGER NOT NULL,
    epoch INTEGER NOT NULL,
    revision TEXT NOT NULL,
    database_id TEXT NOT NULL,
    failed INTEGER NOT NULL DEFAULT 0 CHECK(failed IN (0,1)),
    UNIQUE(instance, connection)
);
CREATE INDEX desktop_by_connection ON desktop_leases(connection, issued);
