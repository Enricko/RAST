-- Web Apps (schema v42): checks before a release goes live.
--
-- A deploy now goes through stages (copy, build, test, start, check, watch)
-- and a release remembers the one it reached or stopped at.

-- Run after the build, in the build's container; empty: no tests.
ALTER TABLE sandbox_projects ADD COLUMN test_command TEXT NOT NULL DEFAULT '';
-- Empty: any HTTP answer at / counts, as before. Else this path has to
-- answer 2xx or 3xx several times in a row.
ALTER TABLE sandbox_projects ADD COLUMN health_path TEXT NOT NULL DEFAULT '';

-- copy, build, test, start, check, watch or live; empty for older releases.
ALTER TABLE web_app_releases ADD COLUMN stage TEXT NOT NULL DEFAULT '';
