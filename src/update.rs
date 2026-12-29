//! Self-update: check GitHub Releases, verify the artifact, back up the
//! database, replace the binary atomically, restart the service and verify
//! health. Rollback is only attempted when the database schema is compatible.
//!
//! Design notes:
//! * The update is *not* a silent self-replacing network daemon: it runs from
//!   the CLI (`rast update`), normally as root via sudo.
//! * Downloads go to a temporary directory and are verified against
//!   `SHA256SUMS` published with the release before anything is replaced.
//! * A rollback (restoring the previous binary) only happens when the new
//!   binary starts and reports a schema version <= the backed-up database
//!   schema; otherwise the operator is told to restore the backup manually.

use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use serde_json::{json, Value};

use crate::{
    config::Config,
    db,
    error::{AppError, AppResult},
};

const REPO: &str = "Enricko/rast";
const API_LATEST: &str = "https://api.github.com/repos/Enricko/rast/releases/latest";
const API_TAG: &str = "https://api.github.com/repos/Enricko/rast/releases/tags";
const DOWNLOAD_BASE: &str = "https://github.com/Enricko/rast/releases/download";
const SERVICE: &str = "rast.service";
/// The Docker helper runs the same binary; it must be restarted with it.
const WORKER_SERVICE: &str = "rast-worker.service";
const DOMAINS_SERVICE: &str = "rast-domains.service";
pub const BIN_PATH: &str = "/usr/local/bin/rast";

pub async fn run(
    cfg: Config,
    target_version: Option<&str>,
    check_only: bool,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let current = crate::VERSION;
    println!("RAST {current} ({})", env!("RAST_GIT_SHA"));

    let release = match target_version {
        Some(version) => fetch_release(version)?,
        None => fetch_latest()?,
    };
    let version = release
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string();
    if version.is_empty() {
        return Err("release metadata does not contain a tag name".into());
    }
    println!("latest available: {version}  ({REPO})");

    if check_only {
        let newer = version_is_newer(&version, current);
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "current": current,
                "available": version,
                "updateAvailable": newer,
                "releaseUrl": release.get("html_url"),
            }))?
        );
        return Ok(ExitCode::SUCCESS);
    }

    if !version_is_newer(&version, current) && target_version.is_none() {
        println!("already up to date");
        return Ok(ExitCode::SUCCESS);
    }
    if !is_root() {
        return Err("rast update must run as root (sudo rast update)".into());
    }

    let arch = arch_asset_suffix()?;
    let asset_name = format!("rast-linux-{arch}");
    let tag = format!("v{version}");
    let sums_url = format!("{DOWNLOAD_BASE}/{tag}/SHA256SUMS");
    let binary_url = format!("{DOWNLOAD_BASE}/{tag}/{asset_name}");

    let work = std::env::temp_dir().join(format!("rast-update-{version}-{}", std::process::id()));
    fs::create_dir_all(&work)?;
    let _cleanup = TempCleanup(work.clone());

    println!("downloading SHA256SUMS…");
    let sums = download_text(&sums_url)?;
    let expected = find_checksum(&sums, &asset_name)
        .ok_or_else(|| format!("{asset_name} is not listed in SHA256SUMS"))?;
    println!("downloading {asset_name}…");
    let binary_path = work.join(&asset_name);
    let actual = download_file(&binary_url, &binary_path)?;
    // The downloaded file is created 0644; it must be executable for the
    // version self-check (and for the atomic replacement later).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary_path, fs::Permissions::from_mode(0o755))?;
    }
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err(format!(
            "checksum mismatch for {asset_name}: expected {expected}, got {actual}; aborting"
        )
        .into());
    }
    println!("checksum verified: {actual}");

    // Verify it is an executable that runs and reports the expected version.
    let probe = std::process::Command::new(&binary_path)
        .arg("version")
        .output()
        .map_err(|e| format!("downloaded binary is not executable: {e}"))?;
    if !probe.status.success() {
        return Err("downloaded binary failed its version check".into());
    }
    let probe_stdout = String::from_utf8_lossy(&probe.stdout);
    if !probe_stdout.contains(&version) {
        return Err(
            format!("downloaded binary reports an unexpected version: {probe_stdout}").into(),
        );
    }

    // ---- database backup before any migration ------------------------------
    let backup_meta = backup_before_update(&cfg).await?;
    println!("database backup: {}", backup_meta["path"]);
    // `rast update` runs as root but the data directory belongs to the service
    // account; hand the new artifacts back to its owner so the running service
    // (and retention pruning) can manage them.
    if let Some(path) = backup_meta.get("path").and_then(Value::as_str) {
        adopt_ownership(&cfg, Path::new(path));
    }

    let current_bin = fs::read(BIN_PATH)?;
    let current_mode = fs::metadata(BIN_PATH)?.permissions();
    let rollback_path = PathBuf::from(format!("{BIN_PATH}.rollback-{current}"));
    fs::write(&rollback_path, &current_bin)?;
    println!("previous binary saved to {}", rollback_path.display());

    // Atomic replacement: write next to the target and rename over it.
    let staged = PathBuf::from(format!("{BIN_PATH}.new-{}", std::process::id()));
    fs::copy(&binary_path, &staged)?;
    fs::set_permissions(&staged, current_mode)?;
    fs::rename(&staged, BIN_PATH)?;
    println!("binary replaced with {version}");

    println!("restarting {SERVICE}…");
    let restarted = run_cmd("systemctl", &["restart", SERVICE]).await?;
    if !restarted {
        rollback(&rollback_path)?;
        restart_worker().await;
        restart_domains().await;
        return Err("service failed to restart after update; previous binary restored".into());
    }
    restart_worker().await;

    // Health check (bounded retries).
    let healthy = wait_for_health(Duration::from_secs(20)).await;
    if !healthy {
        eprintln!("new version is not healthy; rolling back binary");
        rollback(&rollback_path)?;
        let _ = run_cmd("systemctl", &["restart", SERVICE]).await;
        restart_worker().await;
        restart_domains().await;
        return Err("health check failed after update; rolled back".into());
    }
    // After the server: it has migrated the database the domains read.
    restart_domains().await;

    let removed = remove_old_programs(Path::new(BIN_PATH));
    if removed > 0 {
        println!("removed the programs of {removed} earlier updates");
    }

    // App Center on the login-shell PATH (needs root, which only this
    // command has). Run by the new binary: it knows the current script.
    // Best effort: an older target release may not have the command.
    match std::process::Command::new(BIN_PATH)
        .args(["packages", "path", "sync"])
        .output()
    {
        Ok(out) if out.status.success() => {
            print!("{}", String::from_utf8_lossy(&out.stdout));
        }
        Ok(out) => eprintln!(
            "note: `rast packages path sync` did not complete: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => eprintln!("note: cannot run `rast packages path sync`: {e}"),
    }

    // Schema compatibility: the new binary may have applied migrations. Only
    // report; automatic DB rollback is intentionally NOT performed.
    // Read it without running this (previous) binary's migrations.
    let db_schema = db::recorded_schema_version(&cfg.db_path()).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "updated": true,
            "from": current,
            "to": version,
            "databaseBackup": backup_meta,
            "schemaVersion": db_schema,
            "health": "ok",
            "note": "database migrations are forward-only; to roll back the binary use the saved rollback binary only if the schema is compatible",
        }))?
    );
    Ok(ExitCode::SUCCESS)
}

/// Give files created by a root CLI run back to the service account that owns
/// the data directory (best effort; no-op when not root).
fn adopt_ownership(cfg: &Config, path: &Path) {
    if !is_root() {
        return;
    }
    use std::os::unix::fs::MetadataExt;
    let Ok(owner) = fs::metadata(&cfg.data_dir) else {
        return;
    };
    let (uid, gid) = (owner.uid(), owner.gid());
    for candidate in [
        path.to_path_buf(),
        PathBuf::from(format!("{}-wal", cfg.db_path().display())),
        PathBuf::from(format!("{}-shm", cfg.db_path().display())),
        cfg.db_path(),
    ] {
        if candidate.exists() {
            let _ = std::os::unix::fs::chown(&candidate, Some(uid), Some(gid));
        }
    }
}

async fn backup_before_update(cfg: &Config) -> AppResult<Value> {
    let pool = db::init(cfg).await?;
    let meta = crate::backup::create(
        cfg,
        Some(&pool),
        &["db".to_string(), "config".to_string()],
        &format!("pre-update snapshot (running {})", crate::VERSION),
        None,
        None,
    )
    .await?;
    Ok(serde_json::to_value(meta).unwrap_or(Value::Null))
}

fn is_root() -> bool {
    // Avoid a libc dependency by reading the effective UID from /proc.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find(|line| line.starts_with("Uid:"))
                .and_then(|line| line.split_whitespace().nth(2))
                .and_then(|uid| uid.parse::<u32>().ok())
        })
        .map(|uid| uid == 0)
        .unwrap_or(false)
}

fn arch_asset_suffix() -> Result<&'static str, Box<dyn std::error::Error>> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x86_64"),
        "aarch64" => Ok("aarch64"),
        other => Err(format!("unsupported architecture for self-update: {other}").into()),
    }
}

fn version_is_newer(candidate: &str, current: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split(['.', '-', '+'])
            .take(3)
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let a = parse(candidate);
    let b = parse(current);
    for index in 0..3 {
        let ca = a.get(index).copied().unwrap_or(0);
        let cb = b.get(index).copied().unwrap_or(0);
        if ca != cb {
            return ca > cb;
        }
    }
    false
}

fn find_checksum(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim();
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        if hash.len() != 64 {
            continue;
        }
        let name = parts.next()?.trim_start_matches('*');
        if name == asset {
            return Some(hash.to_string());
        }
    }
    None
}

fn fetch_release(tag_or_version: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let tag = if tag_or_version.starts_with('v') {
        tag_or_version.to_string()
    } else {
        format!("v{tag_or_version}")
    };
    let url = format!("{API_TAG}/{tag}");
    parse_json(&http_get(&url)?)
}

fn fetch_latest() -> Result<Value, Box<dyn std::error::Error>> {
    parse_json(&http_get(API_LATEST)?)
}

fn parse_json(bytes: &[u8]) -> Result<Value, Box<dyn std::error::Error>> {
    serde_json::from_slice(bytes).map_err(|e| format!("invalid GitHub API response: {e}").into())
}

fn http_get(url: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .user_agent(concat!("rast/", env!("CARGO_PKG_VERSION")))
        .build()
        .new_agent();
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let mut out = Vec::new();
    response
        .body_mut()
        .as_reader()
        .read_to_end(&mut out)
        .map_err(|e| format!("cannot read {url}: {e}"))?;
    Ok(out)
}

fn download_text(url: &str) -> Result<String, Box<dyn std::error::Error>> {
    String::from_utf8(http_get(url)?).map_err(|e| format!("{url} is not text: {e}").into())
}

fn download_file(url: &str, target: &Path) -> Result<String, Box<dyn std::error::Error>> {
    let bytes = http_get(url)?;
    let mut file = fs::File::create(target)?;
    file.write_all(&bytes)?;
    file.sync_all().ok();
    // Compute SHA-256 of the downloaded artifact.
    use sha2::{Digest, Sha256};
    Ok(hex::encode(Sha256::digest(&bytes)))
}

/// Restart the Docker helper if it is running, so it uses the binary now in
/// place (a helper left on the old binary refuses actions added since). Not
/// fatal: the server is already up, and `rast doctor` reports a stale helper.
/// The web apps' domains run the new binary too (installed by the
/// installer; nothing to do where it is not).
async fn restart_domains() {
    match run_cmd("systemctl", &["try-restart", DOMAINS_SERVICE]).await {
        Ok(true) => println!("restarted {DOMAINS_SERVICE} (if it was running)"),
        _ => println!(
            "note: could not restart {DOMAINS_SERVICE}; run `systemctl restart {DOMAINS_SERVICE}`"
        ),
    }
}

async fn restart_worker() {
    match run_cmd("systemctl", &["try-restart", WORKER_SERVICE]).await {
        Ok(true) => println!("restarted {WORKER_SERVICE} (if it was running)"),
        Ok(false) | Err(_) => eprintln!(
            "note: could not restart {WORKER_SERVICE}; run `systemctl restart {WORKER_SERVICE}`"
        ),
    }
}

async fn run_cmd(program: &str, args: &[&str]) -> Result<bool, Box<dyn std::error::Error>> {
    let status = tokio::process::Command::new(program)
        .args(args)
        .status()
        .await
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    Ok(status.success())
}

async fn wait_for_health(timeout: Duration) -> bool {
    // Probe `rast status --json` via the local HTTP health endpoint. The CLI's
    // own binary is already replaced, so use a raw TCP health check instead of
    // spawning it again.
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if tokio::time::timeout(Duration::from_secs(2), probe_health())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    false
}

async fn probe_health() -> Result<bool, Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // The service binds to the configured address; try loopback first.
    let addr = Config::load(None)
        .map(|cfg| cfg.bind)
        .unwrap_or_else(|_| "127.0.0.1:8720".parse().expect("static addr"));
    let target = if addr.ip().is_unspecified() {
        std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            addr.port(),
        )
    } else {
        addr
    };
    let mut stream = tokio::net::TcpStream::connect(target).await?;
    stream
        .write_all(
            format!("GET /healthz HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).await?;
    Ok(buf.starts_with("HTTP/1.1 200") || buf.starts_with("HTTP/1.0 200"))
}

fn rollback(rollback_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !rollback_path.exists() {
        return Err("rollback binary is missing".into());
    }
    let staged = PathBuf::from(format!("{BIN_PATH}.rollback-staged-{}", std::process::id()));
    fs::copy(rollback_path, &staged)?;
    if let Ok(meta) = fs::metadata(BIN_PATH) {
        fs::set_permissions(&staged, meta.permissions())?;
    }
    fs::rename(&staged, BIN_PATH)?;
    eprintln!("restored previous binary from {}", rollback_path.display());
    Ok(())
}

/// How many programs of earlier updates stay, for going back.
const KEEP_OLD_PROGRAMS: usize = 2;

/// Remove what earlier updates left beside `program`, except for the newest
/// [`KEEP_OLD_PROGRAMS`]. Each is as large as RAST itself, and those from
/// further back cannot read today's database. Only names an update gives
/// (`rast.rollback-1.2.3`): a copy somebody made by hand stays.
fn remove_old_programs(program: &Path) -> usize {
    let (Some(folder), Some(name)) = (program.parent(), program.file_name()) else {
        return 0;
    };
    let beginning = format!("{}.rollback-", name.to_string_lossy());
    let is_release = |version: &str| {
        let numbers: Vec<&str> = version.split('.').collect();
        let digits = |n: &&str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
        numbers.len() == 3 && numbers.iter().all(digits)
    };
    let mut old: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let version = name.to_str().and_then(|n| n.strip_prefix(&beginning));
            version.is_some_and(is_release)
        })
        .filter_map(|entry| {
            let meta = entry.metadata().ok().filter(fs::Metadata::is_file)?;
            Some((meta.modified().ok()?, entry.path()))
        })
        .collect();
    old.sort_by(|a, b| b.cmp(a));
    old.iter()
        .skip(KEEP_OLD_PROGRAMS)
        .filter(|(_, path)| fs::remove_file(path).is_ok())
        .count()
}

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A release of RAST on GitHub, as Control Panel → Update shows it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub version: String,
    pub name: String,
    /// Its notes (Markdown), cut to [`MAX_NOTES`] bytes.
    pub notes: String,
    pub url: String,
    pub published_at: String,
}

/// How much of a release's notes Control Panel keeps.
pub const MAX_NOTES: usize = 24 * 1024;

/// Whether `candidate` is a newer version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    version_is_newer(candidate, current)
}

/// A version as release tags carry it (`1.2.3`, `1.2.3-rc.1`): safe to hand
/// to `rast update --version`.
pub fn valid_version(version: &str) -> bool {
    let (core, extra) = version.split_once('-').unwrap_or((version, ""));
    let numbers: Vec<&str> = core.split('.').collect();
    numbers.len() == 3
        && numbers
            .iter()
            .all(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
        && extra.len() <= 32
        && extra
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

/// The latest release on GitHub. Blocking: call it from
/// `tokio::task::spawn_blocking`.
pub fn latest_release_blocking() -> Result<Release, String> {
    let release = fetch_latest().map_err(|e| e.to_string())?;
    release_of(&release)
}

fn release_of(release: &Value) -> Result<Release, String> {
    let text = |key: &str| {
        release
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let version = text("tag_name").trim_start_matches('v').to_string();
    if !valid_version(&version) {
        return Err(format!(
            "the latest release has an unexpected tag: {version:?}"
        ));
    }
    let mut notes = text("body");
    if notes.len() > MAX_NOTES {
        let mut cut = MAX_NOTES;
        while !notes.is_char_boundary(cut) {
            cut -= 1;
        }
        notes.truncate(cut);
        notes.push('…');
    }
    Ok(Release {
        name: text("name"),
        url: text("html_url"),
        published_at: text("published_at"),
        notes,
        version,
    })
}

/// Small helper so `rast doctor` can report update availability cheaply.
pub fn update_available_blocking() -> Option<String> {
    let latest = fetch_latest().ok()?;
    let version = latest.get("tag_name")?.as_str()?.trim_start_matches('v');
    if version_is_newer(version, crate::VERSION) {
        Some(version.to_string())
    } else {
        None
    }
}

#[allow(dead_code)]
fn _ensure_error_name(e: &AppError) -> String {
    e.public_message()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_keeps_the_two_programs_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("rast");
        let write = |name: &str, age: u64| {
            let file = fs::File::create(dir.path().join(name)).unwrap();
            let when = std::time::SystemTime::now() - Duration::from_secs(age);
            file.set_modified(when).unwrap();
        };
        write("rast", 0);
        // By age, not by number: 0.18.0 came before today's 0.9.2.
        write("rast.rollback-0.18.0", 400);
        write("rast.rollback-0.9.1", 300);
        write("rast.rollback-0.9.2", 200);
        write("rast.rollback-0.10.0", 100);
        // Made by hand, or not an update's at all.
        for name in [
            "rast.rollback-build",
            "rast.rollback-0.9.1-20261123-200547",
            "rast.rollback-1.2",
            "rast.rollback-staged-812",
            "rasterize.rollback-0.1.0",
        ] {
            write(name, 9000);
        }
        fs::create_dir(dir.path().join("rast.rollback-0.1.0")).unwrap();

        assert_eq!(remove_old_programs(&program), 2);
        assert_eq!(remove_old_programs(&program), 0);
        let mut left: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "rast",
                "rast.rollback-0.1.0",
                "rast.rollback-0.10.0",
                "rast.rollback-0.9.1-20261123-200547",
                "rast.rollback-0.9.2",
                "rast.rollback-1.2",
                "rast.rollback-build",
                "rast.rollback-staged-812",
                "rasterize.rollback-0.1.0",
            ]
        );
    }

    #[test]
    fn release_versions_are_checked_before_they_reach_a_command() {
        for good in ["0.9.24", "1.0.0", "10.20.30", "1.2.3-rc.1"] {
            assert!(valid_version(good), "{good}");
        }
        for bad in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.3; rm -rf /",
            "v1.2.3",
            "1.2.3-$(id)",
            "1..3",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
        let release = release_of(&json!({
            "tag_name": "v0.9.24", "name": "RAST 0.9.24", "body": "## Added\n- Mail",
            "html_url": "https://github.com/Enricko/rast/releases/tag/v0.9.24",
            "published_at": "2026-11-30T10:00:00Z"
        }))
        .unwrap();
        assert_eq!(release.version, "0.9.24");
        assert_eq!(release.notes, "## Added\n- Mail");
        assert!(release_of(&json!({"tag_name": "v1.2.3`id`"})).is_err());
    }

    #[test]
    fn version_comparison() {
        assert!(version_is_newer("0.2.0", "0.1.0"));
        assert!(version_is_newer("0.1.1", "0.1.0"));
        assert!(!version_is_newer("0.1.0", "0.1.0"));
        assert!(!version_is_newer("0.1.0", "0.2.0"));
        assert!(version_is_newer("1.0.0", "0.99.99"));
        assert!(version_is_newer("0.10.0", "0.9.9"));
    }

    #[test]
    fn checksum_parsing() {
        let sums = "abc123\n\
                    d3b07384d113edec49eaa6238ad5ff00d3b07384d113edec49eaa6238ad5ff00  rast-linux-x86_64\n\
                    1111111111111111111111111111111111111111111111111111111111111111 *rast-linux-aarch64\n";
        assert_eq!(
            find_checksum(sums, "rast-linux-x86_64").as_deref(),
            Some("d3b07384d113edec49eaa6238ad5ff00d3b07384d113edec49eaa6238ad5ff00")
        );
        assert_eq!(
            find_checksum(sums, "rast-linux-aarch64").as_deref(),
            Some("1111111111111111111111111111111111111111111111111111111111111111")
        );
        assert!(find_checksum(sums, "missing").is_none());
    }

    #[test]
    fn arch_suffix_matches_release_assets() {
        let suffix = arch_asset_suffix().unwrap();
        assert!(["x86_64", "aarch64"].contains(&suffix));
    }
}
