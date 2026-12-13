BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS duplicate_matches (
    scan INTEGER NOT NULL REFERENCES scans(id) ON DELETE CASCADE,
    entry INTEGER NOT NULL,
    digest BLOB NOT NULL,
    PRIMARY KEY(scan,entry)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS duplicate_groups ON duplicate_matches(scan,digest,entry);
CREATE TABLE IF NOT EXISTS cleanup_history (
    id INTEGER PRIMARY KEY,
    completed TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    method TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    skipped INTEGER NOT NULL,
    cancelled INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS cleanup_results (
    id INTEGER PRIMARY KEY,
    run INTEGER NOT NULL REFERENCES cleanup_history(id) ON DELETE CASCADE,
    path BLOB NOT NULL,
    files INTEGER NOT NULL,
    directories INTEGER NOT NULL,
    logical INTEGER NOT NULL,
    before_free INTEGER,
    after_free INTEGER,
    error TEXT
);
CREATE INDEX IF NOT EXISTS cleanup_results_run ON cleanup_results(run);
PRAGMA user_version=2;
COMMIT;

