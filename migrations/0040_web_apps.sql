-- Web Apps (Sandbox Studio before; schema v40): deployments as numbered releases.
--
-- A deploy copies the project folder into
-- <data_dir>/webapps/<project>/releases/<number>/app, builds it there and,
-- once the app answers, makes it the live one. The release before it is kept
-- for a rollback.

ALTER TABLE sandbox_projects ADD COLUMN build_command TEXT NOT NULL DEFAULT '';
-- The app's environment variables, encrypted (a JSON object).
ALTER TABLE sandbox_projects ADD COLUMN env TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN live_release INTEGER;
-- 1 while an administrator has the deployed app stopped.
ALTER TABLE sandbox_projects ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0
    CHECK (stopped IN (0, 1));

CREATE TABLE web_app_releases (
    project_id   TEXT    NOT NULL REFERENCES sandbox_projects(id) ON DELETE CASCADE,
    number       INTEGER NOT NULL CHECK (number > 0),
    state        TEXT    NOT NULL CHECK (state IN ('building', 'ready', 'failed')),
    -- What it is and how it runs, as decided when it was deployed.
    kind         TEXT    NOT NULL DEFAULT '',
    mode         TEXT    NOT NULL DEFAULT 'static' CHECK (mode IN ('static', 'server')),
    command      TEXT    NOT NULL DEFAULT '',
    public_dir   TEXT    NOT NULL DEFAULT '',
    error        TEXT,
    -- 1 while its files are kept (a rollback needs them).
    files        INTEGER NOT NULL DEFAULT 1 CHECK (files IN (0, 1)),
    created_by   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    PRIMARY KEY (project_id, number)
);

-- Projects deployed before releases existed ran inside RAST: they need a
-- deploy to come back.
UPDATE sandbox_projects SET deployed = 0;
