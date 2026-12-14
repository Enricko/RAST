-- A web app's MySQL database on its owner's MySQL server: whether it has
-- one, its name (kept when the app's address changes) and the password of
-- its own MySQL user, encrypted.
ALTER TABLE sandbox_projects ADD COLUMN mysql INTEGER NOT NULL DEFAULT 0;
ALTER TABLE sandbox_projects ADD COLUMN mysql_database TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN mysql_password TEXT NOT NULL DEFAULT '';
