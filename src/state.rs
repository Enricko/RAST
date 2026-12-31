//! Shared application state handed to every handler.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use sqlx::SqlitePool;

use crate::{
    auth::rate_limit::RateLimiter,
    config::Config,
    db,
    error::{AppError, AppResult},
    events::EventBus,
    jobs::JobManager,
    secrets::Secrets,
};

/// Everything a request handler may need. Cheap to clone (all fields are `Arc`
/// or pool handles).
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: SqlitePool,
    pub secrets: Arc<Secrets>,
    pub events: EventBus,
    pub jobs: Arc<JobManager>,
    pub monitor: Arc<crate::monitor::Monitor>,
    pub storage: Arc<crate::storage::Storage>,
    pub docker: Arc<crate::docker::DockerManager>,
    pub packages: Arc<crate::packages::PackageManager>,
    /// Package Center apps RAST runs (see `crate::apphost`).
    pub apps: crate::apphost::AppHost,
    /// Web Apps: deployed projects and their containers.
    pub studio: Arc<crate::studio::StudioManager>,
    /// Mail's queue, fetcher and SMTP server.
    pub mail: crate::mail::Runtime,
    /// Server alerts: the rules' memory and how the last messages went.
    pub alerts: crate::alerts::Runtime,
    /// Overload protection: what the guard of this server does.
    pub overload: crate::overload::Runtime,
    pub started_at: i64,
    pub login_ip_limiter: Arc<RateLimiter>,
    pub login_user_limiter: Arc<RateLimiter>,
    /// The account's open desktop pages, for app packages' requests to the
    /// person's own app windows (host API 10).
    pub desk: Arc<crate::api::desktop_requests::Desk>,
    /// The accounts' desktop sessions, and their pages that are open at the
    /// same time.
    pub together: Arc<crate::together::Together>,
    /// The server's hardware and the codecs its devices confirmed.
    pub hardware: Arc<crate::hardware::Hardware>,
    /// The browser sessions apps start through the root helper.
    pub sessions: Arc<crate::sessions::service::Sessions>,
    /// VS Code workspaces (the code-server package; `crate::codeserver`).
    pub code: Arc<crate::codeserver::Workspaces>,
    /// Serializes RAST Circuit Studio operations within one account only.
    pub(crate) circuit: Arc<crate::circuit::Accounts>,
    /// Android phones (the android-emulator package), run the same way.
    pub phones: Arc<crate::codeserver::Workspaces>,
    /// The administrators whose phpMyAdmin is open on the server's own MySQL.
    pub doors: Arc<crate::server_mysql::phpmyadmin::Doors>,
    /// The accounts' MySQL servers (the mysql package), run the same way.
    pub mysql: Arc<crate::codeserver::Workspaces>,
    /// phpMyAdmin for them (the phpmyadmin package), run the same way.
    pub phpmyadmin: Arc<crate::codeserver::Workspaces>,
    /// RAST DB Studio for each account's own databases
    /// ([`crate::codeserver::DB_STUDIO`]).
    pub dbstudio: Arc<crate::codeserver::Workspaces>,
    /// The server side of the accounts' RAST Code
    /// ([`crate::codeserver::EDITOR`]).
    pub editor: Arc<crate::codeserver::Workspaces>,
    /// RAST's command line in the accounts' workspaces.
    pub cli: Arc<crate::cli::Cli>,
}

impl AppState {
    /// Build the full state: directories, database, secrets, subsystems.
    pub async fn new(config: Config) -> AppResult<Self> {
        config
            .ensure_dirs()
            .map_err(|e| AppError::internal(format!("cannot create directories: {e}")))?;
        let db = db::init(&config).await?;
        let secrets = Secrets::load_or_create(&config.secret_path())
            .map_err(|e| AppError::internal(format!("cannot load server secrets: {e}")))?;
        let events = EventBus::new();
        let jobs = JobManager::new(db.clone(), events.clone(), config.job_concurrency);
        jobs.recover_stale().await?;

        crate::backup::schedule::ensure_default(&db).await?;

        let monitor = crate::monitor::Monitor::new(&config)?;
        let storage = Arc::new(
            crate::storage::Storage::new(&config)
                .map_err(|e| AppError::internal(format!("cannot initialise storage: {e}")))?,
        );
        crate::storage::quota::release_all(&db).await?;
        let docker = crate::docker::DockerManager::new(&config);

        let config_worker_socket = config.worker_socket.clone();
        let config = Arc::new(config);
        let packages = crate::packages::PackageManager::new(
            config.clone(),
            db.clone(),
            events.clone(),
            jobs.clone(),
        );
        packages.attach_docker(docker.clone());
        // Restores the catalog check state and starts the periodic checker.
        packages.start().await;
        // The server's ID, made at the first start (see `server_id`).
        if let Err(error) = crate::server_id::get(&db).await {
            tracing::warn!(%error, "cannot keep the server's ID");
        }
        // Background maintenance: retention + session cleanup + monitor sampling.
        spawn_maintenance(
            db.clone(),
            monitor.clone(),
            events.clone(),
            config.monitor_interval_secs,
            storage.clone(),
            config.clone(),
        );
        // Files that were cut off before they were finished.
        crate::storage::leftovers::spawn(storage.clone(), config.clone());
        // Scheduled backups (disabled until the operator enables them).
        crate::backup::schedule::spawn(db.clone(), config.clone(), jobs.clone(), events.clone());
        // Realtime filesystem watcher (external File Station changes).
        storage.show_through(crate::realtime::watch::spawn(
            &config,
            db.clone(),
            events.clone(),
        ));
        // Realtime container/application reconciler (external Docker changes).
        crate::docker::reconcile::spawn(&config, db.clone(), docker.clone(), events.clone());
        // Docker's own change stream: outside changes reach Applications at once.
        crate::docker::watch::spawn(docker.clone(), events.clone());
        // Terminal: end shells of accounts that lost access to them.
        crate::sandbox::spawn_access_sweeper(db.clone(), config.clone());
        let secrets = Arc::new(secrets);

        let hardware = crate::hardware::Hardware::new(db.clone(), events.clone());
        // The broker reads the GPU sampler's cache; uninstalls revoke grants.
        hardware.attach_sampler(monitor.gpu(), config.monitor_interval_secs);
        hardware.set_data_dir(config.data_dir.clone());
        packages.attach_hardware(hardware.clone());
        let apps = crate::apphost::AppHost::new();
        hardware.attach_apps(&apps);
        let sessions = crate::sessions::service::Sessions::new(
            db.clone(),
            events.clone(),
            hardware.clone(),
            config.data_dir.clone(),
        );
        // Shared with `rast domains`, which answers on the same port.
        let probe_answer = crate::studio::domains::shared_probe_answer(&db).await;
        let state = Self {
            config,
            db,
            secrets,
            events,
            jobs,
            monitor,
            storage,
            docker,
            packages,
            apps,
            studio: crate::studio::StudioManager::new(&config_worker_socket, probe_answer),
            started_at: now_ms(),
            login_ip_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(300))),
            login_user_limiter: Arc::new(RateLimiter::new(10, Duration::from_secs(900))),
            mail: crate::mail::Runtime::default(),
            alerts: crate::alerts::Runtime::default(),
            overload: crate::overload::Runtime::default(),
            desk: Arc::default(),
            together: Arc::default(),
            hardware,
            sessions,
            circuit: Arc::default(),
            code: crate::codeserver::Workspaces::new(
                &crate::codeserver::CODE,
                &config_worker_socket,
            ),
            phones: crate::codeserver::Workspaces::new(
                &crate::codeserver::PHONE,
                &config_worker_socket,
            ),
            doors: Arc::default(),
            mysql: crate::codeserver::Workspaces::new(
                &crate::codeserver::MYSQL,
                &config_worker_socket,
            ),
            phpmyadmin: crate::codeserver::Workspaces::new(
                &crate::codeserver::PHPMYADMIN,
                &config_worker_socket,
            ),
            dbstudio: crate::codeserver::Workspaces::new(
                &crate::codeserver::DB_STUDIO,
                &config_worker_socket,
            ),
            editor: crate::codeserver::Workspaces::new(
                &crate::codeserver::EDITOR,
                &config_worker_socket,
            ),
            cli: Arc::default(),
        };
        // Mail: the delivery queue, the fetcher and (when on) the SMTP server.
        crate::mail::start(&state);
        // Alerts: disks, CPU, memory and containers, checked in the background.
        crate::alerts::spawn(&state);
        // VS Code: stop idle workspaces and those of accounts without access.
        crate::codeserver::workspaces::spawn_reapers(&state);
        crate::circuit::spawn_reaper(&state);
        // Web Apps: deploys that a restart ended, containers nobody needs.
        {
            let state = state.clone();
            tokio::spawn(async move { crate::studio::deploy::recover(&state).await });
        }
        crate::studio::mysql::spawn_sockets(&state);
        // phpMyAdmin goes on while RAST restarts: so does its way to the
        // server's own MySQL.
        {
            let state = state.clone();
            tokio::spawn(async move { state.doors.restore(&state).await });
        }
        Ok(state)
    }

    pub fn version(&self) -> &'static str {
        crate::VERSION
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.config.data_dir
    }

    pub fn bind_addr(&self) -> String {
        self.config.bind.to_string()
    }

    /// Public, unauthenticated summary used by `/healthz` and `rast status`.
    pub fn health_summary(&self) -> serde_json::Value {
        serde_json::json!({
            "status": "ok",
            "version": crate::VERSION,
            "uptimeSecs": now_ms().saturating_sub(self.started_at) / 1000,
            "monitorFresh": self.monitor.is_fresh(),
        })
    }
}

/// Spawn the maintenance timer: monitor sampling, retention pruning, session
/// cleanup. The monitor sampler is process-wide, not per browser tab.
fn spawn_maintenance(
    db: SqlitePool,
    monitor: Arc<crate::monitor::Monitor>,
    events: EventBus,
    interval_secs: u64,
    storage: Arc<crate::storage::Storage>,
    config: Arc<Config>,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(1)));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick: u64 = 0;
        loop {
            let in_turn = tokio::select! {
                _ = ticker.tick() => true,
                // Someone opened RAST after a time of nobody looking.
                () = monitor.woken() => false,
            };
            let snapshot = monitor.sample().await;
            // Every open page gets a copy: none is made for nobody.
            if monitor.is_watched() {
                events.publish("monitor", snapshot);
            }
            // Saved 24 h / 7 d / 30 d history: finished buckets, then (hourly)
            // trim rows past their resolution's retention.
            if let Err(e) = monitor.save_history(&db).await {
                tracing::warn!(error = %e, "saving monitor history failed");
            }
            if !in_turn {
                ticker.reset();
                continue;
            }
            tick = tick.wrapping_add(1);
            if tick.is_multiple_of((3600 / interval_secs.max(1)).max(1)) {
                if let Err(e) = crate::monitor::store::prune(&db, now_ms()).await {
                    tracing::warn!(error = %e, "pruning monitor history failed");
                }
            }
            // Every ~5 minutes: prune sessions, old rows and expired trash.
            if tick.is_multiple_of((300 / interval_secs.max(1)).max(1)) {
                if let Err(e) = crate::auth::session::cleanup(&db).await {
                    tracing::warn!(error = %e, "session cleanup failed");
                }
                if let Err(e) = crate::auth::totp::cleanup_expired(&db).await {
                    tracing::warn!(error = %e, "2FA challenge cleanup failed");
                }
                // Uploads nobody goes on with: their parts and their space.
                storage.cleanup_expired_uploads(&db).await;
                if let Err(e) = crate::storage::links::sweep_expired(&db).await {
                    tracing::warn!(error = %e, "expired share link cleanup failed");
                }
                let audit_days = db::get_setting(&db, "auditRetentionDays")
                    .await
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(90);
                if let Err(e) = db::prune_old_rows(&db, audit_days, 30).await {
                    tracing::warn!(error = %e, "retention pruning failed");
                }
                let trash_days = db::get_setting(&db, "trashRetentionDays")
                    .await
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(30);
                match crate::storage::trash::cleanup_all_expired(&db, &storage, trash_days).await {
                    Ok(0) => {}
                    Ok(removed) => tracing::info!(removed, "expired recycle-bin items purged"),
                    Err(e) => tracing::warn!(error = %e, "trash cleanup failed"),
                }
            }
            // Once a week: rebuild per-user storage usage from the filesystem so
            // optimistic quota accounting can never drift permanently.
            let weekly_ticks = (7 * 24 * 3600 / interval_secs.max(1)).max(1);
            if tick > 0 && tick.is_multiple_of(weekly_ticks) {
                match crate::storage::quota::recalculate_all(&db, &storage).await {
                    Ok(users) => tracing::info!(users, "weekly quota recalculation finished"),
                    Err(e) => tracing::warn!(error = %e, "quota recalculation failed"),
                }
            }
            let _ = &config;
        }
    });
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
