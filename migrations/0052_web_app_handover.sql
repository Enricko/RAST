-- Web Apps (schema v52): an app package with the web apps permission may
-- hand over a web app's files (from a repository RAST cannot read by itself,
-- such as a private one), and make preview apps of a web app, which it
-- removes again.

-- The app package (its app id) whose files each deploy of the app waits
-- for; empty: RAST copies the folder or fetches the repository itself.
ALTER TABLE sandbox_projects ADD COLUMN files_from TEXT NOT NULL DEFAULT '';
-- On a preview: the web app it previews, and the app package that made it.
ALTER TABLE sandbox_projects ADD COLUMN preview_of TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN made_by TEXT NOT NULL DEFAULT '';
CREATE INDEX sandbox_projects_preview_of ON sandbox_projects(preview_of) WHERE preview_of != '';
