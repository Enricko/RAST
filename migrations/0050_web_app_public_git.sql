-- Web apps come from public repositories and are deployed by hand: what
-- private repositories, webhooks, looks for new commits and pull request
-- previews kept is no longer used. A preview stays as an app of its own.
DROP INDEX IF EXISTS sandbox_projects_previews;
ALTER TABLE sandbox_projects DROP COLUMN git_key;
ALTER TABLE sandbox_projects DROP COLUMN git_public_key;
ALTER TABLE sandbox_projects DROP COLUMN poll_minutes;
ALTER TABLE sandbox_projects DROP COLUMN hook_secret;
ALTER TABLE sandbox_projects DROP COLUMN previews;
ALTER TABLE sandbox_projects DROP COLUMN preview_of;
ALTER TABLE sandbox_projects DROP COLUMN preview_number;
