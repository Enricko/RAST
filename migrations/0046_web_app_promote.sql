-- How a web app's deployment goes live once it passes its checks: `auto`
-- at once, or `manual`, when its owner presses Promote. Until then it is
-- `staged`, at the app's staging address.
ALTER TABLE sandbox_projects ADD COLUMN promote TEXT NOT NULL DEFAULT 'auto';

-- A deployment can be `staged`. SQLite cannot alter a CHECK constraint, so
-- the table is rebuilt; no table refers to it.
CREATE TABLE web_app_releases_new (
    project_id   TEXT    NOT NULL REFERENCES sandbox_projects(id) ON DELETE CASCADE,
    number       INTEGER NOT NULL CHECK (number > 0),
    state        TEXT    NOT NULL CHECK (state IN ('building', 'ready', 'staged', 'failed')),
    kind         TEXT    NOT NULL DEFAULT '',
    mode         TEXT    NOT NULL DEFAULT 'static' CHECK (mode IN ('static', 'server')),
    command      TEXT    NOT NULL DEFAULT '',
    public_dir   TEXT    NOT NULL DEFAULT '',
    error        TEXT,
    files        INTEGER NOT NULL DEFAULT 1 CHECK (files IN (0, 1)),
    created_by   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    stage        TEXT    NOT NULL DEFAULT '',
    git_commit   TEXT    NOT NULL DEFAULT '',
    PRIMARY KEY (project_id, number)
);
INSERT INTO web_app_releases_new (project_id, number, state, kind, mode, command,
                                  public_dir, error, files, created_by, created_at,
                                  finished_at, stage, git_commit)
    SELECT project_id, number, state, kind, mode, command, public_dir, error, files,
           created_by, created_at, finished_at, stage, git_commit
    FROM web_app_releases;
DROP TABLE web_app_releases;
ALTER TABLE web_app_releases_new RENAME TO web_app_releases;
