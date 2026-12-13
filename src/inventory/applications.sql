BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS applications (
    id INTEGER PRIMARY KEY,
    scan INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    publisher TEXT NOT NULL,
    version TEXT NOT NULL,
    location BLOB,
    path_key TEXT NOT NULL,
    source TEXT NOT NULL,
    UNIQUE(scan,name,publisher,version,path_key,source)
);
PRAGMA user_version=3;
COMMIT;

