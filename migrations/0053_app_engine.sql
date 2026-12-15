-- The app engine (host API 16): a web app that an app package runs through
-- the engine names the package's app id here; empty: Web Apps runs it.
-- Web Apps leaves such an app to the package: it shows it, and an
-- administrator may take it back.
ALTER TABLE sandbox_projects ADD COLUMN run_by TEXT NOT NULL DEFAULT '';
