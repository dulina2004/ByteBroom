PRAGMA auto_vacuum=INCREMENTAL;
PRAGMA journal_mode=WAL;
BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS scans (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    started TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    status TEXT NOT NULL DEFAULT 'Scanning',
    scope BLOB,
    logical INTEGER NOT NULL DEFAULT 0,
    allocated INTEGER NOT NULL DEFAULT 0,
    files INTEGER NOT NULL DEFAULT 0,
    directories INTEGER NOT NULL DEFAULT 0,
    errors INTEGER NOT NULL DEFAULT 0,
    skipped INTEGER NOT NULL DEFAULT 0,
    exclusions INTEGER NOT NULL DEFAULT 0,
    uncertain INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    scan INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE,
    parent INTEGER,
    path BLOB NOT NULL,
    search TEXT NOT NULL,
    name TEXT NOT NULL,
    kind INTEGER NOT NULL,
    logical INTEGER NOT NULL,
    allocated INTEGER NOT NULL,
    files INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    category TEXT NOT NULL,
    evidence TEXT NOT NULL,
    attrs INTEGER NOT NULL,
    created INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    accessed INTEGER NOT NULL,
    status TEXT NOT NULL,
    volume BLOB,
    file_id INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS children ON entries(scan,parent,allocated DESC,logical DESC,id);
CREATE INDEX IF NOT EXISTS largest ON entries(scan,allocated DESC,logical DESC,id);
CREATE INDEX IF NOT EXISTS sized_files ON entries(scan,kind,logical);
CREATE INDEX IF NOT EXISTS categories ON entries(scan,category);
CREATE TABLE IF NOT EXISTS seen_files (
    scan INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE,
    volume BLOB NOT NULL,
    file_id INTEGER NOT NULL,
    PRIMARY KEY(scan,volume,file_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS settings (
    id INTEGER PRIMARY KEY,
    retain INTEGER NOT NULL DEFAULT 3,
    large_mib INTEGER NOT NULL DEFAULT 256,
    dark INTEGER NOT NULL DEFAULT 0,
    default_roots TEXT NOT NULL DEFAULT ''
);
INSERT OR IGNORE INTO settings(id) VALUES(1);
CREATE TABLE IF NOT EXISTS exclusions (path BLOB PRIMARY KEY) WITHOUT ROWID;
PRAGMA user_version=1;
COMMIT;

