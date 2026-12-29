//! What updates leave behind.
//!
//! A new version of an app is installed beside the one in use, so a failed
//! update changes nothing and an administrator can go back. RAST keeps the
//! version in use and the one before it. Without an end to it, a server kept
//! all of them: VS Code alone is 600 MB each.
//!
//! Only apps have old versions: of Node.js or Go several are wanted side by
//! side, and projects name them.
//!
//! They go with the update that makes them old. A server that has some when
//! this RAST first starts asks an administrator once, in App Center →
//! Installed; after that they go by themselves there too.

use std::{collections::HashSet, path::PathBuf, sync::Arc, time::Duration};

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

/// `1`: old versions go with the update; `0`: they wait for an
/// administrator's word.
const SETTING: &str = "packages.removeOldVersions";
const LOCK_AGAIN: Duration = Duration::from_millis(500);

/// What App Center shows of them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OldVersions {
    pub versions: usize,
    pub bytes: i64,
    /// The apps they belong to, the largest first.
    pub apps: Vec<String>,
}

/// The versions `package` no longer needs: those below the one in use, except
/// for the newest of them. A newer one stays, for somebody who went back.
fn old<'a>(
    package: &PackageRow,
    versions: &'a [VersionRow],
    consumers: &[ConsumerRow],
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
    below
        .into_iter()
        .skip(1)
        .filter(|v| {
            !consumers
                .iter()
                .any(|c| c.package_id == v.package_id && c.version.as_ref() == Some(&v.version))
        })
        .collect()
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

    pub async fn old_versions(&self) -> AppResult<OldVersions> {
        let versions = store::versions(&self.db, None).await?;
        let consumers = store::consumers(&self.db).await?;
        let mut found = OldVersions::default();
        let mut apps = Vec::new();
        for package in store::packages(&self.db).await? {
            let old = old(&package, &versions, &consumers);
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

    /// Those an administrator has not decided on yet.
    pub(super) async fn old_versions_to_ask_about(&self) -> AppResult<Option<OldVersions>> {
        if self.old_versions_go_by_themselves().await {
            return Ok(None);
        }
        Ok(Some(self.old_versions().await?).filter(|old| old.versions > 0))
    }

    async fn old_versions_go_by_themselves(&self) -> bool {
        db::get_setting(&self.db, SETTING).await.as_deref() == Some("1")
    }

    /// Remove them all, as a background job, and from then on with every
    /// update.
    pub async fn remove_old_versions(self: &Arc<Self>, user: &AuthUser) -> AppResult<String> {
        let (me, actor) = (self.clone(), user.clone());
        let spec = JobSpec::new("package.tidy", move |ctx: JobContext| async move {
            let (mut removed, mut bytes, mut kept) = (0, 0, Vec::new());
            let packages = store::packages(&me.db).await?;
            let total = packages.len() as u64;
            for (done, package) in packages.iter().enumerate() {
                ctx.check_cancelled()?;
                ctx.progress(done as u64, total, &format!("Looking at {}", package.name))
                    .await;
                // Being installed or removed right now: its update does this.
                let Ok(_guard) = me.lock(&package.id, &package.name) else {
                    kept.push(package.name.clone());
                    continue;
                };
                let gone = me.remove_old_versions_of(&actor, &package.id).await?;
                removed += gone.removed;
                bytes += gone.bytes;
                if gone.in_use {
                    kept.push(package.name.clone());
                }
            }
            db::set_setting(&me.db, SETTING, "1").await?;
            me.events
                .publish("package.changed", json!({"reason": "tidied"}));
            let message = summary(removed, bytes, &kept);
            ctx.set_message(&message).await;
            Ok(json!({"removed": removed, "bytes": bytes, "inUse": kept, "message": message}))
        })
        .actor(user)
        .message("Remove old versions of apps");
        self.jobs.submit(spec).await
    }

    /// An update made versions old: they go once its job has ended.
    pub(super) fn after_update(self: &Arc<Self>, user: &AuthUser, id: &str) {
        let (me, user, id) = (self.clone(), user.clone(), id.to_string());
        tokio::spawn(async move {
            if !me.old_versions_go_by_themselves().await {
                return;
            }
            // The job holds the package's lock to its end. Another one after
            // it (the next update) looks for old versions itself.
            for _ in 0..30 {
                tokio::time::sleep(LOCK_AGAIN).await;
                let Ok(_guard) = me.lock(&id, &id) else {
                    continue;
                };
                if let Err(error) = me.remove_old_versions_of(&user, &id).await {
                    tracing::warn!(package = id, %error, "an old version stays");
                }
                return;
            }
        });
    }

    /// The caller holds the package's lock.
    async fn remove_old_versions_of(&self, user: &AuthUser, id: &str) -> AppResult<Gone> {
        let mut gone = Gone::default();
        let Some(package) = store::package(&self.db, id).await? else {
            return Ok(gone);
        };
        let versions = store::versions(&self.db, Some(id)).await?;
        let consumers = store::consumers(&self.db).await?;
        let old = old(&package, &versions, &consumers);
        if old.is_empty() {
            return Ok(gone);
        }
        // VS Code and other programs of an account run on in the version
        // they started with. Without an answer, any may be in use.
        let Some(mounted) = self.mounted_versions().await else {
            gone.in_use = true;
            return Ok(gone);
        };
        let mut names = Vec::new();
        for row in old {
            let dir = self.layout.version_dir(id, &row.version);
            if mounted.contains(&dir) {
                gone.in_use = true;
                continue;
            }
            let (layout, package, name) =
                (self.layout.clone(), id.to_string(), row.version.clone());
            // On a thread of its own, which gives way: these are tens of
            // thousands of files.
            let (done, removed) = tokio::sync::oneshot::channel();
            std::thread::Builder::new()
                .name("rast-old-version".into())
                .spawn(move || {
                    crate::quiet::give_way();
                    let _ = done.send(install::remove_version(&layout, &package, &name));
                })?;
            removed
                .await
                .map_err(|_| AppError::internal("removing an old version was cut off"))?
                .map_err(AppError::internal)?;
            store::delete_version(&self.db, id, &row.version).await?;
            gone.removed += 1;
            gone.bytes += row.size_bytes;
            names.push(row.version.as_str());
        }
        if names.is_empty() {
            return Ok(gone);
        }
        audit::record_with_events(
            &self.db,
            &self.events,
            AuditLog::new("package.remove")
                .actor(user)
                .object("package", id.to_string())
                .path(id.to_string())
                .success()
                .detail(format!("removed old versions: {}", names.join(", "))),
        )
        .await;
        self.events.publish(
            "package.changed",
            json!({"packageId": id, "reason": "removed"}),
        );
        Ok(gone)
    }

    /// The version folders that a container on this server has mounted, also
    /// a stopped one; `None` when Docker does not say.
    async fn mounted_versions(&self) -> Option<HashSet<PathBuf>> {
        // Without Docker nothing of an app runs in a container.
        let Some(docker) = self.docker.get() else {
            return Some(HashSet::new());
        };
        match docker
            .call(WorkerRequest::new(WorkerOp::PackageFolders))
            .await
        {
            Ok(answer) => Some(
                answer["folders"]
                    .as_array()?
                    .iter()
                    .filter_map(|folder| folder.as_str().map(PathBuf::from))
                    .collect(),
            ),
            Err(DockerError::Disabled(_)) => Some(HashSet::new()),
            Err(error) => {
                tracing::info!(%error, "old versions of apps stay: Docker does not say which are in use");
                None
            }
        }
    }
}

/// How it went, for the job's notification.
fn summary(removed: usize, bytes: i64, in_use: &[String]) -> String {
    let freed = human_bytes(bytes.max(0) as u64);
    let mut text = match removed {
        0 => "Nothing was removed".to_string(),
        1 => format!("Removed 1 old version: {freed}"),
        _ => format!("Removed {removed} old versions: {freed}"),
    };
    if !in_use.is_empty() {
        text += &format!(". Still in use: {}", in_use.join(", "));
    }
    text
}

#[derive(Debug, Default, PartialEq)]
struct Gone {
    removed: usize,
    bytes: i64,
    /// Some stay: a program of an account runs in them.
    in_use: bool,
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
                .collect();
            disk.sort_by(|a, b| version::compare(a, b));
            assert_eq!(left, disk);
            left
        }

        async fn asked_about(&self) -> Option<OldVersions> {
            self.manager.old_versions_to_ask_about().await.unwrap()
        }

        async fn remove_all(&self) -> serde_json::Value {
            let id = self.manager.remove_old_versions(&self.admin).await.unwrap();
            for _ in 0..500 {
                let (status, result): (String, Option<String>) =
                    sqlx::query_as("SELECT status, result FROM jobs WHERE id = ?")
                        .bind(&id)
                        .fetch_one(&self.manager.db)
                        .await
                        .unwrap();
                match status.as_str() {
                    "done" => return serde_json::from_str(&result.unwrap()).unwrap(),
                    "pending" | "running" => tokio::time::sleep(Duration::from_millis(10)).await,
                    other => panic!("{other}: {result:?}"),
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
            rig.asked_about().await,
            Some(OldVersions {
                versions: 3,
                bytes: 300,
                apps: vec!["CODE".into(), "NOTES".into()],
            })
        );

        let done = rig.remove_all().await;
        assert_eq!((&done["removed"], &done["bytes"]), (&json!(3), &json!(300)));
        assert_eq!(rig.left("code").await, ["4.100.2", "4.100.3"]);
        assert_eq!(rig.left("mail").await, ["1.0.0", "1.1.0"]);
        assert_eq!(rig.left("node").await, ["20.1.0", "22.1.0", "24.1.0"]);
        assert_eq!(rig.left("notes").await, ["1.1.0", "1.2.0", "2.0.0"]);
        assert_eq!(rig.asked_about().await, None);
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
    async fn what_a_program_runs_in_or_somebody_pinned_stays() {
        let rig = Rig::new().await;
        rig.install("code", true, &["1.0.0", "2.0.0", "3.0.0", "4.0.0"])
            .await;
        sqlx::query(
            "INSERT INTO package_consumers (name, description, package_id, version, created_by, created_at, updated_at)
             VALUES ('ci', '', 'code', '1.0.0', 'admin', 1, 1)",
        )
        .execute(&rig.manager.db)
        .await
        .unwrap();
        // Docker does not answer: any version may be in use.
        *rig.mounted.lock().unwrap() = None;
        let done = rig.remove_all().await;
        assert_eq!(done["inUse"], json!(["CODE"]));
        assert_eq!(done["message"], "Nothing was removed. Still in use: CODE");
        assert_eq!(rig.left("code").await.len(), 4);

        *rig.mounted.lock().unwrap() = Some(vec![rig.folder("code", "2.0.0")]);
        let done = rig.remove_all().await;
        assert_eq!(
            (&done["removed"], &done["inUse"]),
            (&json!(0), &json!(["CODE"]))
        );

        // The program ended: only the pinned one is left of the old ones.
        *rig.mounted.lock().unwrap() = Some(Vec::new());
        let done = rig.remove_all().await;
        assert_eq!(done["inUse"], json!([]));
        assert_eq!(done["message"], "Removed 1 old version: 100 B");
        assert_eq!(rig.left("code").await, ["1.0.0", "3.0.0", "4.0.0"]);
    }

    #[tokio::test]
    async fn updates_remove_them_once_nobody_has_to_be_asked() {
        // A server that has none when RAST starts never collects any.
        let rig = Rig::new().await;
        rig.manager.settle_old_versions().await;
        rig.install("mail", true, &["1.0.0", "1.1.0", "1.2.0"])
            .await;
        assert_eq!(rig.asked_about().await, None);
        let job = rig.manager.lock("mail", "Mail").ok().unwrap();
        rig.manager.after_update(&rig.admin, "mail");
        tokio::time::sleep(LOCK_AGAIN + Duration::from_millis(100)).await;
        assert_eq!(rig.left("mail").await.len(), 3, "the update still runs");
        drop(job);
        for _ in 0..100 {
            if rig.left("mail").await.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(rig.left("mail").await, ["1.1.0", "1.2.0"]);

        // One that has some keeps them until an administrator says so.
        let rig = Rig::new().await;
        rig.install("mail", true, &["1.0.0", "1.1.0", "1.2.0"])
            .await;
        rig.manager.settle_old_versions().await;
        rig.manager.settle_old_versions().await;
        rig.manager.after_update(&rig.admin, "mail");
        tokio::time::sleep(LOCK_AGAIN * 2).await;
        assert_eq!(rig.left("mail").await.len(), 3);
        assert_eq!(rig.asked_about().await.unwrap().versions, 1);
    }
}
