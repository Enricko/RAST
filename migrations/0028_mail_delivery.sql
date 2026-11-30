-- Mail delivery: the queue of messages on their way to other domains (one
-- row per recipient domain, tried again with growing pauses for up to
-- three days) and mailboxes elsewhere that RAST fetches mail from (IMAP).

CREATE TABLE mail_outbox (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id  INTEGER NOT NULL REFERENCES mail_messages(id) ON DELETE CASCADE,
    -- The envelope sender (the sending address).
    mail_from   TEXT    NOT NULL,
    -- The recipients' domain, lower case.
    domain      TEXT    NOT NULL,
    -- JSON array of recipient addresses, all at `domain`.
    recipients  TEXT    NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    next_at     INTEGER NOT NULL,
    status      TEXT    NOT NULL DEFAULT 'queued'
                CHECK (status IN ('queued', 'working', 'sent', 'failed')),
    -- The last answer: why it failed or is waiting, or who took it.
    detail      TEXT    NOT NULL DEFAULT '',
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE INDEX mail_outbox_due ON mail_outbox(status, next_at);
CREATE INDEX mail_outbox_message ON mail_outbox(message_id);

CREATE TABLE mail_fetch (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Where the mail goes; NULL = to the address each message was sent to.
    address_id   INTEGER REFERENCES mail_addresses(id) ON DELETE CASCADE,
    host         TEXT    NOT NULL,
    port         INTEGER NOT NULL,
    security     TEXT    NOT NULL CHECK (security IN ('tls', 'starttls', 'none')),
    username     TEXT    NOT NULL,
    -- Sealed with RAST's key.
    password     TEXT    NOT NULL,
    folder       TEXT    NOT NULL DEFAULT 'INBOX',
    -- 1 = leave fetched mail in the other mailbox; 0 = delete it there.
    keep_copy    INTEGER NOT NULL DEFAULT 1,
    enabled      INTEGER NOT NULL DEFAULT 1,
    uid_validity INTEGER,
    last_uid     INTEGER NOT NULL DEFAULT 0,
    fetched      INTEGER NOT NULL DEFAULT 0,
    last_check   INTEGER,
    last_ok      INTEGER,
    last_error   TEXT    NOT NULL DEFAULT '',
    created_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
