-- Pull request previews: an app from Git can deploy each pull request (or
-- merge request) of its branch as an app of its own, removed when it closes.
ALTER TABLE sandbox_projects ADD COLUMN previews INTEGER NOT NULL DEFAULT 0;
-- On a preview: the app it previews, and the pull request's number.
ALTER TABLE sandbox_projects ADD COLUMN preview_of TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN preview_number INTEGER NOT NULL DEFAULT 0;
CREATE INDEX sandbox_projects_previews ON sandbox_projects(preview_of) WHERE preview_of != '';
