-- What an administrator allowed an app package to use (Control Panel ->
-- Hardware). `permission` is `hardware:<device key>`: `hardware:0000:00:02.0`,
-- `hardware:video11`, `hardware:cpu`. Phase 4 adds the session launcher's.
-- Rows belong to the package that was installed then (`package_id`).
CREATE TABLE app_grants (
    app_id     TEXT    NOT NULL,
    package_id TEXT    NOT NULL,
    permission TEXT    NOT NULL,
    granted_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    granted_at INTEGER NOT NULL,
    PRIMARY KEY (app_id, permission)
);
