-- Mail: addresses on the server's mail domain (one per account, made by
-- itself, and shared ones an administrator gives to accounts and groups),
-- their messages (each one's raw MIME is a file under <data_dir>/mail) and
-- files attached in the compose window before they are sent.

CREATE TABLE mail_addresses (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    -- The whole address in lower case: `local@domain`.
    address      TEXT    NOT NULL COLLATE NOCASE UNIQUE,
    local_part   TEXT    NOT NULL,
    domain       TEXT    NOT NULL,
    kind         TEXT    NOT NULL CHECK (kind IN ('personal', 'shared')),
    -- A personal address's account (NULL once that account is deleted).
    user_id      INTEGER REFERENCES users(id) ON DELETE SET NULL,
    display_name TEXT    NOT NULL DEFAULT '',
    enabled      INTEGER NOT NULL DEFAULT 1,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);

CREATE INDEX mail_addresses_user ON mail_addresses(user_id);

-- Who holds a shared address: accounts and groups.
CREATE TABLE mail_address_members (
    address_id INTEGER NOT NULL REFERENCES mail_addresses(id) ON DELETE CASCADE,
    user_id    INTEGER REFERENCES users(id) ON DELETE CASCADE,
    group_id   INTEGER REFERENCES groups(id) ON DELETE CASCADE,
    added_at   INTEGER NOT NULL,
    CHECK ((user_id IS NULL) <> (group_id IS NULL))
);

CREATE UNIQUE INDEX mail_address_members_user
    ON mail_address_members(address_id, user_id) WHERE user_id IS NOT NULL;
CREATE UNIQUE INDEX mail_address_members_group
    ON mail_address_members(address_id, group_id) WHERE group_id IS NOT NULL;

CREATE TABLE mail_messages (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    address_id       INTEGER NOT NULL REFERENCES mail_addresses(id) ON DELETE CASCADE,
    -- The id of the conversation's first message.
    thread_id        INTEGER NOT NULL DEFAULT 0,
    direction        TEXT    NOT NULL CHECK (direction IN ('in', 'out')),
    folder           TEXT    NOT NULL
                     CHECK (folder IN ('inbox', 'sent', 'drafts', 'archive', 'spam', 'trash')),
    message_id       TEXT    NOT NULL DEFAULT '',
    in_reply_to      TEXT    NOT NULL DEFAULT '',
    refs             TEXT    NOT NULL DEFAULT '',
    from_address     TEXT    NOT NULL DEFAULT '',
    from_name        TEXT    NOT NULL DEFAULT '',
    -- JSON arrays of {name, address}.
    to_json          TEXT    NOT NULL DEFAULT '[]',
    cc_json          TEXT    NOT NULL DEFAULT '[]',
    bcc_json         TEXT    NOT NULL DEFAULT '[]',
    reply_to         TEXT    NOT NULL DEFAULT '',
    subject          TEXT    NOT NULL DEFAULT '',
    -- The subject without Re:/Fwd: (conversations without references).
    subject_key      TEXT    NOT NULL DEFAULT '',
    snippet          TEXT    NOT NULL DEFAULT '',
    -- The text, for search (cut at 64 KiB).
    body_text        TEXT    NOT NULL DEFAULT '',
    -- JSON array of {index, name, type, size, inline}.
    attachments_json TEXT    NOT NULL DEFAULT '[]',
    has_attachments  INTEGER NOT NULL DEFAULT 0,
    -- Whether the message has an HTML body of its own.
    has_html         INTEGER NOT NULL DEFAULT 0,
    size             INTEGER NOT NULL DEFAULT 0,
    -- The raw message, relative to <data_dir>/mail ('' for drafts).
    file             TEXT    NOT NULL DEFAULT '',
    date             INTEGER NOT NULL,
    received_at      INTEGER NOT NULL,
    seen             INTEGER NOT NULL DEFAULT 0,
    starred          INTEGER NOT NULL DEFAULT 0,
    -- Who wrote it (sent mail and drafts).
    sent_by          INTEGER REFERENCES users(id) ON DELETE SET NULL,
    -- Sent mail: '', 'sending', 'sent' or 'failed' (detail says why).
    status           TEXT    NOT NULL DEFAULT '',
    status_detail    TEXT    NOT NULL DEFAULT '',
    -- What the receiving side found: 'pass', 'fail' or ''.
    auth             TEXT    NOT NULL DEFAULT '',
    -- Drafts: what the compose window holds (JSON).
    draft_json       TEXT    NOT NULL DEFAULT ''
);

CREATE INDEX mail_messages_folder ON mail_messages(address_id, folder, date DESC);
CREATE INDEX mail_messages_thread ON mail_messages(thread_id, date);
CREATE INDEX mail_messages_message_id ON mail_messages(address_id, message_id);
CREATE INDEX mail_messages_subject ON mail_messages(address_id, subject_key, date);

-- Files attached in the compose window, kept until the message is sent.
CREATE TABLE mail_uploads (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token      TEXT    NOT NULL UNIQUE,
    name       TEXT    NOT NULL,
    media_type TEXT    NOT NULL,
    size       INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
