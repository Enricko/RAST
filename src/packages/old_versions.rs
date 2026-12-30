//! What updates leave behind.
//!
//! A new version of an app is installed beside the one in use, so a failed
//! update changes nothing and an administrator can go back. RAST keeps the
//! version in use and the one that was in use before it. Without an end to
//! it, a server kept all of them: VS Code alone is 600 MB each.
//!
//! Only apps have old versions: of Node.js or Go several are wanted side by
//! side, and projects name them.
//!
//! RAST looks for them once a day, not right after an update: a window that
//! was open goes on with its files, and going back stays one click. A server
//! that has some when this RAST first starts asks an administrator once, in
//! App Center → Installed; after that they go by themselves there too.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::Serialize;
use serde_json::json;

use super::{
    install,
    service::PackageManager,
    store::{self, ConsumerRow, PackageRow, VersionRow},
    version,
};
use crate::{
    alerts::rules::human_bytes,
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    docker::{
        protocol::{WorkerOp, WorkerRequest},
        DockerError,
    },
    error::{AppError, AppResult},
    jobs::{JobContext, JobSpec},
};

/// `1`: old versions go by themselves; `0`: they wait for an
/// administrator's word.
const SETTING: &str = "packages.removeOldVersions";
const JOB: &str = "package.tidy";
/// The first look after RAST's start, and those after it.
const FIRST: Duration = Duration::from_secs(3600);
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// What App Center shows of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OldVersions {
    pub versions: usize,
    pub bytes: i64,
    /// The apps they belong to, the largest first.
    pub apps: Vec<String>,
    /// The job that removes them, while it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

/// The versions `package` no longer needs: those below the one in use,
/// except for the one to go back to. That is the one in use `before`, and
/// where nobody knows it (RAST 0.15 did not keep it) the newest of them, as
/// long as its files are `there`. A version above the one in use stays, for
/// somebody who went back.
fn old<'a>(
    package: &PackageRow,
    before: Option<&String>,
    versions: &'a [VersionRow],
    consumers: &[ConsumerRow],
    there: impl Fn(&VersionRow) -> bool,
) -> Vec<&'a VersionRow> {
    let mine = || versions.iter().filter(|v| v.package_id == package.id);
    let Some(used) = mine().find(|v| package.default_version.as_ref() == Some(&v.version)) else {
        return Vec::new();
    };
    if used.manifest.package_type != "app" {
        return Vec::new();
    }
    let mut below: Vec<_> = mine()
        .filter(|v| version::compare(&v.version, &used.version).is_lt())
        .collect();
    below.sort_by(|a, b| version::compare(&b.version, &a.version));
    let back = below
        .iter()
        .position(|v| Some(&v.version) == before && there(v))
        .or_else(|| below.iter().position(|v| there(v)));
    below
        .into_iter()
        .enumerate()
        .filter(|(at, v)| {
            Some(*at) != back
                && !consumers
                    .iter()
                    .any(|c| c.package_id == v.package_id && c.version.as_ref() == Some(&v.version))
        })
        .map(|(_, v)| v)
        .collect()
}

/// How a look went.
#[derive(Debug, Default, PartialEq)]
struct Tidied {
    removed: usize,
    bytes: i64,
    /// Apps with old versions that stay: a program of an account runs in
    /// them, or the app was being installed. The next look finds them.
    stay: Vec<String>,
}

impl Tidied {
    /// For the job's notification.
    fn summary(&self) -> String {
        let freed = human_bytes(self.bytes.max(0) as u64);
        let mut text = match self.removed {
            0 => "Nothing was removed".to_string(),
            1 => format!("Removed 1 old version: {freed}"),
            n => format!("Removed {n} old versions: {freed}"),
        };
        if !self.stay.is_empty() {
            text += &format!(". Still in use: {}", self.stay.join(", "));
        }
        text
    }

    fn stays(&mut self, name: &str) {
        if self.stay.iter().all(|known| known != name) {
            self.stay.push(name.to_string());
        }
    }
}

impl PackageManager {
    /// At RAST's start: a server without old versions never collects any;
    /// one that has some asks first.
    pub(super) async fn settle_old_versions(&self) {
        if db::get_setting(&self.db, SETTING).await.is_some() {
            return;
        }
        let answer = match self.old_versions().await {
            Ok(old) => ["0", "1"][usize::from(old.versions == 0)],
            Err(error) => {
                tracing::warn!(%error, "cannot look for old versions of apps");
                return;
            }
        };
        if let Err(error) = db::set_setting(&self.db, SETTING, answer).await {
            tracing::warn!(%error, "cannot keep what happens to old versions of apps");
        }
    }

    /// Once a day, where nobody has to be asked.
    pub(super) fn watch_old_versions(self: &Arc<Self>) {
        let me = self.clone();
        tokio::spawn(async move {
            let mut wait = FIRST;
            loop {
                tokio::time::sleep(wait).await;
                wait = EVERY;
                if !me.old_versions_go_by_themselves().await {
                    continue;
                }
                match me.tidy(None, None).await {
                    Ok(Tidied { removed: 0, .. }) => {}
                    Ok(tidied) => tracing::info!("old versions of apps: {}", tidied.summary()),
                    Err(error) => tracing::info!("old versions of apps stay for now: {error}"),
                }
            }
        });
    }

    async fn old_versions_go_by_themselves(&self) -> bool {
        db::get_setting(&self.db, SETTING).await.as_deref() == Some("1")
    }

    pub async fn old_versions(&self) -> AppResult<OldVersions> {
        let versions = store::versions(&self.db, None).await?;
        let consumers = store::consumers(&self.db).await?;
        let before = store::versions_before(&self.db).await?;
        let mut found = OldVersions::default();
        let mut apps = Vec::new();
        for package in store::packages(&self.db).await? {
            let old = old(
                &package,
                before.get(&package.id),
                &versions,
                &consumers,
                |v| self.has_files(v),
            );
            if old.is_empty() {
                continue;
            }
            let bytes: i64 = old.iter().map(|v| v.size_bytes).sum();
            found.versions += old.len();
            found.bytes += bytes;
            apps.push((bytes, package.name));
        }
        apps.sort_by(|a, b| b.cmp(a));
        found.apps = apps.into_iter().map(|(_, name)| name).collect();
        Ok(found)
    }

    fn has_files(&self, row: &VersionRow) -> bool {
        self.layout
            .version_dir(&row.package_id, &row.version)
            .is_dir()
    }

    /// Those an administrator has not decided on yet, or that go right now.
    pub(super) async fn old_versions_to_show(&self) -> AppResult<Option<OldVersions>> {
        let job_id = self.tidying().await?;
        if job_id.is_none() && self.old_versions_go_by_themselves().await {
            return Ok(None);
        }
        let old = OldVersions {
            job_id,
            ..self.old_versions().await?
        };
        Ok(Some(old).filter(|old| old.versions > 0 || old.job_id.is_some()))
    }

    async fn tidying(&self) -> AppResult<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM jobs WHERE kind = ? AND status IN ('pending', 'running') LIMIT 1",
        )
        .bind(JOB)
        .fetch_optional(&self.db)
        .await?)
    }

    /// Remove them all, as a background job, and from now on by themselves.
    pub async fn remove_old_versions(self: &Arc<Self>, user: &AuthUser) -> AppResult<String> {
        if let Some(running) = self.tidying().await? {
            return Ok(running);
        }
        let (me, actor) = (self.clone(), user.clone());
        let spec = JobSpec::new(JOB, move |ctx: JobContext| async move {
            let tidied = me.tidy(Some(&actor), Some(&ctx)).await;
            // Whoever cancels has decided nothing, however late it was.
            // Where Docker gave no answer they have: the daily look does it.
            ctx.check_cancelled()?;
            db::set_setting(&me.db, SETTING, "1").await?;
            let tidied = tidied?;
            let message = tidied.summary();
            ctx.set_message(&message).await;
            Ok(json!({
                "removed": tidied.removed,
                "bytes": tidied.bytes,
                "inUse": tidied.stay,
                "message": message,
            }))
        })
        .actor(user)
        .message("Remove old versions of apps");
        self.jobs.submit(spec).await
    }

    async fn tidy(&self, user: Option<&AuthUser>, ctx: Option<&JobContext>) -> AppResult<Tidied> {
        // VS Code and other programs of an account run on in the version
        // they started with, perhaps for weeks.
        let mounted = self.mounted_versions().await.map_err(|error| {
            AppError::unavailable(format!(
                "Docker does not say which versions are in use, so all of them stay ({error}). RAST looks again every day."
            ))
        })?;
        let mut tidied = Tidied::default();
        let packages = store::packages(&self.db).await?;
        for (done, package) in packages.iter().enumerate() {
            if let Some(ctx) = ctx {
                ctx.check_cancelled()?;
                let text = format!("Looking at {}", package.name);
                ctx.progress(done as u64, packages.len() as u64, &text)
                    .await;
            }
            match self
                .set_old_versions_aside(user, package, &mounted, &mut tidied)
                .await
            {
                // The package's lock is free again: this takes a while.
                Ok(aside) => delete_quietly(aside).await,
                Err(error) => {
                    tracing::warn!(package = package.id, %error, "old versions stay");
                    tidied.stays(&package.name);
                }
            }
        }
        Ok(tidied)
    }

    async fn old_versions_of(&self, package: &PackageRow) -> AppResult<Vec<VersionRow>> {
        let versions = store::versions(&self.db, Some(&package.id)).await?;
        let consumers = store::consumers(&self.db).await?;
        let before = store::versions_before(&self.db).await?;
        let old = old(
            package,
            before.get(&package.id),
            &versions,
            &consumers,
            |v| self.has_files(v),
        );
        Ok(old.into_iter().cloned().collect())
    }

    /// Take the package's old versions out of App Center; the folders that
    /// come back are to be deleted.
    async fn set_old_versions_aside(
        &self,
        user: Option<&AuthUser>,
        package: &PackageRow,
        mounted: &HashSet<PathBuf>,
        tidied: &mut Tidied,
    ) -> AppResult<Vec<PathBuf>> {
        let id = package.id.as_str();
        if self.old_versions_of(package).await?.is_empty() {
            return Ok(Vec::new());
        }
        let Ok(_guard) = self.lock(id, &package.name) else {
            // Being installed, removed or switched right now.
            tidied.stays(&package.name);
            return Ok(Vec::new());
        };
        // As it is now that nobody else changes it.
        let Some(package) = store::package(&self.db, id).await? else {
            return Ok(Vec::new());
        };
        let (mut aside, mut gone) = (Vec::new(), Vec::new());
        for row in self.old_versions_of(&package).await? {
            let folder = self.layout.version_dir(id, &row.version);
            if mounted.contains(&folder) {
                tidied.stays(&package.name);
                continue;
            }
            let moved = match install::set_version_aside(&self.layout, id, &row.version) {
                Ok(moved) => moved,
                Err(error) => {
                    tracing::warn!(package = id, %error, "an old version stays");
                    tidied.stays(&package.name);
                    continue;
                }
            };
            if let Err(error) = store::delete_version(&self.db, id, &row.version).await {
                tracing::warn!(package = id, %error, "an old version stays");
                tidied.stays(&package.name);
                // Its record stays, so its files do, too.
                if let Some(Err(error)) = moved.map(|moved| std::fs::rename(moved, &folder)) {
                    tracing::warn!(package = id, %error, "cannot put an old version back");
                }
                continue;
            }
            aside.extend(moved);
            tidied.removed += 1;
            tidied.bytes += row.size_bytes;
            gone.push(row.version);
        }
        if gone.is_empty() {
            return Ok(aside);
        }
        let mut log = AuditLog::new("package.remove")
            .object("package", id.to_string())
            .path(id.to_string());
        log = match user {
            Some(user) => log.actor(user),
            None => log.anonymous("App Center"),
        };
        audit::record_with_events(
            &self.db,
            &self.events,
            log.success()
                .detail(format!("removed old versions: {}", gone.join(", "))),
        )
        .await;
        self.events.publish(
            "package.changed",
            json!({"packageId": id, "reason": "removed"}),
        );
        Ok(aside)
    }

    /// The version folders that a container on this server has mounted, also
    /// a stopped one.
    async fn mounted_versions(&self) -> Result<HashSet<PathBuf>, DockerError> {
        // Without Docker nothing of an app runs in a container.
        let Some(docker) = self.docker.get() else {
            return Ok(HashSet::new());
        };
        match docker
            .call(WorkerRequest::new(WorkerOp::PackageFolders))
            .await
        {
            Ok(answer) => answer["folders"]
                .as_array()
                .map(|folders| {
                    let paths = folders.iter().filter_map(|folder| folder.as_str());
                    paths.map(PathBuf::from).collect()
                })
                .ok_or_else(|| DockerError::Protocol("no list of folders".into())),
            Err(DockerError::Disabled(_)) => Ok(HashSet::new()),
            Err(error) => Err(error),
        }
    }

    /// An app whose version in use is gone from the disk goes on with one
    /// that is there. A database restored from a backup names the version of
    /// that day, which may have been old for a while.
    pub(super) async fn repair_defaults(&self) {
        for package in store::packages(&self.db).await.unwrap_or_default() {
            let gone = |package: &PackageRow| {
                let used = package.default_version.as_deref();
                used.is_some_and(|v| !self.layout.version_dir(&package.id, v).is_dir())
            };
            if !gone(&package) {
                continue;
            }
            // Being installed, removed or switched: whoever does that
            // decides. And as it is now that nobody else changes it.
            let Ok(_guard) = self.lock(&package.id, &package.name) else {
                continue;
            };
            let package = match store::package(&self.db, &package.id).await {
                Ok(Some(package)) if gone(&package) => package,
                _ => continue,
            };
            let used = package.default_version.as_deref().unwrap_or_default();
            let mut apps = store::versions(&self.db, Some(&package.id))
                .await
                .unwrap_or_default();
            // Which Node.js the server's projects get is not RAST's to choose.
            apps.retain(|v| v.manifest.package_type == "app");
            if apps.is_empty() {
                continue;
            }
            let mut there: Vec<String> = apps
                .into_iter()
                .filter(|v| self.has_files(v))
                .map(|v| v.version)
                .collect();
            there.sort_by(|a, b| version::compare(a, b));
            // `current` still names the one that was in use. Its record may
            // come with the next catalog (`adopt_unrecorded`): until there is
            // one, an older version would only meet newer data. Nobody
            // brings the record of an app that was installed by hand.
            let current = self.layout.package_dir(&package.id).join("current");
            let ran_last = std::fs::read_link(&current)
                .ok()
                .and_then(|to| name_of(&to));
            let recorded = there.iter().find(|v| Some(*v) == ran_last.as_ref());
            let may_come = package.source == "official" && self.valid_catalog().is_none();
            if recorded.is_none() && current.is_dir() && may_come {
                tracing::warn!(
                    package = package.id,
                    "the app's version in use is gone; the one that ran last gets its record with the catalog"
                );
                continue;
            }
            let Some(next) = recorded.or(there.last()) else {
                tracing::warn!(
                    package = package.id,
                    "no version of the app is left on this server; install it again"
                );
                continue;
            };
            let detail = format!("default {used} -> {next}: the files of {used} are gone");
            match self.activate_version(&package.id, next).await {
                Ok(_) => {
                    tracing::warn!(package = package.id, "{detail}");
                    audit::record_with_events(
                        &self.db,
                        &self.events,
                        AuditLog::new("package.activate")
                            .anonymous("App Center")
                            .object("package", package.id.clone())
                            .path(format!("{} {next}", package.id))
                            .success()
                            .detail(detail),
                    )
                    .await;
                    self.events.publish(
                        "package.changed",
                        json!({"packageId": package.id, "version": next, "reason": "default"}),
                    );
                }
                Err(error) => {
                    tracing::warn!(package = package.id, %error, "the app's version in use is gone, and no other starts");
                }
            }
        }
    }
}

fn name_of(path: &Path) -> Option<String> {
    Some(path.file_name()?.to_str()?.to_string())
}

/// Delete them on a thread of its own that gives way: an old version of VS
/// Code is some twenty thousand files. What is left over goes with RAST's
/// next start.
async fn delete_quietly(folders: Vec<PathBuf>) {
    if folders.is_empty() {
        return;
    }
    let (done, deleted) = tokio::sync::oneshot::channel::<()>();
    let started = std::thread::Builder::new()
        .name("rast-old-versions".into())
        .spawn(move || {
            crate::quiet::give_way();
            for folder in folders {
                if let Err(error) = std::fs::remove_dir_all(&folder) {
                    tracing::warn!(folder = %folder.display(), %error, "cannot delete an old version");
                }
            }
            drop(done);
        });
    match started {
        Ok(_) => _ = deleted.await,
        Err(error) => tracing::warn!(%error, "cannot delete old versions now"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{
        docker::{
            reconcile::tests::{fake_worker, manager_config, Reply},
            DockerManager,
        },
        events::EventBus,
        jobs::JobManager,
    };

    struct Rig {
        _dir: tempfile::TempDir,
        manager: Arc<PackageManager>,
        /// What the Docker helper says is mounted; nothing: it is off.
        mounted: Arc<Mutex<Option<Vec<PathBuf>>>>,
        admin: AuthUser,
    }

    impl Rig {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("worker.sock");
            let config = manager_config(&dir.path().join("data"), &socket);
            config.ensure_dirs().unwrap();
            let db = db::init(&config).await.unwrap();
            let mounted = Arc::new(Mutex::new(Some(Vec::new())));
            let told = mounted.clone();
            fake_worker(socket, move |request| match request.op {
                WorkerOp::PackageFolders => match &*told.lock().unwrap() {
                    Some(folders) => Reply::Ok(json!({"folders": folders})),
                    None => Reply::Error("unavailable", "docker is not reachable"),
                },
                _ => Reply::Error("invalid_request", "unsupported op"),
            });
            let events = EventBus::new();
            let jobs = JobManager::new(db.clone(), events.clone(), 2);
            let docker = DockerManager::new(&config);
            let manager = PackageManager::new(Arc::new(config), db, events, jobs);
            manager.attach_docker(docker);
            Self {
                _dir: dir,
                mounted,
                admin: AuthUser {
                    id: 1,
                    username: "admin".into(),
                    display_name: String::new(),
                    role: crate::auth::Role::Admin,
                    session_id: String::new(),
                    quota_bytes: 0,
                    must_change_password: false,
                    visit: None,
                },
                manager,
            }
        }

        /// Install these versions of an app (or of a runtime), 100 bytes
        /// each; the last one is the default.
        async fn install(&self, id: &str, app: bool, versions: &[&str]) {
            for version in versions {
                let mut raw = if app {
                    super::super::manifest::tests::sample_app()
                } else {
                    super::super::manifest::tests::sample()
                };
                raw["id"] = id.into();
                raw["name"] = id.to_uppercase().into();
                raw["version"] = (*version).into();
                if app {
                    raw["app"]["id"] = id.into();
                }
                let manifest = serde_json::from_value(raw).unwrap();
                let folder = self.folder(id, version);
                std::fs::create_dir_all(folder.join("bin")).unwrap();
                std::fs::write(folder.join("bin/program"), [7; 100]).unwrap();
                store::record_install(
                    &self.manager.db,
                    store::NewVersion {
                        manifest: &manifest,
                        source: "official",
                        source_repo: None,
                        target: "any",
                        artifact_url: "https://example.test/a.tar.gz",
                        artifact_sha256: "00",
                        release_tag: None,
                        install_path: &folder.display().to_string(),
                        size_bytes: 100,
                        check_output: "",
                        installed_by: "admin",
                        installed_at: None,
                    },
                )
                .await
                .unwrap();
            }
            self.use_version(id, versions.last().unwrap()).await;
        }

        async fn use_version(&self, id: &str, version: &str) {
            store::set_default(&self.manager.db, id, Some(version))
                .await
                .unwrap();
        }

        fn folder(&self, id: &str, version: &str) -> PathBuf {
            self.manager.layout.version_dir(id, version)
        }

        /// The versions in the database, which are those on the disk.
        async fn left(&self, id: &str) -> Vec<String> {
            let mut left: Vec<String> = store::versions(&self.manager.db, Some(id))
                .await
                .unwrap()
                .into_iter()
                .map(|v| v.version)
                .collect();
            left.sort_by(|a, b| version::compare(a, b));
            let mut disk: Vec<String> = std::fs::read_dir(self.manager.layout.package_dir(id))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name != "current")
                .collect();
            disk.sort_by(|a, b| version::compare(a, b));
            assert_eq!(left, disk);
            left
        }

        async fn shown(&self) -> Option<OldVersions> {
            self.manager.old_versions_to_show().await.unwrap()
        }

        /// Press Remove and wait: the job's result, or why it failed.
        async fn remove_all(&self) -> Result<serde_json::Value, String> {
            let id = self.manager.remove_old_versions(&self.admin).await.unwrap();
            for _ in 0..500 {
                let (status, result, error): (String, Option<String>, Option<String>) =
                    sqlx::query_as("SELECT status, result, error FROM jobs WHERE id = ?")
                        .bind(&id)
                        .fetch_one(&self.manager.db)
                        .await
                        .unwrap();
                match status.as_str() {
                    "done" => return Ok(serde_json::from_str(&result.unwrap()).unwrap()),
                    "pending" | "running" => tokio::time::sleep(Duration::from_millis(10)).await,
                    _ => return Err(error.unwrap_or_default()),
                }
            }
            panic!("the job did not end");
        }
    }

    #[tokio::test]
    async fn the_version_in_use_and_the_one_before_it_stay() {
        let rig = Rig::new().await;
        rig.install("code", true, &["4.9.0", "4.96.4", "4.100.2", "4.100.3"])
            .await;
        rig.install("mail", true, &["1.0.0", "1.1.0"]).await;
        // Side by side on purpose.
        rig.install("node", false, &["20.1.0", "22.1.0", "24.1.0"])
            .await;
        // Somebody went back: the newer one stays, to try again.
        rig.install("notes", true, &["1.0.0", "1.1.0", "1.2.0", "2.0.0"])
            .await;
        rig.use_version("notes", "1.2.0").await;
        rig.manager.settle_old_versions().await;
        assert_eq!(
            rig.shown().await,
            Some(OldVersions {
                versions: 3,
                bytes: 300,
                apps: vec!["CODE".into(), "NOTES".into()],
                job_id: None,
            })
        );

        let done = rig.remove_all().await.unwrap();
        assert_eq!((&done["removed"], &done["bytes"]), (&json!(3), &json!(300)));
        assert_eq!(rig.left("code").await, ["4.100.2", "4.100.3"]);
        assert_eq!(rig.left("mail").await, ["1.0.0", "1.1.0"]);
        assert_eq!(rig.left("node").await, ["20.1.0", "22.1.0", "24.1.0"]);
        assert_eq!(rig.left("notes").await, ["1.1.0", "1.2.0", "2.0.0"]);
        assert_eq!(rig.shown().await, None);
        assert_eq!(
            std::fs::read_dir(rig.manager.layout.trash())
                .unwrap()
                .count(),
            0
        );
        let told: Vec<String> = sqlx::query_scalar(
            "SELECT detail FROM audit_logs WHERE action = 'package.remove' ORDER BY id",
        )
        .fetch_all(&rig.manager.db)
        .await
        .unwrap();
        assert_eq!(
            told,
            [
                "removed old versions: 4.96.4, 4.9.0",
                "removed old versions: 1.0.0"
            ]
        );
    }

    #[tokio::test]
    async fn the_one_to_go_back_to_is_the_one_that_was_in_use() {
        let rig = Rig::new().await;
        rig.install("code", true, &["1.1.0", "1.2.0"]).await;
        rig.install("code", true, &["2.0.0"]).await;
        // 2.0.0 is broken: back to 1.2.0, until its successor is there.
        rig.use_version("code", "1.2.0").await;
        rig.install("code", true, &["2.1.0"]).await;
        rig.remove_all().await.unwrap();
        assert_eq!(rig.left("code").await, ["1.2.0", "2.1.0"]);

        // An uninstall forgets it.
        store::delete_version(&rig.manager.db, "code", "1.2.0")
            .await
            .unwrap();
        assert!(!store::versions_before(&rig.manager.db)
            .await
            .unwrap()
            .is_empty());
        store::delete_version(&rig.manager.db, "code", "2.1.0")
            .await
            .unwrap();
        assert!(store::versions_before(&rig.manager.db)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn what_a_program_runs_in_or_somebody_pinned_stays() {
        let rig = Rig::new().await;
        rig.install("code", true, &["1.0.0", "2.0.0", "3.0.0", "4.0.0"])
            .await;
        rig.install("mail", true, &["1.0.0", "2.0.0", "3.0.0"])
            .await;
        rig.manager.settle_old_versions().await;
        sqlx::query(
            "INSERT INTO package_consumers (name, description, package_id, version, created_by, created_at, updated_at)
             VALUES ('ci', '', 'code', '1.0.0', 'admin', 1, 1)",
        )
        .execute(&rig.manager.db)
        .await
        .unwrap();
        // Docker does not answer: any version may be in use.
        *rig.mounted.lock().unwrap() = None;
        let why = rig.remove_all().await.unwrap_err();
        assert!(why.contains("Docker does not say"), "{why}");
        assert_eq!(rig.left("code").await.len(), 4);
        // The administrator has decided all the same.
        assert!(rig.manager.old_versions_go_by_themselves().await);

        *rig.mounted.lock().unwrap() = Some(vec![rig.folder("code", "2.0.0")]);
        let done = rig.remove_all().await.unwrap();
        assert_eq!(
            done["message"],
            "Removed 1 old version: 100 B. Still in use: CODE"
        );
        assert_eq!(rig.left("mail").await, ["2.0.0", "3.0.0"]);
        assert_eq!(rig.left("code").await.len(), 4);

        // The program ended: the next day's look takes its version, too.
        *rig.mounted.lock().unwrap() = Some(Vec::new());
        let tidied = rig.manager.tidy(None, None).await.unwrap();
        assert_eq!((tidied.removed, tidied.stay.len()), (1, 0));
        assert_eq!(rig.left("code").await, ["1.0.0", "3.0.0", "4.0.0"]);
    }

    #[tokio::test]
    async fn an_app_that_is_being_updated_is_named() {
        let rig = Rig::new().await;
        rig.install("code", true, &["1.0.0", "2.0.0", "3.0.0"])
            .await;
        rig.install("mail", true, &["1.0.0", "2.0.0"]).await;
        let update = rig.manager.lock("code", "Code").ok().unwrap();
        let other = rig.manager.lock("mail", "Mail").ok().unwrap();
        let tidied = rig.manager.tidy(None, None).await.unwrap();
        assert_eq!(
            tidied.summary(),
            "Nothing was removed. Still in use: CODE",
            "mail has nothing old"
        );
        drop((update, other));
        assert_eq!(rig.manager.tidy(None, None).await.unwrap().removed, 1);
    }

    #[tokio::test]
    async fn whoever_cancels_has_decided_nothing() {
        let rig = Rig::new().await;
        rig.install("code", true, &["1.0.0", "2.0.0", "3.0.0"])
            .await;
        rig.manager.settle_old_versions().await;
        // Two other jobs run, so this one waits.
        let go = Arc::new(tokio::sync::Semaphore::new(0));
        for _ in 0..2 {
            let go = go.clone();
            let wait = JobSpec::new("test.wait", move |_| async move {
                let _ = go.acquire().await;
                Ok(json!({}))
            });
            rig.manager.jobs.submit(wait).await.unwrap();
        }
        let id = rig.manager.remove_old_versions(&rig.admin).await.unwrap();
        assert_eq!(rig.shown().await.unwrap().job_id, Some(id.clone()));
        let again = rig.manager.remove_old_versions(&rig.admin).await.unwrap();
        assert_eq!(again, id, "one at a time");
        assert!(rig.manager.jobs.cancel(&id));
        go.add_permits(2);
        for _ in 0..500 {
            if rig.manager.tidying().await.unwrap().is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(rig.left("code").await.len(), 3);
        assert!(!rig.manager.old_versions_go_by_themselves().await);
        assert_eq!(rig.shown().await.unwrap().versions, 1, "asks again");

        // Too late for what is being removed, and still not a yes.
        let mut events = rig.manager.events.subscribe();
        let id = rig.manager.remove_old_versions(&rig.admin).await.unwrap();
        while events.recv().await.unwrap().kind != "job.progress" {}
        assert!(rig.manager.jobs.cancel(&id));
        while rig.manager.tidying().await.unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ended: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = ?")
            .bind(&id)
            .fetch_one(&rig.manager.db)
            .await
            .unwrap();
        assert_eq!(ended, "cancelled");
        assert_eq!(rig.left("code").await, ["2.0.0", "3.0.0"]);
        assert!(!rig.manager.old_versions_go_by_themselves().await);
    }

    #[tokio::test]
    async fn only_a_server_that_has_some_asks() {
        let rig = Rig::new().await;
        rig.manager.settle_old_versions().await;
        assert!(rig.manager.old_versions_go_by_themselves().await);

        let rig = Rig::new().await;
        rig.install("mail", true, &["1.0.0", "1.1.0", "1.2.0"])
            .await;
        rig.manager.settle_old_versions().await;
        rig.manager.settle_old_versions().await;
        assert!(!rig.manager.old_versions_go_by_themselves().await);
        assert_eq!(rig.shown().await.unwrap().versions, 1);
    }

    #[tokio::test]
    async fn an_app_whose_version_is_gone_goes_on_with_one_that_is_there() {
        let rig = Rig::new().await;
        rig.install("mail", true, &["1.0.0", "1.1.0", "1.2.0", "1.3.0"])
            .await;
        rig.install("notes", true, &["1.0.0", "1.1.0"]).await;
        rig.install("node", false, &["20.1.0", "22.1.0"]).await;
        // A restored backup says 1.1.0; its files and those of 1.0.0 went
        // since then. `current` still leads to the one that was in use.
        rig.manager.activate_version("mail", "1.3.0").await.unwrap();
        for version in ["1.0.0", "1.1.0"] {
            std::fs::remove_dir_all(rig.folder("mail", version)).unwrap();
        }
        rig.use_version("mail", "1.1.0").await;
        std::fs::remove_dir_all(rig.folder("node", "22.1.0")).unwrap();
        rig.manager.repair_defaults().await;

        let used = |id: &'static str| async {
            store::package(&rig.manager.db, id)
                .await
                .unwrap()
                .unwrap()
                .default_version
                .unwrap()
        };
        assert_eq!(used("mail").await, "1.3.0");
        assert_eq!(used("notes").await, "1.1.0");
        // Which Node.js a project gets is not RAST's to choose.
        assert_eq!(used("node").await, "22.1.0");
        // The way back is one that is there; the records without files go.
        rig.manager.tidy(None, None).await.unwrap();
        assert_eq!(rig.left("mail").await, ["1.2.0", "1.3.0"]);
    }
    #[tokio::test]
    async fn an_app_whose_last_version_nobody_recorded_waits_for_its_record() {
        let rig = Rig::new().await;
        rig.install("mail", true, &["1.0.0", "1.5.0"]).await;
        std::fs::remove_dir_all(rig.folder("mail", "1.5.0")).unwrap();
        // 2.1.0 ran last; the restored database has never heard of it.
        std::fs::create_dir_all(rig.folder("mail", "2.1.0")).unwrap();
        let current = rig.manager.layout.package_dir("mail").join("current");
        std::os::unix::fs::symlink("2.1.0", &current).unwrap();
        rig.manager.repair_defaults().await;
        let mail = store::package(&rig.manager.db, "mail").await.unwrap();
        assert_eq!(mail.unwrap().default_version.as_deref(), Some("1.5.0"));
        assert_eq!(std::fs::read_link(&current).unwrap(), Path::new("2.1.0"));

        // Its record is back: that one, not 1.0.0.
        rig.install("mail", true, &["2.1.0"]).await;
        rig.use_version("mail", "1.5.0").await;
        rig.manager.repair_defaults().await;
        let mail = store::package(&rig.manager.db, "mail").await.unwrap();
        assert_eq!(mail.unwrap().default_version.as_deref(), Some("2.1.0"));

        // Nobody brings the record of one that was installed by hand: it
        // goes on with what is there.
        store::delete_version(&rig.manager.db, "mail", "2.1.0")
            .await
            .unwrap();
        rig.use_version("mail", "1.5.0").await;
        sqlx::query("UPDATE packages SET source = 'local' WHERE id = 'mail'")
            .execute(&rig.manager.db)
            .await
            .unwrap();
        rig.manager.repair_defaults().await;
        let mail = store::package(&rig.manager.db, "mail").await.unwrap();
        assert_eq!(mail.unwrap().default_version.as_deref(), Some("1.0.0"));
        assert_eq!(std::fs::read_link(&current).unwrap(), Path::new("1.0.0"));
    }
}
