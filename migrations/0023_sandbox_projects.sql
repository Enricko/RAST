-- no-transaction
-- Sandbox Studio & /app/<slug> deployments, plus local custom RAST packages.

PRAGMA foreign_keys = OFF;
BEGIN;

CREATE TABLE packages_new (
    id              TEXT    PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 64),
    type            TEXT    NOT NULL CHECK (type IN ('runtime', 'app')),
    name            TEXT    NOT NULL,
    -- 'official' (signed catalog), 'github' (third-party release), or 'local' (custom built in Sandbox Studio).
    source          TEXT    NOT NULL CHECK (source IN ('official', 'github', 'local')),
    source_repo     TEXT,
    publisher_id    TEXT    NOT NULL,
    publisher_name  TEXT    NOT NULL,
    default_version TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
INSERT INTO packages_new (id, type, name, source, source_repo, publisher_id,
                          publisher_name, default_version, created_at, updated_at)
    SELECT id, type, name, source, source_repo, publisher_id, publisher_name,
           default_version, created_at, updated_at FROM packages;
DROP TABLE packages;
ALTER TABLE packages_new RENAME TO packages;

CREATE TABLE sandbox_projects (
    id              TEXT    PRIMARY KEY,
    owner_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    slug            TEXT    NOT NULL UNIQUE,
    folder          TEXT    NOT NULL,
    mode            TEXT    NOT NULL DEFAULT 'auto' CHECK (mode IN ('auto', 'static', 'server')),
    runtime         TEXT    NOT NULL DEFAULT 'auto',
    command         TEXT    NOT NULL DEFAULT '',
    port            INTEGER,
    public_dir      TEXT    NOT NULL DEFAULT '',
    visibility      TEXT    NOT NULL DEFAULT 'public' CHECK (visibility IN ('public', 'auth', 'private')),
    deployed        INTEGER NOT NULL DEFAULT 0,
    deployed_at     INTEGER,
    package_id      TEXT,
    created_at      INTEGER NOT NULL,
    updated_at      INTEGER NOT NULL
);
CREATE INDEX sandbox_projects_owner ON sandbox_projects(owner_id, updated_at DESC);

COMMIT;
PRAGMA foreign_keys = ON;
