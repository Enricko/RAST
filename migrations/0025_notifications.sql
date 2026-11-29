-- Persistent per-user Notification Center for system activities, built-in apps,
-- web page apps, and packaged app servers (RAST v0.9.23).

CREATE TABLE notifications (
    id            TEXT    PRIMARY KEY,
    user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app_id        TEXT    NOT NULL DEFAULT 'system',
    app_name      TEXT    NOT NULL DEFAULT 'RAST',
    kind          TEXT    NOT NULL DEFAULT 'info'
                          CHECK (kind IN ('info', 'success', 'warning', 'error')),
    title         TEXT    NOT NULL,
    body          TEXT    NOT NULL DEFAULT '',
    action_app    TEXT,
    action_params TEXT,
    read_at       INTEGER,
    created_at    INTEGER NOT NULL
);

CREATE INDEX idx_notifications_user_created
    ON notifications(user_id, created_at DESC);
CREATE INDEX idx_notifications_user_unread
    ON notifications(user_id, read_at);
