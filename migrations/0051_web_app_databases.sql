-- Web Apps (schema v51): a web app's database can be on the MySQL the server
-- runs by itself, not only on its owner's own.

-- Where the app's next deployment has its database: `account`, the owner's
-- own MySQL server, or `server`, the one this server runs for everybody.
ALTER TABLE sandbox_projects ADD COLUMN mysql_server TEXT NOT NULL DEFAULT 'account'
    CHECK (mysql_server IN ('account', 'server'));

-- The databases RAST gave apps, each with a MySQL account of its own.
-- password is encrypted; empty: the app has no account there (any more).
CREATE TABLE web_app_databases (
    id         INTEGER PRIMARY KEY,
    project_id TEXT    NOT NULL REFERENCES sandbox_projects(id) ON DELETE CASCADE,
    server     TEXT    NOT NULL CHECK (server IN ('account', 'server')),
    name       TEXT    NOT NULL,
    user_name  TEXT    NOT NULL,
    password   TEXT    NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    UNIQUE (project_id, server, name)
);
INSERT INTO web_app_databases (project_id, server, name, user_name, password, created_at)
    SELECT id, 'account', mysql_database,
           'web_' || substr(replace(lower(id), '-', ''), 1, 12), mysql_password, updated_at
    FROM sandbox_projects
    WHERE mysql_database != '' AND mysql_password != '';

-- The database a release was deployed with: it keeps it when the app's
-- settings change, and gets it again when it is made live again.
ALTER TABLE web_app_releases ADD COLUMN database_id INTEGER
    REFERENCES web_app_databases(id) ON DELETE SET NULL;
UPDATE web_app_releases
    SET database_id = (SELECT d.id FROM web_app_databases d
                       WHERE d.project_id = web_app_releases.project_id)
    WHERE mode = 'server'
      AND project_id IN (SELECT id FROM sandbox_projects WHERE mysql = 1);

ALTER TABLE sandbox_projects DROP COLUMN mysql_password;
