-- What a release is built and run in: empty for RAST's own image with App
-- Center's runtimes, `dockerfile` for the image made from the project's
-- Dockerfile, else an official language image.
ALTER TABLE web_app_releases ADD COLUMN image TEXT NOT NULL DEFAULT '';
