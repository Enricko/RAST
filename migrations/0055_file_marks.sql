-- File Station: color tags and recently opened files, per account (schema v55).
-- `path` is the account's logical path. It follows renames and moves made in
-- RAST; while an item is in the recycle bin it is "trash:<id>", so a restore
-- brings the tags back.
CREATE TABLE file_tags (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    path    TEXT    NOT NULL,
    color   TEXT    NOT NULL
        CHECK (color IN ('red', 'orange', 'yellow', 'green', 'blue', 'purple', 'gray')),
    PRIMARY KEY (user_id, path, color)
) WITHOUT ROWID;
CREATE INDEX idx_file_tags_path ON file_tags(path);

CREATE TABLE file_recents (
    user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    path      TEXT    NOT NULL,
    opened_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, path)
) WITHOUT ROWID;
CREATE INDEX idx_file_recents_path ON file_recents(path);
