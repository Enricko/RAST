-- Web apps from a Git repository. git_url empty: the app comes from its
-- folder. git_key: the deploy key, encrypted; git_public_key: its public
-- half for the repository's settings. poll_minutes: how often RAST looks
-- for a new commit and deploys it (0: only when asked).
ALTER TABLE sandbox_projects ADD COLUMN git_url TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN git_branch TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN git_key TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN git_public_key TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN poll_minutes INTEGER NOT NULL DEFAULT 0;
-- The commit a release was made from, for apps from Git.
ALTER TABLE web_app_releases ADD COLUMN git_commit TEXT NOT NULL DEFAULT '';
