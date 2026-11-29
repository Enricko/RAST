-- A group's shared workspace (src/api/groups.rs): a shared folder every
-- member reads and writes, shown first in their File Station and as the
-- group's space in AI Agent. NULL: off. Turning it off, deleting the group
-- or the folder's share keeps the files.
ALTER TABLE groups ADD COLUMN workspace_share_id TEXT REFERENCES shares(id) ON DELETE SET NULL;
