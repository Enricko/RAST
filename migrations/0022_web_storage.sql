-- Web page apps' storage, kept by RAST for each account: their pages run in
-- an opaque origin, where the browser keeps nothing, so RAST's script in
-- the page gives them localStorage and IndexedDB and the window keeps both
-- here (see src/api/webstorage.rs).
--   kind 'local':  a localStorage item (key its name, value its text).
--   kind 'meta':   an IndexedDB database db (key '', value its JSON: the
--                  version and the object stores).
--   kind 'record': a record of the object store `store` of database db
--                  (key the window's encoding of the record's key, value its
--                  encoding of the record's value).
CREATE TABLE web_storage (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    app_id     TEXT    NOT NULL,
    kind       TEXT    NOT NULL CHECK (kind IN ('local', 'meta', 'record')),
    db         TEXT    NOT NULL DEFAULT '',
    store      TEXT    NOT NULL DEFAULT '',
    key        TEXT    NOT NULL,
    value      BLOB    NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX web_storage_item ON web_storage(user_id, app_id, kind, db, store, key);
