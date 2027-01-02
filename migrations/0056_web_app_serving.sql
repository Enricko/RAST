-- What a release with a server is besides the pages it answers with itself
-- (schema v56), as JSON (`studio::deploy::Serving`): an app that works in the
-- background, or pages that go before its server. Empty: neither.
ALTER TABLE web_app_releases ADD COLUMN serving TEXT NOT NULL DEFAULT '';
