-- A command run in the new release before it goes live (migrations, for
-- example), and the paths kept in /data between deploys, one per line.
-- Empty: what rast.toml says, else what RAST knows of the framework.
ALTER TABLE sandbox_projects ADD COLUMN before_live TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN persist TEXT NOT NULL DEFAULT '';
