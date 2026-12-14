-- Web Apps (schema v41): domains of their own.
--
-- RAST answers for these on a listener of its own (`apps_bind`); DNS, at
-- any provider, leads them to it.

CREATE TABLE web_app_domains (
    -- Lower case ASCII (punycode), without a trailing dot.
    domain      TEXT    PRIMARY KEY,
    project_id  TEXT    NOT NULL REFERENCES sandbox_projects(id) ON DELETE CASCADE,
    -- waiting: does not lead here yet; insecure: does, without HTTPS.
    state       TEXT    NOT NULL DEFAULT 'waiting'
        CHECK (state IN ('waiting', 'insecure', 'live')),
    -- What the last check found, in a sentence.
    detail      TEXT    NOT NULL DEFAULT '',
    -- What DNS said then (JSON).
    dns         TEXT    NOT NULL DEFAULT '{}',
    created_at  INTEGER NOT NULL,
    changed_at  INTEGER NOT NULL,
    checked_at  INTEGER
);

CREATE INDEX idx_web_app_domains_project ON web_app_domains(project_id);
