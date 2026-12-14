-- What a repository's webhook signs its calls with (encrypted), for apps
-- from Git; and whether RAST deploys an app from a folder by itself when
-- the folder changes.
ALTER TABLE sandbox_projects ADD COLUMN hook_secret TEXT NOT NULL DEFAULT '';
ALTER TABLE sandbox_projects ADD COLUMN watch_folder INTEGER NOT NULL DEFAULT 0;
