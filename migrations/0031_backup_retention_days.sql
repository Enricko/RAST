-- Age-based backup retention (1..=7 days on standard plan; longer retention
-- reserved for subscription plans) so old server snapshots are purged
-- automatically and do not fill disk storage.
ALTER TABLE backup_schedules ADD COLUMN retention_days INTEGER NOT NULL DEFAULT 7;
