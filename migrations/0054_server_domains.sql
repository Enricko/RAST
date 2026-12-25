-- Domains for programs of this server (Control Panel → Security → Domains,
-- schema v54). RAST's listener for domains hands each to a program's port.

CREATE TABLE server_domains (
    -- Lower case ASCII (punycode), without a trailing dot.
    domain      TEXT    PRIMARY KEY,
    -- What the program is called.
    label       TEXT    NOT NULL DEFAULT '',
    -- Where it answers: an address of this server and a port.
    address     TEXT    NOT NULL DEFAULT '127.0.0.1',
    port        INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    -- The program itself speaks HTTPS only.
    tls         INTEGER NOT NULL DEFAULT 0,
    -- everyone; accounts: people signed in to RAST; network: the owner's.
    who         TEXT    NOT NULL DEFAULT 'accounts'
        CHECK (who IN ('everyone', 'accounts', 'network')),
    enabled     INTEGER NOT NULL DEFAULT 1,
    -- As in web_app_domains.
    state       TEXT    NOT NULL DEFAULT 'waiting'
        CHECK (state IN ('waiting', 'insecure', 'live')),
    detail      TEXT    NOT NULL DEFAULT '',
    dns         TEXT    NOT NULL DEFAULT '{}',
    created_at  INTEGER NOT NULL,
    changed_at  INTEGER NOT NULL,
    checked_at  INTEGER
);

-- Who may pass at a domain for accounts. RAST gives a ticket (once, a
-- minute long); the domain trades it for a pass, which ends with the RAST
-- session it came from.
CREATE TABLE server_domain_passes (
    token_hash  BLOB    PRIMARY KEY,
    kind        TEXT    NOT NULL CHECK (kind IN ('ticket', 'pass')),
    domain      TEXT    NOT NULL REFERENCES server_domains(domain) ON DELETE CASCADE,
    session_id  TEXT    NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    expires_at  INTEGER NOT NULL
);

CREATE INDEX idx_server_domain_passes_expires ON server_domain_passes(expires_at);
