-- Resource Monitor history (src/monitor/store.rs): averages of the live
-- samples over 1-minute (kept 26 h), 15-minute (8 days) and 1-hour (32 days)
-- buckets, so the monitor shows the last day, week and month, also after a
-- restart. `resolution` is the bucket width in seconds, `ts` the bucket start
-- in ms. Rows are trimmed by the maintenance timer.
CREATE TABLE monitor_history (
    resolution         INTEGER NOT NULL,
    ts                 INTEGER NOT NULL,
    samples            INTEGER NOT NULL,
    cpu_avg            REAL    NOT NULL DEFAULT 0,
    cpu_max            REAL    NOT NULL DEFAULT 0,
    mem_used           INTEGER NOT NULL DEFAULT 0,
    mem_total          INTEGER NOT NULL DEFAULT 0,
    swap_used          INTEGER NOT NULL DEFAULT 0,
    swap_total         INTEGER NOT NULL DEFAULT 0,
    rx_per_sec         INTEGER NOT NULL DEFAULT 0,
    tx_per_sec         INTEGER NOT NULL DEFAULT 0,
    disk_read_per_sec  INTEGER NOT NULL DEFAULT 0,
    disk_write_per_sec INTEGER NOT NULL DEFAULT 0,
    load_one           REAL    NOT NULL DEFAULT 0,
    PRIMARY KEY (resolution, ts)
) WITHOUT ROWID;
