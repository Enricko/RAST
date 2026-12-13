-- VS Code's browser state per account (schema v38).
--
-- code_browser_state: what VS Code (code-server) keeps in the browser rather
-- than in the account's home folder (its layout, trusted folders, disabled
-- extensions, profiles, recently opened folders, terminal history), saved by
-- its window so the account finds it again after signing out and in, in
-- another browser or on another device. One JSON object per account,
-- validated by the code API.

CREATE TABLE code_browser_state (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    state      TEXT    NOT NULL
                       CHECK (json_valid(state) AND json_type(state) = 'object'),
    updated_at INTEGER NOT NULL
);
