//! Saved resource history: averages of the live samples over 1-minute,
//! 15-minute and 1-hour buckets, kept in the `monitor_history` table
//! (migration 0036) so the Resource Monitor can show the last 24 hours, 7 days
//! and 30 days, also after a restart.
//!
//! [`Rollups`] turns live samples into finished buckets in memory (pure, no
//! I/O); the maintenance timer writes them with [`save`] and trims old rows
//! with [`prune`]. A bucket that is still open when the server stops is lost,
//! which costs at most one bucket of the coarser resolutions.

use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

use super::{percent, round2, SamplePoint};
use crate::error::AppResult;

/// One saved resolution: bucket width and how long its rows are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resolution {
    pub width_secs: i64,
    pub keep_secs: i64,
}

/// 1 minute for a day (plus slack), 15 minutes for a week, 1 hour for a month.
pub const RESOLUTIONS: [Resolution; 3] = [
    Resolution {
        width_secs: 60,
        keep_secs: 26 * 3600,
    },
    Resolution {
        width_secs: 900,
        keep_secs: 8 * 86_400,
    },
    Resolution {
        width_secs: 3600,
        keep_secs: 32 * 86_400,
    },
];

/// The periods the history endpoint offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    /// The in-memory ring buffer (about an hour of raw samples).
    Live,
    Hour,
    Day,
    Week,
    Month,
}

impl Range {
    pub fn parse(value: Option<&str>) -> Option<Self> {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("live") => Some(Self::Live),
            Some("1h") | Some("hour") => Some(Self::Hour),
            Some("24h") | Some("1d") | Some("day") => Some(Self::Day),
            Some("7d") | Some("week") => Some(Self::Week),
            Some("30d") | Some("month") => Some(Self::Month),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Hour => "1h",
            Self::Day => "24h",
            Self::Week => "7d",
            Self::Month => "30d",
        }
    }

    /// How far back the range reaches.
    pub fn span_secs(self) -> i64 {
        match self {
            Self::Live | Self::Hour => 3600,
            Self::Day => 86_400,
            Self::Week => 7 * 86_400,
            Self::Month => 30 * 86_400,
        }
    }

    /// The saved resolution read for this range.
    pub fn width_secs(self) -> i64 {
        match self {
            Self::Live | Self::Hour | Self::Day => 60,
            Self::Week => 900,
            Self::Month => 3600,
        }
    }
}

/// One stored bucket (or one live sample in the same shape).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HistoryRow {
    pub resolution: i64,
    /// Bucket start, ms.
    pub ts: i64,
    pub samples: i64,
    pub cpu_avg: f64,
    pub cpu_max: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub rx_per_sec: u64,
    pub tx_per_sec: u64,
    pub disk_read_per_sec: u64,
    pub disk_write_per_sec: u64,
    pub load_one: f64,
}

impl HistoryRow {
    /// A live sample as a row of its own.
    pub fn from_point(point: &SamplePoint) -> Self {
        Self {
            resolution: 0,
            ts: point.ts,
            samples: 1,
            cpu_avg: f64::from(point.cpu_percent),
            cpu_max: f64::from(point.cpu_percent),
            mem_used: point.mem_used,
            mem_total: point.mem_total,
            swap_used: point.swap_used,
            swap_total: point.swap_total,
            rx_per_sec: point.rx_per_sec,
            tx_per_sec: point.tx_per_sec,
            disk_read_per_sec: point.disk_read_per_sec,
            disk_write_per_sec: point.disk_write_per_sec,
            load_one: point.load_one,
        }
    }
}

/// Running sums of one open bucket.
#[derive(Debug, Clone, Default)]
struct Acc {
    start: i64,
    samples: u64,
    cpu: f64,
    cpu_max: f64,
    mem_used: u128,
    mem_total: u64,
    swap_used: u128,
    swap_total: u64,
    rx: u128,
    tx: u128,
    disk_read: u128,
    disk_write: u128,
    load: f64,
}

impl Acc {
    fn add(&mut self, row: &HistoryRow) {
        self.samples += 1;
        self.cpu += row.cpu_avg;
        self.cpu_max = self.cpu_max.max(row.cpu_max);
        self.mem_used += u128::from(row.mem_used);
        self.mem_total = row.mem_total;
        self.swap_used += u128::from(row.swap_used);
        self.swap_total = row.swap_total;
        self.rx += u128::from(row.rx_per_sec);
        self.tx += u128::from(row.tx_per_sec);
        self.disk_read += u128::from(row.disk_read_per_sec);
        self.disk_write += u128::from(row.disk_write_per_sec);
        self.load += row.load_one;
    }

    fn finish(&self, resolution: i64) -> HistoryRow {
        let n = self.samples.max(1);
        let avg = |sum: u128| (sum / u128::from(n)) as u64;
        HistoryRow {
            resolution,
            ts: self.start,
            samples: n as i64,
            cpu_avg: round2(self.cpu / n as f64),
            cpu_max: round2(self.cpu_max),
            mem_used: avg(self.mem_used),
            mem_total: self.mem_total,
            swap_used: avg(self.swap_used),
            swap_total: self.swap_total,
            rx_per_sec: avg(self.rx),
            tx_per_sec: avg(self.tx),
            disk_read_per_sec: avg(self.disk_read),
            disk_write_per_sec: avg(self.disk_write),
            load_one: round2(self.load / n as f64),
        }
    }
}

/// The open bucket of every resolution.
#[derive(Debug, Default)]
pub struct Rollups {
    open: [Option<Acc>; RESOLUTIONS.len()],
}

impl Rollups {
    /// Add one live sample; returns the buckets it closed. Unusable samples
    /// (host sampler down) are skipped rather than averaged in as zeros.
    pub fn add(&mut self, point: &SamplePoint) -> Vec<HistoryRow> {
        if point.unavailable {
            return Vec::new();
        }
        let row = HistoryRow::from_point(point);
        let mut done = Vec::new();
        for (slot, resolution) in self.open.iter_mut().zip(RESOLUTIONS) {
            let width_ms = resolution.width_secs * 1000;
            let start = point.ts - point.ts.rem_euclid(width_ms);
            match slot {
                Some(acc) if acc.start == start => {}
                Some(acc) => {
                    done.push(acc.finish(resolution.width_secs));
                    *slot = Some(Acc {
                        start,
                        ..Default::default()
                    });
                }
                None => {
                    *slot = Some(Acc {
                        start,
                        ..Default::default()
                    })
                }
            }
            if let Some(acc) = slot {
                acc.add(&row);
            }
        }
        done
    }
}

/// Write finished buckets (a bucket written twice keeps the newer values).
pub async fn save(pool: &SqlitePool, rows: &[HistoryRow]) -> AppResult<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin().await?;
    for row in rows {
        sqlx::query(
            "INSERT OR REPLACE INTO monitor_history (resolution, ts, samples, cpu_avg, cpu_max, \
             mem_used, mem_total, swap_used, swap_total, rx_per_sec, tx_per_sec, \
             disk_read_per_sec, disk_write_per_sec, load_one) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(row.resolution)
        .bind(row.ts)
        .bind(row.samples)
        .bind(row.cpu_avg)
        .bind(row.cpu_max)
        .bind(to_i64(row.mem_used))
        .bind(to_i64(row.mem_total))
        .bind(to_i64(row.swap_used))
        .bind(to_i64(row.swap_total))
        .bind(to_i64(row.rx_per_sec))
        .bind(to_i64(row.tx_per_sec))
        .bind(to_i64(row.disk_read_per_sec))
        .bind(to_i64(row.disk_write_per_sec))
        .bind(row.load_one)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Delete rows older than their resolution keeps them.
pub async fn prune(pool: &SqlitePool, now_ms: i64) -> AppResult<u64> {
    let mut removed = 0;
    for resolution in RESOLUTIONS {
        removed += sqlx::query("DELETE FROM monitor_history WHERE resolution = ? AND ts < ?")
            .bind(resolution.width_secs)
            .bind(now_ms - resolution.keep_secs * 1000)
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(removed)
}

/// Saved rows of one resolution at or after `since_ms`, oldest first.
pub async fn load(pool: &SqlitePool, width_secs: i64, since_ms: i64) -> AppResult<Vec<HistoryRow>> {
    let rows = sqlx::query(
        "SELECT resolution, ts, samples, cpu_avg, cpu_max, mem_used, mem_total, swap_used, \
         swap_total, rx_per_sec, tx_per_sec, disk_read_per_sec, disk_write_per_sec, load_one \
         FROM monitor_history WHERE resolution = ? AND ts >= ? ORDER BY ts",
    )
    .bind(width_secs)
    .bind(since_ms)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|r| HistoryRow {
            resolution: r.get(0),
            ts: r.get(1),
            samples: r.get(2),
            cpu_avg: r.get(3),
            cpu_max: r.get(4),
            mem_used: from_i64(r.get(5)),
            mem_total: from_i64(r.get(6)),
            swap_used: from_i64(r.get(7)),
            swap_total: from_i64(r.get(8)),
            rx_per_sec: from_i64(r.get(9)),
            tx_per_sec: from_i64(r.get(10)),
            disk_read_per_sec: from_i64(r.get(11)),
            disk_write_per_sec: from_i64(r.get(12)),
            load_one: r.get(13),
        })
        .collect())
}

/// Merge neighbouring rows so at most `points` remain: averages, the CPU
/// peak kept as the largest peak.
pub fn downsample(rows: &[HistoryRow], points: usize) -> Vec<HistoryRow> {
    let points = points.max(1);
    if rows.len() <= points {
        return rows.to_vec();
    }
    let group = rows.len().div_ceil(points);
    rows.chunks(group)
        .map(|chunk| {
            let mut acc = Acc {
                start: chunk[0].ts,
                ..Default::default()
            };
            for row in chunk {
                acc.add(row);
            }
            acc.finish(chunk[0].resolution)
        })
        .collect()
}

/// One row as a point of `metric`'s series (the same fields as the live
/// series, plus `max` for CPU).
pub fn point_json(metric: &str, row: &HistoryRow) -> Value {
    match metric {
        "cpu" => json!({
            "ts": row.ts,
            "value": round2(row.cpu_avg),
            "max": round2(row.cpu_max),
            "load": row.load_one,
        }),
        "mem" => json!({
            "ts": row.ts,
            "value": round2(percent(row.mem_used, row.mem_total)),
            "usedBytes": row.mem_used,
            "totalBytes": row.mem_total,
            "swapUsedBytes": row.swap_used,
            "swapTotalBytes": row.swap_total,
        }),
        "net" => json!({
            "ts": row.ts,
            "value": row.rx_per_sec.saturating_add(row.tx_per_sec),
            "rxBytesPerSec": row.rx_per_sec,
            "txBytesPerSec": row.tx_per_sec,
        }),
        _ => json!({
            "ts": row.ts,
            "value": row.disk_read_per_sec.saturating_add(row.disk_write_per_sec),
            "readBytesPerSec": row.disk_read_per_sec,
            "writeBytesPerSec": row.disk_write_per_sec,
        }),
    }
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn from_i64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ts: i64, cpu: f32) -> SamplePoint {
        SamplePoint {
            ts,
            cpu_percent: cpu,
            mem_used: 100,
            mem_total: 1000,
            rx_per_sec: 10,
            tx_per_sec: 20,
            disk_read_per_sec: 4,
            disk_write_per_sec: 8,
            load_one: 1.0,
            ..Default::default()
        }
    }

    #[test]
    fn ranges_parse_and_pick_a_resolution() {
        assert_eq!(Range::parse(None), Some(Range::Live));
        assert_eq!(Range::parse(Some("24h")), Some(Range::Day));
        assert_eq!(Range::parse(Some("7D")), Some(Range::Week));
        assert_eq!(Range::parse(Some("30d")), Some(Range::Month));
        assert_eq!(Range::parse(Some("1y")), None);
        assert_eq!(Range::Day.width_secs(), 60);
        assert_eq!(Range::Week.width_secs(), 900);
        assert_eq!(Range::Month.width_secs(), 3600);
        // Every range has rows kept at least as long as it reaches back.
        for range in [Range::Hour, Range::Day, Range::Week, Range::Month] {
            let resolution = RESOLUTIONS
                .iter()
                .find(|r| r.width_secs == range.width_secs())
                .unwrap();
            assert!(resolution.keep_secs >= range.span_secs(), "{range:?}");
        }
    }

    #[test]
    fn rollups_close_a_bucket_when_the_next_one_starts() {
        let mut rollups = Rollups::default();
        // Three samples in the first minute, then one in the next.
        assert!(rollups.add(&sample(0, 10.0)).is_empty());
        assert!(rollups.add(&sample(20_000, 20.0)).is_empty());
        let mut busy = sample(40_000, 60.0);
        busy.mem_used = 400;
        assert!(rollups.add(&busy).is_empty());
        let done = rollups.add(&sample(60_000, 0.0));
        assert_eq!(done.len(), 1, "only the minute closed");
        let minute = &done[0];
        assert_eq!(minute.resolution, 60);
        assert_eq!(minute.ts, 0);
        assert_eq!(minute.samples, 3);
        assert_eq!(minute.cpu_avg, 30.0);
        assert_eq!(minute.cpu_max, 60.0);
        assert_eq!(minute.mem_used, 200);
        assert_eq!(minute.disk_write_per_sec, 8);

        // Unusable samples are skipped.
        let mut broken = sample(70_000, 99.0);
        broken.unavailable = true;
        assert!(rollups.add(&broken).is_empty());

        // An hour later the 15-minute and hour buckets close too.
        let done = rollups.add(&sample(3_600_000, 5.0));
        let widths: Vec<i64> = done.iter().map(|r| r.resolution).collect();
        assert_eq!(widths, vec![60, 900, 3600]);
        let hour = done.iter().find(|r| r.resolution == 3600).unwrap();
        assert_eq!(hour.samples, 4);
        assert_eq!(hour.cpu_avg, 22.5);
        assert_eq!(hour.cpu_max, 60.0);
    }

    #[test]
    fn downsampling_keeps_peaks() {
        let rows: Vec<HistoryRow> = (0..10)
            .map(|i| HistoryRow {
                resolution: 60,
                ts: i * 60_000,
                samples: 1,
                cpu_avg: i as f64,
                cpu_max: if i == 3 { 90.0 } else { i as f64 },
                ..Default::default()
            })
            .collect();
        let out = downsample(&rows, 5);
        assert_eq!(out.len(), 5);
        assert_eq!(out[0].ts, 0);
        assert_eq!(out[1].ts, 120_000);
        assert_eq!(out[1].cpu_avg, 2.5);
        assert_eq!(out[1].cpu_max, 90.0);
        assert_eq!(downsample(&rows, 50).len(), 10);
    }

    #[test]
    fn points_have_the_metric_fields() {
        let row = HistoryRow::from_point(&sample(1, 12.5));
        assert_eq!(point_json("cpu", &row)["max"], 12.5);
        assert_eq!(point_json("mem", &row)["value"], 10.0);
        assert_eq!(point_json("net", &row)["value"], 30);
        assert_eq!(point_json("io", &row)["writeBytesPerSec"], 8);
    }

    #[tokio::test]
    async fn saved_rows_load_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let pool = crate::db::connect(&dir.path().join("t.db"), 1)
            .await
            .unwrap();
        let now = 100 * 86_400_000_i64;
        let rows = vec![
            HistoryRow {
                resolution: 60,
                ts: now - 30 * 3600 * 1000, // older than 26 h
                samples: 1,
                ..Default::default()
            },
            HistoryRow {
                resolution: 60,
                ts: now - 60_000,
                samples: 12,
                cpu_avg: 7.0,
                mem_used: u64::MAX, // saturates rather than wrapping
                ..Default::default()
            },
            HistoryRow {
                resolution: 3600,
                ts: now - 30 * 3600 * 1000,
                samples: 720,
                ..Default::default()
            },
        ];
        save(&pool, &rows).await.unwrap();
        // Writing a bucket again replaces it.
        save(&pool, &rows[1..2]).await.unwrap();
        assert_eq!(load(&pool, 60, 0).await.unwrap().len(), 2);
        assert_eq!(prune(&pool, now).await.unwrap(), 1);
        let minutes = load(&pool, 60, 0).await.unwrap();
        assert_eq!(minutes.len(), 1);
        assert_eq!(minutes[0].samples, 12);
        assert_eq!(minutes[0].cpu_avg, 7.0);
        assert_eq!(minutes[0].mem_used, i64::MAX as u64);
        assert_eq!(load(&pool, 3600, 0).await.unwrap().len(), 1, "hours kept");
        assert!(load(&pool, 60, now).await.unwrap().is_empty());
    }
}
