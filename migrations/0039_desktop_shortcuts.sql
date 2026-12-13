-- Desktop shortcuts per account (schema v39).
--
-- desktop_shortcuts: 1 once the desktop's app icons were written as shortcut
-- files into the account's Desktop folder. The desktop then shows that folder
-- (files and app shortcuts alike), like the Desktop folder of Windows or a Mac.

ALTER TABLE user_appearance ADD COLUMN desktop_shortcuts INTEGER NOT NULL DEFAULT 0
    CHECK (desktop_shortcuts IN (0, 1));
