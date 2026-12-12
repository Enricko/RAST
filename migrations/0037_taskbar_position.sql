-- Taskbar edge per account (schema v37).
--
-- taskbar_position: the screen edge the account's taskbar sits on, like the
-- taskbar location setting of Windows. Windows, the start menu, desktop icons
-- and widgets keep clear of that edge.

ALTER TABLE user_appearance ADD COLUMN taskbar_position TEXT NOT NULL DEFAULT 'bottom'
    CHECK (taskbar_position IN ('bottom', 'top', 'left', 'right'));
