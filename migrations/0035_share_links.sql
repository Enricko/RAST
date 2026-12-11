-- Share links (File Station → Share link): an address that lets anyone who
-- has it download one file or folder without signing in, until it expires.
-- The link's secret is looked up by its SHA-256 (`token_hash`);
-- `token_sealed` is the same secret encrypted with the server key, so its
-- owner can copy the link again. Every link expires (`expires_at`, ms); an
-- optional password is stored as an Argon2 hash. `path` is the owner's
-- logical path, re-checked against the owner's access on every use.
CREATE TABLE share_links (
    id            TEXT    PRIMARY KEY,
    token_hash    TEXT    NOT NULL UNIQUE,
    token_sealed  TEXT    NOT NULL,
    owner_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    path          TEXT    NOT NULL,
    kind          TEXT    NOT NULL CHECK (kind IN ('file', 'dir')),
    password_hash TEXT,
    expires_at    INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    downloads     INTEGER NOT NULL DEFAULT 0,
    last_used_at  INTEGER
);
CREATE INDEX idx_share_links_owner ON share_links(owner_id);
CREATE INDEX idx_share_links_expires ON share_links(expires_at);
