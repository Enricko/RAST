//! The Install button on Control Panel → Hardware: adds the userspace a
//! video row misses (`docs/BROWSER-DESIGN.md` §17.17).
//!
//! * A video row carries `install` when its hint names a package from the
//!   fixed list below; nothing else ever reaches apt.
//! * `POST /api/hardware/install` accepts only a package the current probe
//!   suggests, runs apt in a unit of its own through the same job and root
//!   helper machinery as server components, and starts a Rescan when the
//!   package is there.
//! * NVIDIA libraries install at exactly the loaded kernel module's version,
//!   and apt first simulates the install: a plan that would upgrade,
//!   downgrade or remove an installed package is refused, as a driver that
//!   differs from its module leaves the GPU unusable until a restart.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    error::AppError,
    jobs::{JobContext, JobSpec},
    packages::components::{helper_error, run_unit, unit_error_line, unit_script},
    state::AppState,
    terminal::TerminalClient,
};

use super::{video::VideoResult, Hardware};

/// Packages the button installs, besides the NVIDIA libraries.
const FIXED_PACKAGES: [&str; 7] = [
    "gstreamer1.0-plugins-bad",
    "gstreamer1.0-plugins-good",
    "gstreamer1.0-plugins-ugly",
    "gstreamer1.0-libav",
    "intel-media-va-driver-non-free",
    "i965-va-driver",
    "mesa-va-drivers",
];
const NVIDIA_PREFIXES: [&str; 2] = ["libnvidia-encode-", "libnvidia-decode-"];
/// The longest driver major (`595`) and version (`595.112.07`) accepted.
const MAX_MAJOR_DIGITS: usize = 4;
const MAX_VERSION_PARTS: usize = 5;
const MAX_PART_DIGITS: usize = 8;

const REFUSED_DRIVER: &str =
    "apt would also change the NVIDIA driver; install it at a time the server can restart";
const REFUSED_REMOVAL: &str = "apt would remove installed packages; nothing was installed";

/// A package the Install button may add.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub package: String,
    /// The exact upstream version (NVIDIA libraries), else `null`.
    pub version: Option<String>,
}

impl Install {
    /// The suggestion for `package` (and `version`), when both pass the
    /// fixed list and their checks: `None` for anything else.
    pub fn new(package: &str, version: Option<&str>) -> Option<Self> {
        let valid = match nvidia_major(package) {
            Some(major) => {
                version.is_some_and(|v| valid_version(v) && v.split('.').next() == Some(major))
            }
            None => FIXED_PACKAGES.contains(&package) && version.is_none(),
        };
        valid.then(|| Self {
            package: package.to_string(),
            version: version.map(str::to_string),
        })
    }

    /// Passes [`Install::new`]'s checks (a row read from the stored probe).
    pub fn is_valid(&self) -> bool {
        Self::new(&self.package, self.version.as_deref()).is_some()
    }
}

/// The digits of `libnvidia-encode-<digits>` / `libnvidia-decode-<digits>`.
fn nvidia_major(package: &str) -> Option<&str> {
    let digits = NVIDIA_PREFIXES
        .iter()
        .find_map(|prefix| package.strip_prefix(prefix))?;
    (!digits.is_empty()
        && digits.len() <= MAX_MAJOR_DIGITS
        && digits.bytes().all(|b| b.is_ascii_digit()))
    .then_some(digits)
}

/// Digits and dots only: `595.112.07`.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() <= MAX_VERSION_PARTS
        && parts.iter().all(|p| {
            !p.is_empty() && p.len() <= MAX_PART_DIGITS && p.bytes().all(|b| b.is_ascii_digit())
        })
}

/// The unit that installs `install`.
pub fn unit_name(install: &Install) -> String {
    format!("rast-component-hw-{}", install.package)
}

/// The root script for `install`: apt in a unit of its own, after the plan
/// check (see the module note). `None` for a suggestion that fails
/// [`Install::is_valid`]. Built only from validated tokens.
pub fn start_script(install: &Install) -> Option<String> {
    if !install.is_valid() {
        return None;
    }
    let package = &install.package;
    // No single quote may appear: the script sits inside `sh -c '…'`. No
    // `${` either: systemd-run expands `${NAME}` in the command line itself
    // (an unknown name becomes empty), before the shell sees it.
    let mut inner = String::from("apt-get update -q || true; ");
    let (target, guard, refusal) = match &install.version {
        Some(version) => {
            inner.push_str(&format!(
                "ver=\"\"; for v in $(apt-cache madison {package} | cut -d\"|\" -f2 | tr -d \" \"); do \
                 u=$(printf \"%s\" \"$v\" | sed -e \"s/^[0-9]*://\" -e \"s/-[^-]*$//\"); \
                 if [ \"$u\" = \"{version}\" ]; then ver=\"$v\"; break; fi; done; \
                 if [ -z \"$ver\" ]; then echo \"E: apt has no {package} at {version}, the version of the loaded driver\"; exit 1; fi; "
            ));
            (
                format!("\"{package}=$ver\""),
                r#""^(Remv|Purg) |^Inst [^ ]+ \[""#,
                REFUSED_DRIVER,
            )
        }
        None => (package.clone(), r#""^(Remv|Purg) ""#, REFUSED_REMOVAL),
    };
    // The plan check fails closed: only grep's "no match" (1) goes on, so a
    // grep error stops the install too. printf, not echo: dash's echo reads
    // backslash escapes in apt's output. The real run adds --no-remove, so
    // a plan that changed while apt waited for the lock still removes nothing.
    inner.push_str(&format!(
        "sim=$(apt-get -s install --no-install-recommends {target} 2>&1) || \
         {{ echo \"E: apt could not plan the install of {package}\"; printf \"%s\\n\" \"$sim\" | grep \"^E:\" | tail -n 1; exit 1; }}; \
         printf \"%s\\n\" \"$sim\" | grep -Eq {guard}; \
         case $? in 1) ;; *) echo \"E: {refusal}\"; exit 1;; esac; \
         exec apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 {target}"
    ));
    Some(unit_script(
        &unit_name(install),
        "RAST: install video software",
        &inner,
    ))
}

/// One package the report suggests and what it fixes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub install: Install,
    /// The rows it fixes: (device, PCI address, API, codec, direction).
    pub fixes: Vec<Value>,
}

/// The distinct packages the rows suggest, in the rows' order, each with
/// the rows it fixes. Rows with an unlisted package are left out.
pub fn suggestions(rows: &[VideoResult]) -> Vec<Suggestion> {
    let mut out: Vec<Suggestion> = Vec::new();
    for row in rows {
        let Some(install) = row.install.as_ref().filter(|i| i.is_valid()) else {
            continue;
        };
        let fix = json!({
            "device": row.device,
            "pciAddress": row.pci_address,
            "api": row.api,
            "codec": row.codec,
            "direction": row.direction,
        });
        match out.iter_mut().find(|s| s.install == *install) {
            Some(found) => found.fixes.push(fix),
            None => out.push(Suggestion {
                install: install.clone(),
                fixes: vec![fix],
            }),
        }
    }
    out
}

/// The `install` array of `GET /api/hardware`.
pub fn report(rows: &[VideoResult], running: Option<&Running>) -> Value {
    Value::Array(
        suggestions(rows)
            .into_iter()
            .map(|s| {
                let mine = running.filter(|r| r.package == s.install.package);
                json!({
                    "package": s.install.package,
                    "version": s.install.version,
                    "fixes": s.fixes,
                    "installing": mine.is_some(),
                    "jobId": mine.and_then(|r| (!r.job_id.is_empty()).then(|| r.job_id.clone())),
                })
            })
            .collect(),
    )
}

/// An install that runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub package: String,
    /// Empty between the check and the job's start.
    pub job_id: String,
}

/// Why an install did not start.
#[derive(Debug)]
pub enum Refusal {
    /// An install or a scan runs.
    InProgress,
    /// The current probe does not suggest this package.
    NotSuggested,
    Failed(AppError),
}

impl Hardware {
    /// Claims the install of `package`: it must be suggested by the current
    /// probe (and, for an NVIDIA library, match the driver module loaded
    /// now), and no install or scan may run.
    pub(crate) fn begin_install(&self, package: &str) -> Result<Install, Refusal> {
        let mut shared = self.lock();
        if shared.scanning || shared.installing.is_some() {
            return Err(Refusal::InProgress);
        }
        let install = shared
            .probe
            .answer
            .as_ref()
            .and_then(|answer| {
                answer
                    .video
                    .iter()
                    .filter_map(|row| row.install.as_ref())
                    .find(|i| i.package == package && i.is_valid())
                    .cloned()
            })
            .ok_or(Refusal::NotSuggested)?;
        if let Some(version) = &install.version {
            let loaded = shared.inventory.as_ref().is_some_and(|inventory| {
                inventory.gpus.iter().any(|g| {
                    g.nvidia.as_ref().and_then(|n| n.kernel_module.as_deref())
                        == Some(version.as_str())
                })
            });
            if !loaded {
                return Err(Refusal::NotSuggested);
            }
        }
        shared.installing = Some(Running {
            package: install.package.clone(),
            job_id: String::new(),
        });
        drop(shared);
        self.changed();
        Ok(install)
    }

    fn set_install_job(&self, package: &str, job_id: &str) {
        {
            let mut shared = self.lock();
            match shared.installing.as_mut() {
                Some(running) if running.package == package => {
                    running.job_id = job_id.to_string();
                }
                _ => return,
            }
        }
        self.changed();
    }

    /// Ends the claim (the page reads the report again).
    fn end_install(&self) {
        self.lock().installing = None;
        self.changed();
    }

    /// Tells open pages to read the report again.
    fn changed(&self) {
        let scanning = self.lock().scanning;
        self.publish(scanning);
    }
}

/// The install claim of [`Hardware::begin_install`]. Dropping it releases
/// the claim on every path: the job's end, a job that never ran (a failed
/// submit, a dropped request) and a panic inside the job.
struct InstallClaim(std::sync::Arc<Hardware>);

impl Drop for InstallClaim {
    fn drop(&mut self) {
        self.0.end_install();
    }
}

/// Starts the install of `package` → the job's id.
pub async fn start(
    state: &AppState,
    admin: &AuthUser,
    ip: String,
    package: &str,
) -> Result<String, Refusal> {
    let install = state.hardware.begin_install(package)?;
    let claim = InstallClaim(state.hardware.clone());
    let Some(script) = start_script(&install) else {
        drop(claim);
        return Err(Refusal::Failed(AppError::internal(
            "an unusual package name",
        )));
    };
    let actor = admin.clone();
    let job_state = state.clone();
    let job_install = install.clone();
    let spec = JobSpec::new("hardware.install", move |ctx: JobContext| async move {
        let claim = claim;
        let result = run_install(&ctx, &actor, &job_install, &script).await;
        let audit_log = AuditLog::new("hardware.install")
            .actor(&actor)
            .ip(ip)
            .object("hardware", "server");
        let audit_log = match &result {
            Ok(_) => audit_log
                .detail(format!("{}: installed", job_install.package))
                .success(),
            Err(e) => audit_log
                .detail(format!("{}: failed ({e})", job_install.package))
                .failure(),
        };
        audit::record_with_events(&job_state.db, &job_state.events, audit_log).await;
        if result.is_ok() {
            // The new userspace shows in the next probe; a Rescan that
            // cannot leave devices in use alone waits for the administrator.
            if let Err(in_use) = job_state.hardware.rescan().await {
                tracing::info!(message = %in_use.message, "no rescan after the install");
            }
        }
        drop(claim);
        result
    })
    .actor(admin)
    .message(format!("Installing {}", install.package));
    match state.jobs.submit(spec).await {
        Ok(job_id) => {
            state.hardware.set_install_job(&install.package, &job_id);
            Ok(job_id)
        }
        // The dropped job released the claim.
        Err(error) => Err(Refusal::Failed(error)),
    }
}

async fn run_install(
    ctx: &JobContext,
    user: &AuthUser,
    install: &Install,
    script: &str,
) -> Result<Value, AppError> {
    let unit = unit_name(install);
    run_unit(
        ctx,
        user,
        &unit,
        script,
        install.package.clone(),
        &install.package,
    )
    .await?;
    let client = TerminalClient::default();
    let account = user.username.to_ascii_lowercase();
    let check = format!(
        "dpkg-query -W -f='${{db:Status-Abbrev}}' {} 2>/dev/null",
        install.package
    );
    let there = client
        .run(user.id, &account, &check, 30)
        .await
        .map_err(helper_error)?
        .stdout
        .trim()
        == "ii";
    if !there {
        let said = unit_error_line(user, &unit).await;
        return Err(AppError::unavailable(format!(
            "{} was not installed: {said}",
            install.package
        )));
    }
    ctx.progress(1, 1, &format!("{} is installed", install.package))
        .await;
    Ok(json!({ "package": install.package, "version": install.version }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::hardware::{
        probe::Answer,
        tests::fixture_root,
        video::{Api, Codec, Direction, Failure},
        Memory, ProbeView,
    };

    fn row(device: &str, api: Api, codec: Codec, install: Option<Install>) -> VideoResult {
        VideoResult {
            device: device.to_string(),
            pci_address: None,
            api,
            codec,
            direction: Direction::Encode,
            element: None,
            confirmed: false,
            failure: Some(Failure::MissingElement),
            error: None,
            hint: None,
            install,
            ms: None,
            bytes: None,
            kept: false,
        }
    }

    #[test]
    fn only_listed_packages_with_plain_versions_pass() {
        for name in FIXED_PACKAGES {
            assert!(Install::new(name, None).is_some(), "{name}");
            assert!(
                Install::new(name, Some("1.2")).is_none(),
                "{name} + version"
            );
        }
        let encode = Install::new("libnvidia-encode-595", Some("595.112.07")).unwrap();
        assert_eq!(encode.version.as_deref(), Some("595.112.07"));
        assert!(Install::new("libnvidia-decode-595", Some("595.112.07")).is_some());
        assert!(Install::new("libnvidia-decode-550", Some("550.54")).is_some());
        for (name, version) in [
            ("libnvidia-encode-595", None),
            ("libnvidia-encode-595", Some("")),
            ("libnvidia-encode-595", Some("550.54")),
            ("libnvidia-encode-595", Some("595.1; reboot")),
            ("libnvidia-encode-595", Some("595.$(id)")),
            ("libnvidia-encode-595", Some("595..1")),
            ("libnvidia-encode-595", Some("595.")),
            ("libnvidia-encode-595", Some(".595")),
            ("libnvidia-encode-595", Some("595.1.2.3.4.5")),
            ("libnvidia-encode-", Some("595.1")),
            ("libnvidia-encode-5a5", Some("5a5.1")),
            ("libnvidia-encode-12345", Some("12345.1")),
            ("libnvidia-encode-595-server", Some("595.1")),
            ("libnvidia-compute-595", Some("595.1")),
            ("nvidia-driver-595", Some("595.1")),
            ("gstreamer1.0-plugins-base", None),
            ("gstreamer1.0-plugins-bad ", None),
            ("gstreamer1.0-plugins-bad;id", None),
            ("-o", None),
            ("", None),
        ] {
            assert!(Install::new(name, version).is_none(), "{name} {version:?}");
        }
        // A row read from a stored probe is checked again.
        let forged = Install {
            package: "bash".to_string(),
            version: None,
        };
        assert!(!forged.is_valid());
        assert!(start_script(&forged).is_none());
    }

    #[test]
    fn a_plain_package_script_checks_the_plan_for_removals() {
        let install = Install::new("gstreamer1.0-plugins-bad", None).unwrap();
        let script = start_script(&install).unwrap();
        assert!(script.starts_with("exec systemd-run "), "{script}");
        assert!(
            script.contains("--unit=rast-component-hw-gstreamer1.0-plugins-bad "),
            "{script}"
        );
        assert!(script.contains("apt-get update -q"), "{script}");
        assert!(
            script.contains("apt-get -s install --no-install-recommends gstreamer1.0-plugins-bad"),
            "{script}"
        );
        assert!(script.contains(r#"grep -Eq "^(Remv|Purg) ""#), "{script}");
        assert!(script.contains("case $? in 1) ;; *) echo"), "{script}");
        assert!(!script.contains("echo \"$sim\""), "{script}");
        assert!(script.contains(REFUSED_REMOVAL), "{script}");
        assert!(
            script.contains(
                "exec apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 gstreamer1.0-plugins-bad'"
            ),
            "{script}"
        );
        assert!(!script.contains("apt-cache madison"), "{script}");
        assert!(!script.contains("=$ver"), "{script}");
    }

    #[test]
    fn an_nvidia_script_pins_the_loaded_version_and_refuses_changes() {
        let install = Install::new("libnvidia-encode-595", Some("595.112.07")).unwrap();
        let script = start_script(&install).unwrap();
        assert!(
            script.contains("apt-cache madison libnvidia-encode-595"),
            "{script}"
        );
        assert!(script.contains(r#"[ "$u" = "595.112.07" ]"#), "{script}");
        // The epoch and the Debian revision come off with sed.
        assert!(
            script.contains(r#"sed -e "s/^[0-9]*://" -e "s/-[^-]*$//""#),
            "{script}"
        );
        assert!(
            script.contains(
                r#"apt-get -s install --no-install-recommends "libnvidia-encode-595=$ver""#
            ),
            "{script}"
        );
        // The plan must not upgrade, downgrade or remove anything.
        assert!(
            script.contains(r#"grep -Eq "^(Remv|Purg) |^Inst [^ ]+ \[""#),
            "{script}"
        );
        assert!(script.contains(REFUSED_DRIVER), "{script}");
        let simulate = script.find("apt-get -s install").unwrap();
        let guard = script.find(REFUSED_DRIVER).unwrap();
        let real = script.find("exec apt-get install").unwrap();
        assert!(simulate < guard && guard < real, "{script}");
        assert!(
            script.ends_with(r#"-o DPkg::Lock::Timeout=600 "libnvidia-encode-595=$ver"'"#),
            "{script}"
        );
    }

    #[test]
    fn scripts_hold_no_stray_quotes_or_metacharacters() {
        let mut installs: Vec<Install> = FIXED_PACKAGES
            .iter()
            .map(|p| Install::new(p, None).unwrap())
            .collect();
        installs.push(Install::new("libnvidia-encode-595", Some("595.112.07")).unwrap());
        installs.push(Install::new("libnvidia-decode-550", Some("550.54")).unwrap());
        for install in installs {
            let script = start_script(&install).unwrap();
            // One quoted description and one `sh -c` body: four single
            // quotes, none inside the body.
            assert_eq!(script.matches('\'').count(), 4, "{script}");
            let body = script.split("/bin/sh -c '").nth(1).unwrap();
            assert!(!body.trim_end_matches('\'').contains('\''), "{script}");
            // systemd-run would expand `${…}` itself (unknown names become
            // empty), so the body uses none.
            assert!(!body.contains("${"), "{script}");
            // The tokens that came from the suggestion are plain.
            let tokens = [Some(install.package.as_str()), install.version.as_deref()];
            for token in tokens.into_iter().flatten() {
                assert!(
                    token.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b"-.".contains(&b)),
                    "{token}"
                );
            }
            assert!(script.len() < 2000, "{script}");
            assert!(!script.contains('`'), "{script}");
            assert!(!script.contains('\n'), "{script}");
            assert!(unit_name(&install).len() < 100);
        }
    }

    #[test]
    fn the_report_groups_the_rows_per_package() {
        let bad = Install::new("gstreamer1.0-plugins-bad", None);
        let nv = Install::new("libnvidia-encode-595", Some("595.112.07"));
        let rows = vec![
            row("cpu", Api::Software, Codec::H264, bad.clone()),
            row("gpu", Api::Nvenc, Codec::H264, nv),
            row("gpu", Api::Vaapi, Codec::Hevc, bad),
            // AV1 on a GPU that has the plugin and the driver: no package.
            row("gpu", Api::Vaapi, Codec::Av1, None),
            // A row that was tampered with.
            row(
                "gpu",
                Api::Vaapi,
                Codec::H264,
                Some(Install {
                    package: "openssh-server".to_string(),
                    version: None,
                }),
            ),
        ];
        let list = suggestions(&rows);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].install.package, "gstreamer1.0-plugins-bad");
        assert_eq!(list[0].fixes.len(), 2);
        assert_eq!(list[1].install.version.as_deref(), Some("595.112.07"));
        let running = Running {
            package: "libnvidia-encode-595".to_string(),
            job_id: "job-1".to_string(),
        };
        let json = report(&rows, Some(&running));
        assert_eq!(json[0]["installing"], false);
        assert_eq!(json[0]["jobId"], Value::Null);
        assert_eq!(json[1]["installing"], true);
        assert_eq!(json[1]["jobId"], "job-1");
        assert_eq!(json[1]["fixes"][0]["api"], "nvenc");
        assert_eq!(report(&[], None), json!([]));
    }

    fn answer_with(rows: Vec<VideoResult>) -> Answer {
        serde_json::from_value(json!({
            "ok": true, "format": crate::hardware::PROBE_FORMAT, "state": "done",
            "message": null, "startedAt": 1, "finishedAt": 2, "tools": {"gstreamer": "1.28.2"},
            "nvml": null, "v4l2": [], "units": 0, "skipped": 0,
            "video": rows,
        }))
        .unwrap()
    }

    #[test]
    fn a_row_stored_before_the_button_has_no_suggestion() {
        let mut value = serde_json::to_value(row("cpu", Api::Software, Codec::H264, None)).unwrap();
        value.as_object_mut().unwrap().remove("install");
        let old: VideoResult = serde_json::from_value(value).unwrap();
        assert_eq!(old.install, None);
    }

    async fn hardware_at(root: std::path::PathBuf) -> (Hardware, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::connect(&dir.path().join("rast.db"), 1)
            .await
            .expect("database");
        let hardware = Hardware::build(
            db,
            crate::events::EventBus::new(),
            root,
            Some(Memory::default()),
            Some(TerminalClient::new("/nonexistent/helper.sock")),
        );
        (hardware, dir)
    }

    #[tokio::test]
    async fn the_install_is_claimed_for_a_suggested_package_only() {
        let (hardware, _dir) = hardware_at(fixture_root("nvidia")).await;
        hardware.inventory().await;
        let rows = vec![
            row(
                "gpu",
                Api::Nvenc,
                Codec::H264,
                Install::new("libnvidia-encode-595", Some("595.112.07")),
            ),
            row(
                "cpu",
                Api::Software,
                Codec::H264,
                Install::new("gstreamer1.0-plugins-ugly", None),
            ),
        ];
        hardware.lock().probe = ProbeView {
            state: "done".into(),
            message: None,
            from_cache: false,
            answer: Some(Arc::new(answer_with(rows))),
        };

        for name in ["gstreamer1.0-libav", "bash", "", "libnvidia-encode-550"] {
            assert!(
                matches!(hardware.begin_install(name), Err(Refusal::NotSuggested)),
                "{name}"
            );
        }
        // While a scan runs, the answer is "in progress".
        hardware.lock().scanning = true;
        assert!(matches!(
            hardware.begin_install("gstreamer1.0-plugins-ugly"),
            Err(Refusal::InProgress)
        ));
        hardware.lock().scanning = false;

        let claimed = hardware.begin_install("libnvidia-encode-595").unwrap();
        assert_eq!(claimed.version.as_deref(), Some("595.112.07"));
        // One at a time.
        assert!(matches!(
            hardware.begin_install("gstreamer1.0-plugins-ugly"),
            Err(Refusal::InProgress)
        ));
        let report = hardware.report().await;
        assert_eq!(report["install"][0]["package"], "libnvidia-encode-595");
        assert_eq!(report["install"][0]["installing"], true);
        hardware.set_install_job("libnvidia-encode-595", "job-7");
        assert_eq!(hardware.report().await["install"][0]["jobId"], "job-7");
        // Dropping the claim (a job that ended, never ran or panicked)
        // releases it.
        let hardware = Arc::new(hardware);
        drop(InstallClaim(hardware.clone()));
        assert!(hardware.begin_install("gstreamer1.0-plugins-ugly").is_ok());
    }

    #[tokio::test]
    async fn an_nvidia_package_needs_the_module_that_is_loaded_now() {
        // The probe suggests 595.112.07 but the module loaded now is 595.99.02.
        let (_dir, root) = crate::hardware::tests::copy_root("nvidia");
        std::fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let (hardware, _dir) = hardware_at(root).await;
        hardware.inventory().await;
        hardware.lock().probe = ProbeView {
            state: "done".into(),
            message: None,
            from_cache: false,
            answer: Some(Arc::new(answer_with(vec![row(
                "gpu",
                Api::Nvenc,
                Codec::H264,
                Install::new("libnvidia-encode-595", Some("595.112.07")),
            )]))),
        };
        assert!(matches!(
            hardware.begin_install("libnvidia-encode-595"),
            Err(Refusal::NotSuggested)
        ));
    }
}
