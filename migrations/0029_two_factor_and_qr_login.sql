-- Two-factor authentication (TOTP + recovery codes), pending 2FA login
-- challenges, and QR device sign-in requests.

CREATE TABLE IF NOT EXISTS user_totp (
    user_id        INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    secret_enc     TEXT    NOT NULL,
    enabled        INTEGER NOT NULL DEFAULT 0,
    last_used_step INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL,
    confirmed_at   INTEGER
);

CREATE TABLE IF NOT EXISTS user_recovery_codes (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash  BLOB    NOT NULL,
    used_at    INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_user_recovery_codes_user ON user_recovery_codes(user_id);

CREATE TABLE IF NOT EXISTS login_challenges (
    id         TEXT    PRIMARY KEY,
    token_hash BLOB    NOT NULL UNIQUE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ip         TEXT    NOT NULL DEFAULT '',
    user_agent TEXT    NOT NULL DEFAULT '',
    attempts   INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_login_challenges_expires ON login_challenges(expires_at);

CREATE TABLE IF NOT EXISTS qr_login_requests (
    id                  TEXT    PRIMARY KEY,
    approve_token_hash  BLOB    NOT NULL UNIQUE,
    poll_secret_hash    BLOB    NOT NULL,
    verification_code   TEXT    NOT NULL,
    status              TEXT    NOT NULL DEFAULT 'pending', -- pending | approved | denied | consumed
    approved_user_id    INTEGER REFERENCES users(id) ON DELETE CASCADE,
    requester_ip        TEXT    NOT NULL DEFAULT '',
    requester_ua        TEXT    NOT NULL DEFAULT '',
    created_at          INTEGER NOT NULL,
    expires_at          INTEGER NOT NULL,
    responded_at        INTEGER
);
CREATE INDEX IF NOT EXISTS idx_qr_login_expires ON qr_login_requests(expires_at);
CREATE INDEX IF NOT EXISTS idx_qr_login_code ON qr_login_requests(verification_code);
