//! The Install button on Control Panel → Hardware: adds the userspace a
//! video row misses, with the package manager of the server's own
//! distribution (`docs/BROWSER-DESIGN.md` §17.17 and §17.18).
//!
//! * A video row names a [`Need`](super::needs::Need); RAST turns it into a
//!   package of the distribution it reads at that moment (apt, dnf, zypper
//!   or pacman), and nothing but a name from the tables ever reaches a
//!   script ([`Install::new`]).
//! * `POST /api/hardware/install` accepts only a package the current probe
//!   suggests, runs the manager in a unit of its own through the same job and
//!   root helper machinery as server components, and starts a Rescan when
//!   the package is there ([`scripts`], [`checks`]).
//! * Every script simulates first and refuses a plan that would change an
//!   installed package. NVIDIA libraries install at exactly the loaded kernel
//!   module's version: a driver that differs from its module leaves the GPU
//!   unusable until a restart. When the distribution has no package at that
//!   version, the script prints the fallback marker
//!   ([`scripts::FALLBACK_MARKER`]) and the job reads it
//!   ([`checks::fallback_reason`]).
//! * NVIDIA's own download answers what the distribution cannot, inside the
//!   same Install: the job downloads the installer of the loaded driver's
//!   version, the root helper unpacks only the video libraries into RAST's
//!   folder, and the job and its audit line say which source was used
//!   ([`nvidia_download`], [`super::nvidia_dir`]). The download starts when
//!   the script prints the fallback marker, or at once for a suggestion whose
//!   source is NVIDIA.
//! * Repositories are only read: a package from one that is off is shown
//!   with its name and how-to link, and `POST` answers `repository_off`.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    error::AppError,
    jobs::{JobContext, JobSpec},
    packages::components::{helper_error, run_unit, unit_error_line},
    state::AppState,
    terminal::TerminalClient,
};

use super::{
    detect::Inventory,
    distro::{nvidia_marker, valid_marker, Family, Flavor, Manager, Repositories, System},
    makeself::Arch,
    needs::{listed_packages, nvidia_listed, DriverOwner, Need, Resolver, Source, Suggestion},
    nvidia_download::{self, Done},
    video::VideoResult,
    Hardware,
};

pub mod checks;
pub mod scripts;

/// The longest driver version (`595.112.07`) accepted.
const MAX_VERSION_PARTS: usize = 5;
const MAX_PART_DIGITS: usize = 8;
/// The distribution is read again after this long.
const DISTRO_TTL: Duration = Duration::from_secs(10);
/// Owner answers kept (per inventory fingerprint and driver version).
const MAX_OWNERS: usize = 16;

/// Digits and dots only: `595.112.07`.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() <= MAX_VERSION_PARTS
        && parts.iter().all(|p| {
            !p.is_empty() && p.len() <= MAX_PART_DIGITS && p.bytes().all(|b| b.is_ascii_digit())
        })
}

/// A package the Install button may add, in the form a script is built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Install {
    pub package: String,
    pub manager: Manager,
    pub flavor: Flavor,
    /// The exact upstream version (NVIDIA libraries), else `None`.
    pub version: Option<String>,
    /// The driver file whose owner the script checks again as root (NVIDIA
    /// libraries from the distribution).
    pub marker: Option<String>,
    /// NVIDIA's download answers what the distribution cannot.
    pub fallback_nvidia: bool,
}

/// Letters, digits and `+-._`, not starting with `-`.
fn plain_token(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-._".contains(&b))
}

impl Install {
    /// The install of `package` (at `version`, with the driver file
    /// `marker`), when the manager fits the flavor, the name is one the
    /// tables list for it and the NVIDIA values pass their checks: `None`
    /// for anything else.
    pub fn new(
        manager: Manager,
        flavor: Flavor,
        package: &str,
        version: Option<&str>,
        marker: Option<&str>,
        fallback_nvidia: bool,
    ) -> Option<Self> {
        let fits = matches!(
            (manager, flavor),
            (Family::Apt, Flavor::Debian | Flavor::Ubuntu)
                | (Family::Dnf, Flavor::Fedora | Flavor::El)
                | (Family::Zypper, Flavor::Opensuse)
                | (Family::Pacman, Flavor::Arch)
        );
        if !fits || !plain_token(package) {
            return None;
        }
        let valid = match version {
            Some(v) => {
                valid_version(v)
                    && manager != Family::Pacman
                    && nvidia_listed(flavor, package, v)
                    && marker.is_some_and(|m| valid_marker(m, v))
            }
            None => {
                marker.is_none() && !fallback_nvidia && listed_packages(flavor).contains(&package)
            }
        };
        valid.then(|| Self {
            package: package.to_string(),
            manager,
            flavor,
            version: version.map(str::to_string),
            marker: marker.map(str::to_string),
            fallback_nvidia,
        })
    }

    /// Passes [`Install::new`]'s checks.
    pub fn is_valid(&self) -> bool {
        Self::new(
            self.manager,
            self.flavor,
            &self.package,
            self.version.as_deref(),
            self.marker.as_deref(),
            self.fallback_nvidia,
        )
        .is_some()
    }
}

/// The unit that installs `install`.
pub fn unit_name(install: &Install) -> String {
    format!("rast-component-hw-{}", install.package)
}

/// Sixteen hex digits that tie a unit's fallback marker to its claim.
fn new_nonce() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ------------------------------------------------------------- report

/// What a report is built from besides the probe: the distribution, its
/// repositories and the owner of the loaded NVIDIA driver.
#[derive(Debug, Clone)]
pub struct Context {
    pub system: System,
    pub repos: Repositories,
    /// The driver's owner per module version.
    pub owners: BTreeMap<String, DriverOwner>,
    /// The browser-session needs that are missing, while an installed app
    /// declares `app.server.sessions` (§18.11).
    pub session: Vec<super::needs::NeedId>,
}

impl Context {
    /// A system without any of it (nothing is suggested to install).
    pub fn unknown() -> Self {
        Self {
            system: System::read(std::path::Path::new("/nonexistent")),
            repos: Repositories::default(),
            owners: BTreeMap::new(),
            session: Vec::new(),
        }
    }

    pub fn resolver(&self) -> Resolver<'_> {
        Resolver {
            system: &self.system,
            repos: &self.repos,
            owners: &self.owners,
            arch: std::env::consts::ARCH,
        }
    }
}

/// One package the report suggests and what it fixes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The suggestion of the first need that named the package.
    pub suggestion: Suggestion,
    /// Every need the package fixes, once each.
    pub needs: Vec<Need>,
    /// The rows it fixes: (device, PCI address, API, codec, direction).
    pub fixes: Vec<Value>,
    /// Some video row or the GStreamer tools name the package (`for`:
    /// `video`); otherwise only a browser session needs it (`sessions`).
    pub video: bool,
}

impl Entry {
    pub fn package(&self) -> &str {
        self.suggestion.package.as_deref().unwrap_or_default()
    }

    pub fn version(&self) -> Option<&str> {
        self.suggestion.need.version.as_deref()
    }
}

/// The distinct packages the rows suggest, in the rows' order, each with the
/// rows it fixes. Rows without a need, and needs that no package serves on
/// this system, are left out; so are rows stored by an earlier build that
/// name an unlisted package. With `no_tool` (the probe found no
/// `gst-launch-1.0`) the GStreamer tools come last, fixing no row.
pub fn entries(rows: &[VideoResult], no_tool: bool, ctx: &Context) -> Vec<Entry> {
    let resolver = ctx.resolver();
    let mut out: Vec<Entry> = Vec::new();
    for row in rows {
        let Some(need) = row.need_of() else {
            continue;
        };
        let suggestion = resolver.resolve(&need);
        let Some(package) = suggestion.package.clone() else {
            continue;
        };
        let fix = json!({
            "device": row.device,
            "pciAddress": row.pci_address,
            "api": row.api,
            "codec": row.codec,
            "direction": row.direction,
        });
        match out.iter_mut().find(|e| e.package() == package) {
            Some(found) => {
                if !found.needs.contains(&need) {
                    found.needs.push(need);
                }
                found.fixes.push(fix);
            }
            None => out.push(Entry {
                suggestion,
                needs: vec![need],
                fixes: vec![fix],
                video: true,
            }),
        }
    }
    if no_tool {
        let need = Need::new(super::needs::NeedId::GstTools);
        let suggestion = resolver.resolve(&need);
        if suggestion.package.is_some()
            && !out
                .iter()
                .any(|e| e.suggestion.package == suggestion.package)
        {
            out.push(Entry {
                suggestion,
                needs: vec![need],
                fixes: Vec::new(),
                video: true,
            });
        }
    }
    out
}

/// [`entries`] and the missing browser-session needs `session` (§18.11): a
/// need whose package a video row already suggests joins that entry; the
/// others follow, in the order given. A need with no package on this system
/// stays when the tables name a manual page for it (Ubuntu's Chromium): an
/// entry without a package, which no install accepts.
pub fn entries_with_sessions(rows: &[VideoResult], no_tool: bool, ctx: &Context) -> Vec<Entry> {
    let mut out = entries(rows, no_tool, ctx);
    let resolver = ctx.resolver();
    for id in ctx.session.iter().filter(|id| id.is_session()) {
        let need = Need::new(*id);
        let suggestion = resolver.resolve(&need);
        let Some(package) = suggestion.package.clone() else {
            if suggestion.manual.is_some() {
                out.push(Entry {
                    suggestion,
                    needs: vec![need],
                    fixes: Vec::new(),
                    video: false,
                });
            }
            continue;
        };
        match out.iter_mut().find(|e| e.package() == package) {
            Some(found) => {
                if !found.needs.contains(&need) {
                    found.needs.push(need);
                }
            }
            None => out.push(Entry {
                suggestion,
                needs: vec![need],
                fixes: Vec::new(),
                video: false,
            }),
        }
    }
    out
}

/// The rows as the API shows them: each with its computed `install`
/// (§17.18.8) and its `need`.
pub fn rows_json(rows: &[VideoResult], ctx: &Context) -> Value {
    let resolver = ctx.resolver();
    Value::Array(
        rows.iter()
            .map(|row| {
                let mut value = serde_json::to_value(row).unwrap_or(Value::Null);
                let need = row.need_of();
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "need".into(),
                        need.as_ref().map_or(Value::Null, |n| json!(n)),
                    );
                    object.insert(
                        "install".into(),
                        need.map_or(Value::Null, |n| resolver.resolve(&n).row_json()),
                    );
                }
                value
            })
            .collect(),
    )
}

/// The `install` array of `GET /api/hardware`.
pub fn report(
    rows: &[VideoResult],
    no_tool: bool,
    ctx: &Context,
    running: Option<&Running>,
) -> Value {
    Value::Array(
        entries_with_sessions(rows, no_tool, ctx)
            .into_iter()
            .map(|e| {
                let mine = running.filter(|r| !e.package().is_empty() && r.package == e.package());
                let s = &e.suggestion;
                let mut entry = json!({
                    "for": if e.video { "video" } else { "sessions" },
                    "package": s.package,
                    "manager": s.manager.map(Manager::as_str),
                    "version": s.need.version,
                    "source": s.source,
                    "fallback": s.fallback_nvidia.then_some("nvidia"),
                    "repository": s.repository_json(),
                    "licenseUrl": license_url(s, ctx),
                    "needs": e.needs.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
                    "labels": e.needs.iter().map(|n| n.id.label()).collect::<Vec<_>>(),
                    "fixes": e.fixes,
                    "installing": mine.is_some(),
                    "jobId": mine.and_then(|r| (!r.job_id.is_empty()).then(|| r.job_id.clone())),
                });
                if let Some(object) = entry.as_object_mut() {
                    // The first need names the row on the page.
                    let first = e.needs.first().map(|n| n.id);
                    object.insert("need".into(), json!(first.map(|id| id.as_str())));
                    object.insert("label".into(), json!(first.map(|id| id.label())));
                    object.insert("upstream".into(), json!(first.map(|id| id.upstream())));
                    // Only an entry with a page of its own carries the key.
                    if let Some(manual) = s.manual {
                        object.insert(
                            "manual".into(),
                            json!({"name": manual.name, "url": manual.url}),
                        );
                    }
                }
                entry
            })
            .collect(),
    )
}

/// The license NVIDIA's download comes under (its `license.txt` beside the
/// installer), for a suggestion that can take NVIDIA's download: the page
/// shows the line before Install. `null` for everything else.
fn license_url(suggestion: &Suggestion, ctx: &Context) -> Value {
    let uses_download = suggestion.source == Some(Source::Nvidia) || suggestion.fallback_nvidia;
    let url = suggestion
        .need
        .version
        .as_deref()
        .zip(Arch::parse(ctx.resolver().arch))
        .filter(|_| uses_download)
        .map(|(version, arch)| nvidia_download::Source::nvidia().license_url(arch, version));
    url.map_or(Value::Null, Value::String)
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
    /// The package comes from a repository that is off (its entry in
    /// `install[]`: name, how-to link).
    RepositoryOff(Value),
    /// NVIDIA's download needs a root helper newer than the one that runs
    /// (`hardware` of [`crate::terminal::HARDWARE_NVIDIA_SINCE`]): it needs a
    /// restart.
    HelperRestart,
    Failed(AppError),
}

/// NVIDIA's download for the loaded driver, as a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NvidiaPlan {
    /// `NVIDIA-Linux-x86_64-595.112.07`, the name the report shows.
    pub package: String,
    pub version: String,
    pub arch: Arch,
}

/// What an Install does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// The distribution's package manager, with NVIDIA's download behind it
    /// when `install.fallback_nvidia`.
    Distro(Install),
    /// NVIDIA's download from the start.
    Nvidia(NvidiaPlan),
}

/// A claimed install: what to run and the nonce of its fallback marker.
#[derive(Debug, Clone)]
pub struct Claim {
    pub plan: Plan,
    pub nonce: String,
    /// What the install fixes, as the page names it ("Intel VA-API driver").
    pub label: String,
}

impl Claim {
    /// The package manager's install, when the plan has one.
    pub fn install(&self) -> Option<&Install> {
        match &self.plan {
            Plan::Distro(install) => Some(install),
            Plan::Nvidia(_) => None,
        }
    }

    /// The name the report and the job give the install.
    pub fn package(&self) -> &str {
        match &self.plan {
            Plan::Distro(install) => &install.package,
            Plan::Nvidia(plan) => &plan.package,
        }
    }
}

impl Hardware {
    /// The root the inventory and the distribution are read below.
    fn effective_root(&self) -> std::path::PathBuf {
        self.test_root
            .get()
            .cloned()
            .unwrap_or_else(|| self.root.clone())
    }

    /// The distribution, its repositories (cached for 10 s) and the owner of
    /// the loaded NVIDIA driver (cached per inventory fingerprint).
    pub(crate) async fn install_context(
        &self,
        inventory: &Inventory,
        rows: &[VideoResult],
    ) -> Arc<Context> {
        let root = self.effective_root();
        let cached = self
            .distro
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(at, at_root, _)| at.elapsed() < DISTRO_TTL && *at_root == root)
            .map(|(_, _, pair)| pair.clone());
        let pair = match cached {
            Some(pair) => pair,
            None => {
                let read_root = root.clone();
                let read = tokio::task::spawn_blocking(move || {
                    let system = System::read(&read_root);
                    let repos = Repositories::read(&read_root, system.family);
                    (system, repos)
                })
                .await;
                let pair = Arc::new(read.unwrap_or_else(|_| {
                    (
                        System::read(std::path::Path::new("/nonexistent")),
                        Repositories::default(),
                    )
                }));
                *self.distro.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((Instant::now(), root.clone(), pair.clone()));
                pair
            }
        };
        let (system, repos) = (&pair.0, &pair.1);
        let mut owners = BTreeMap::new();
        if let Some(manager) = system.manager {
            let versions: BTreeSet<String> = rows
                .iter()
                .filter_map(|r| r.need_of())
                .filter_map(|n| n.version)
                .collect();
            for version in versions {
                if let Some(owner) = self
                    .driver_owner(manager, &root, &inventory.fingerprint, &version)
                    .await
                {
                    owners.insert(version, owner);
                }
            }
        }
        Arc::new(Context {
            system: system.clone(),
            repos: repos.clone(),
            owners,
            session: self.session_needs().await,
        })
    }

    /// The package that owns the loaded driver's userspace at `version`.
    async fn driver_owner(
        &self,
        manager: Manager,
        root: &std::path::Path,
        fingerprint: &str,
        version: &str,
    ) -> Option<DriverOwner> {
        let key = (fingerprint.to_string(), version.to_string());
        if let Some(known) = self
            .owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return known.clone();
        }
        let lookup = self.owner.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (root, wanted) = (root.to_path_buf(), version.to_string());
        let found = tokio::task::spawn_blocking(move || {
            let marker = nvidia_marker(&root, &wanted)?;
            let package = lookup.owner(manager, &marker)?;
            Some(DriverOwner { marker, package })
        })
        .await
        .ok()
        .flatten();
        let mut owners = self.owners.lock().unwrap_or_else(|e| e.into_inner());
        if owners.len() >= MAX_OWNERS {
            owners.clear();
        }
        owners.insert(key, found.clone());
        found
    }

    /// Answers the owner lookups of this server's tests (the owner is a
    /// package-manager query in production).
    #[doc(hidden)]
    pub fn set_owner_for_tests(&self, owner: Arc<dyn super::distro::OwnerLookup>) {
        *self.owner.lock().unwrap_or_else(|e| e.into_inner()) = owner;
        self.owners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// The suggestions of the current probe.
    async fn current_entries(&self) -> Option<(Arc<Inventory>, Arc<Context>, Vec<Entry>)> {
        let (inventory, probe_answer, no_tool) = {
            let shared = self.lock();
            (
                shared.inventory.clone()?,
                shared.probe.answer.clone()?,
                shared.probe.state == "no-tool",
            )
        };
        let ctx = self.install_context(&inventory, &probe_answer.video).await;
        // An entry without a package (a manual page only) installs nothing.
        let list = entries_with_sessions(&probe_answer.video, no_tool, &ctx)
            .into_iter()
            .filter(|e| !e.package().is_empty())
            .collect();
        Some((inventory, ctx, list))
    }

    /// Claims the install of `package`: it must be suggested by the current
    /// probe (and, for an NVIDIA library, match the driver module loaded
    /// now), its repository must be on, and no install or scan may run.
    pub(crate) async fn begin_install(&self, package: &str) -> Result<Claim, Refusal> {
        let busy = |shared: &super::Shared| shared.scanning || shared.installing.is_some();
        if busy(&self.lock()) {
            return Err(Refusal::InProgress);
        }
        let (inventory, ctx, list) = self.current_entries().await.ok_or(Refusal::NotSuggested)?;
        let entry = list
            .into_iter()
            .find(|e| e.package() == package)
            .ok_or(Refusal::NotSuggested)?;
        if let Some(version) = entry.version() {
            let loaded = inventory.gpus.iter().any(|g| {
                g.nvidia.as_ref().and_then(|n| n.kernel_module.as_deref()) == Some(version)
            });
            if !loaded {
                return Err(Refusal::NotSuggested);
            }
        }
        let s = &entry.suggestion;
        if s.repository.is_some() && !s.repository_enabled {
            return Err(Refusal::RepositoryOff(s.repository_json()));
        }
        let label = entry
            .needs
            .iter()
            .map(|n| n.id.label())
            .collect::<Vec<_>>()
            .join(", ");
        if s.source == Some(Source::Nvidia) {
            let version = entry.version().ok_or(Refusal::NotSuggested)?;
            let arch = Arch::parse(self.resolver_arch()).ok_or(Refusal::NotSuggested)?;
            // The download goes through the root helper's `nvidia-libs`.
            match self.helper_version().await {
                Some(v) if v >= u64::from(crate::terminal::HARDWARE_NVIDIA_SINCE) => {}
                Some(_) => return Err(Refusal::HelperRestart),
                None => return Err(Refusal::Failed(AppError::unavailable(
                    "Installing from NVIDIA needs Terminal turned on (sudo rast terminal enable)",
                ))),
            }
            let plan = NvidiaPlan {
                package: format!("NVIDIA-Linux-{}-{version}", arch.as_str()),
                version: version.to_string(),
                arch,
            };
            if plan.package != entry.package() {
                return Err(Refusal::NotSuggested);
            }
            {
                let mut shared = self.lock();
                if busy(&shared) {
                    return Err(Refusal::InProgress);
                }
                shared.installing = Some(Running {
                    package: plan.package.clone(),
                    job_id: String::new(),
                });
            }
            self.changed();
            return Ok(Claim {
                plan: Plan::Nvidia(plan),
                nonce: new_nonce(),
                label,
            });
        }
        let install = s
            .manager
            .zip(ctx.system.flavor)
            .and_then(|(manager, flavor)| {
                Install::new(
                    manager,
                    flavor,
                    entry.package(),
                    entry.version(),
                    s.marker.as_deref(),
                    s.fallback_nvidia,
                )
            })
            .ok_or_else(|| Refusal::Failed(AppError::internal("an unusual package name")))?;
        {
            let mut shared = self.lock();
            if busy(&shared) {
                return Err(Refusal::InProgress);
            }
            shared.installing = Some(Running {
                package: install.package.clone(),
                job_id: String::new(),
            });
        }
        self.changed();
        Ok(Claim {
            plan: Plan::Distro(install),
            nonce: new_nonce(),
            label,
        })
    }

    /// `x86_64` or `aarch64` (RAST's own build).
    fn resolver_arch(&self) -> &'static str {
        std::env::consts::ARCH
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

/// How an install ended, for the job and its audit line.
#[derive(Debug)]
enum End {
    /// The package manager installed it.
    Installed(Value),
    /// The script asked for NVIDIA's download, with its reason.
    NeedsDownload(String),
}

/// What the job did, in the words of the audit line.
#[derive(Debug, Clone, Default)]
struct Trail {
    /// Why the distribution's package was not used ("apt has no … at …").
    reason: Option<String>,
}

/// The audit line of a distribution install that ended.
fn distro_detail(label: &str, install: &Install, error: Option<&AppError>) -> String {
    let what = format!("{} with {}", install.package, install.manager.as_str());
    match error {
        None => format!("{label}: {what}: installed"),
        Some(e) => format!("{label}: {what}: failed ({e})"),
    }
}

/// The audit line of an install from NVIDIA's download that ended: the
/// source is named, the hash is shortened, no address appears.
fn nvidia_detail(
    label: &str,
    package: &str,
    trail: &Trail,
    result: &Result<Done, AppError>,
) -> String {
    let because = trail
        .reason
        .as_deref()
        .map(|r| format!("{r}; "))
        .unwrap_or_default();
    match result {
        Ok(done) => {
            let names: Vec<&str> = done.files.iter().map(|f| f.name.as_str()).collect();
            format!(
                "{label}: {because}{package} from NVIDIA (sha256 {}…): kept {}",
                done.sha256.get(..8).unwrap_or(&done.sha256),
                names.join(", ")
            )
        }
        Err(e) => format!("{label}: {because}{package} from NVIDIA: failed ({e})"),
    }
}

/// The job's result for an install from NVIDIA's download.
fn nvidia_result(done: &Done, fallback: bool) -> Value {
    json!({
        "package": done.package,
        "version": done.version,
        "source": "nvidia",
        "fallback": fallback,
        "file": done.file,
        "sha256": done.sha256,
        "files": done.files,
        "removed": done.removed,
    })
}

/// Downloads NVIDIA's installer and has the root helper keep its video
/// libraries, with the job's progress. `reason` says why the distribution
/// was left (shown first in the job's message).
async fn run_nvidia(
    ctx: &JobContext,
    hardware: &Hardware,
    plan: &NvidiaPlan,
    reason: Option<&str>,
) -> Result<Done, AppError> {
    let start = match reason {
        Some(reason) => format!("{reason}; downloading from NVIDIA"),
        None => "Downloading from NVIDIA".to_string(),
    };
    ctx.progress(0, 0, &start).await;
    let inventory = hardware.inventory().await;
    let want = nvidia_download::want_for(&inventory, &plan.version);
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<(u64, u64, String)>();
    let report: nvidia_download::Report = Arc::new(move |done, total, message| {
        let _ = sender.send((done, total, message));
    });
    let forwarder = {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            while let Some((done, total, message)) = receiver.recv().await {
                ctx.progress(done, total, &message).await;
            }
        })
    };
    let result =
        nvidia_download::install(hardware, &plan.version, want, ctx.cancel_flag(), report).await;
    // `install` held the last sender; the forwarder ends with it.
    let _ = forwarder.await;
    result
}

/// Starts the install of `package` → the job's id.
pub async fn start(
    state: &AppState,
    admin: &AuthUser,
    ip: String,
    package: &str,
) -> Result<String, Refusal> {
    let Claim { plan, nonce, label } = state.hardware.begin_install(package).await?;
    let claim = InstallClaim(state.hardware.clone());
    let name = match &plan {
        Plan::Distro(install) => install.package.clone(),
        Plan::Nvidia(plan) => plan.package.clone(),
    };
    let script = match &plan {
        Plan::Distro(install) => {
            let Some(script) = scripts::start_script(install, &nonce, scripts::Mode::Full) else {
                drop(claim);
                return Err(Refusal::Failed(AppError::internal(
                    "an unusual package name",
                )));
            };
            Some(script)
        }
        Plan::Nvidia(_) => None,
    };
    let message = match &plan {
        Plan::Distro(install) => {
            format!(
                "Installing {} with {}",
                install.package,
                install.manager.as_str()
            )
        }
        Plan::Nvidia(_) => "Downloading from NVIDIA".to_string(),
    };
    let actor = admin.clone();
    let job_state = state.clone();
    let spec = JobSpec::new("hardware.install", move |ctx: JobContext| async move {
        let claim = claim;
        let hardware = job_state.hardware.clone();
        let mut trail = Trail::default();
        // The package manager first; NVIDIA's download when the script asked
        // for it, or from the start for an NVIDIA suggestion.
        let (detail, outcome): (String, Result<Value, AppError>) = match &plan {
            Plan::Distro(install) => {
                let script = script.as_deref().unwrap_or_default();
                match run_install(&ctx, &actor, install, script, &nonce).await {
                    Ok(End::Installed(value)) => (distro_detail(&label, install, None), Ok(value)),
                    Ok(End::NeedsDownload(reason)) => {
                        let nvidia = install.version.as_deref().and_then(|version| {
                            Arch::parse(std::env::consts::ARCH).map(|arch| NvidiaPlan {
                                package: format!("NVIDIA-Linux-{}-{version}", arch.as_str()),
                                version: version.to_string(),
                                arch,
                            })
                        });
                        match nvidia {
                            Some(nvidia) => {
                                trail.reason = Some(reason.clone());
                                let done =
                                    run_nvidia(&ctx, &hardware, &nvidia, Some(&reason)).await;
                                let detail = nvidia_detail(&label, &nvidia.package, &trail, &done);
                                (detail, done.map(|d| nvidia_result(&d, true)))
                            }
                            None => {
                                let error = AppError::unavailable(reason);
                                (distro_detail(&label, install, Some(&error)), Err(error))
                            }
                        }
                    }
                    Err(error) => (distro_detail(&label, install, Some(&error)), Err(error)),
                }
            }
            Plan::Nvidia(nvidia) => {
                let done = run_nvidia(&ctx, &hardware, nvidia, None).await;
                let detail = nvidia_detail(&label, &nvidia.package, &trail, &done);
                (detail, done.map(|d| nvidia_result(&d, false)))
            }
        };
        let audit_log = AuditLog::new("hardware.install")
            .actor(&actor)
            .ip(ip)
            .object("hardware", "server")
            .detail(detail);
        let audit_log = if outcome.is_ok() {
            audit_log.success()
        } else {
            audit_log.failure()
        };
        audit::record_with_events(&job_state.db, &job_state.events, audit_log).await;
        if outcome.is_ok() {
            // A session need may be met now: the next report asks the
            // helper again instead of reading its 10 s answer.
            job_state.sessions.forget_requirements();
            // The new userspace shows in the next probe; a Rescan that
            // cannot leave devices in use alone waits for the administrator.
            if let Err(in_use) = job_state.hardware.rescan_after_install().await {
                tracing::info!(message = %in_use.message, "no rescan after the install");
            }
        }
        drop(claim);
        outcome
    })
    .actor(admin)
    .message(message);
    match state.jobs.submit(spec).await {
        Ok(job_id) => {
            state.hardware.set_install_job(&name, &job_id);
            Ok(job_id)
        }
        // The dropped job released the claim.
        Err(error) => Err(Refusal::Failed(error)),
    }
}

/// The unit's last journal lines.
async fn unit_tail(user: &AuthUser, unit: &str) -> String {
    let client = TerminalClient::default();
    let account = user.username.to_ascii_lowercase();
    client
        .run(
            user.id,
            &account,
            &format!("journalctl -u {unit} -n 15 -o cat --no-pager 2>/dev/null"),
            30,
        )
        .await
        .map(|o| o.stdout)
        .unwrap_or_default()
}

async fn run_install(
    ctx: &JobContext,
    user: &AuthUser,
    install: &Install,
    script: &str,
    nonce: &str,
) -> Result<End, AppError> {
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
    let check = checks::check_command(install)
        .ok_or_else(|| AppError::internal("an unusual package name"))?;
    let answer = client
        .run(user.id, &account, &check, 30)
        .await
        .map_err(helper_error)?;
    if !checks::is_installed(install.manager, answer.exit_code, &answer.stdout) {
        if install.fallback_nvidia {
            // The script asked for NVIDIA's download: its reason is in the
            // unit's journal, behind this claim's nonce.
            let tail = unit_tail(user, &unit).await;
            if let Some(reason) = checks::fallback_reason(&tail, nonce) {
                return Ok(End::NeedsDownload(reason));
            }
        }
        let said = unit_error_line(user, &unit).await;
        return Err(AppError::unavailable(format!(
            "{} was not installed: {said}",
            install.package
        )));
    }
    ctx.progress(1, 1, &format!("{} is installed", install.package))
        .await;
    Ok(End::Installed(
        json!({ "package": install.package, "version": install.version, "source": "distro" }),
    ))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path, sync::Arc};

    use super::*;
    use crate::hardware::{
        distro::FixedOwner,
        needs::{LegacyInstall, NeedId},
        probe::Answer,
        tests::{copy_root, FakeHelper},
        video::{Api, Codec, Direction, Failure},
        Memory, ProbeView,
    };

    const MARKER: &str = "/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07";

    fn row(device: &str, api: Api, codec: Codec, need: Option<Need>) -> VideoResult {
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
            need,
            install: None,
            ms: None,
            bytes: None,
            kept: false,
        }
    }

    fn need(id: NeedId) -> Option<Need> {
        Some(Need::new(id))
    }

    fn nvidia(id: NeedId) -> Option<Need> {
        Need::nvidia(id, "595.112.07")
    }

    /// A context for `os_release` with the manager's files present.
    fn context(
        os_release: &str,
        files: &[&str],
        owner: Option<(&str, &str)>,
    ) -> (tempfile::TempDir, Context) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/os-release"), os_release).unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        fs::create_dir_all(root.join("etc/apt")).unwrap();
        fs::write(
            root.join("etc/apt/sources.list"),
            "deb http://x/ s main universe multiverse\n",
        )
        .unwrap();
        let system = System::read(root);
        let repos = Repositories::read(root, system.family);
        let mut owners = BTreeMap::new();
        if let Some((version, package)) = owner {
            owners.insert(
                version.to_string(),
                DriverOwner {
                    marker: format!("/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.{version}"),
                    package: package.to_string(),
                },
            );
        }
        (
            dir,
            Context {
                system,
                repos,
                owners,
                session: Vec::new(),
            },
        )
    }

    fn os(name: &str) -> String {
        fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/os-release")
                .join(name),
        )
        .unwrap()
    }

    fn ubuntu() -> (tempfile::TempDir, Context) {
        context(
            &os("ubuntu-2604"),
            &[
                "usr/bin/apt-get",
                "usr/bin/dpkg-query",
                "sys/module/nvidia/version",
            ],
            Some(("595.112.07", "libnvidia-compute-595")),
        )
    }

    #[test]
    fn installs_come_from_the_tables_only() {
        let ok = Install::new(
            Manager::Apt,
            Flavor::Ubuntu,
            "gstreamer1.0-plugins-bad",
            None,
            None,
            false,
        )
        .unwrap();
        assert!(ok.is_valid());
        assert_eq!(unit_name(&ok), "rast-component-hw-gstreamer1.0-plugins-bad");
        let nv = Install::new(
            Manager::Apt,
            Flavor::Ubuntu,
            "libnvidia-encode-595",
            Some("595.112.07"),
            Some(MARKER),
            true,
        )
        .unwrap();
        assert!(nv.is_valid());
        for (package, version, marker) in [
            ("libnvidia-encode-595", Some("595.1; reboot"), Some(MARKER)),
            ("libnvidia-encode-595", None, None),
            ("libnvidia-encode-595-server-x", Some("595.1"), Some(MARKER)),
            ("openssh-server", None, None),
        ] {
            assert!(
                Install::new(
                    Manager::Apt,
                    Flavor::Ubuntu,
                    package,
                    version,
                    marker,
                    false
                )
                .is_none(),
                "{package}"
            );
        }
        // A value forged after the fact is caught.
        let mut forged = ok.clone();
        forged.package = "bash".into();
        assert!(!forged.is_valid());
        assert!(scripts::start_script(&forged, "0123456789abcdef", scripts::Mode::Full).is_none());
        for good in ["595", "595.112.07", "1"] {
            assert!(valid_version(good) || good == "595", "{good}");
        }
        for bad in [
            "",
            ".",
            "595.",
            ".1",
            "5..1",
            "1.2.3.4.5.6",
            "595.1;id",
            "123456789.1",
        ] {
            assert!(!valid_version(bad), "{bad}");
        }
    }

    #[test]
    fn the_report_groups_the_rows_per_package() {
        let (_d, ctx) = ubuntu();
        let rows = vec![
            row("cpu", Api::Software, Codec::H264, need(NeedId::GstParsers)),
            row("gpu", Api::Nvenc, Codec::H264, nvidia(NeedId::NvidiaEncode)),
            row("gpu", Api::Vaapi, Codec::Hevc, need(NeedId::GstVa)),
            // AV1 on a GPU that has the plugin and the driver: no need.
            row("gpu", Api::Vaapi, Codec::Av1, None),
            // A row of an earlier build that names a package outside the list.
            VideoResult {
                install: Some(LegacyInstall {
                    package: "openssh-server".to_string(),
                    version: None,
                }),
                ..row("gpu", Api::Vaapi, Codec::H264, None)
            },
            // And one it can name: the same package as the parsers.
            VideoResult {
                install: Some(LegacyInstall {
                    package: "gstreamer1.0-plugins-bad".to_string(),
                    version: None,
                }),
                ..row("gpu", Api::Nvenc, Codec::Hevc, None)
            },
        ];
        let list = entries(&rows, false, &ctx);
        assert_eq!(list.len(), 2, "{list:?}");
        assert_eq!(list[0].package(), "gstreamer1.0-plugins-bad");
        assert_eq!(list[0].fixes.len(), 3);
        assert_eq!(
            list[0].needs.iter().map(|n| n.id).collect::<Vec<_>>(),
            [NeedId::GstParsers, NeedId::GstVa, NeedId::GstNvcodec]
        );
        assert_eq!(list[1].package(), "libnvidia-encode-595");
        assert_eq!(list[1].version(), Some("595.112.07"));
        let running = Running {
            package: "libnvidia-encode-595".to_string(),
            job_id: "job-1".to_string(),
        };
        let json = report(&rows, false, &ctx, Some(&running));
        assert_eq!(json[0]["installing"], false);
        assert_eq!(json[0]["jobId"], Value::Null);
        assert_eq!(json[0]["manager"], "apt");
        assert_eq!(json[0]["source"], "distro");
        assert_eq!(json[0]["labels"][1], "GStreamer VA-API plugin");
        assert_eq!(json[1]["installing"], true);
        assert_eq!(json[1]["jobId"], "job-1");
        assert_eq!(json[1]["fixes"][0]["api"], "nvenc");
        assert_eq!(json[1]["fallback"], "nvidia");
        assert_eq!(json[1]["version"], "595.112.07");
        assert_eq!(json[1]["repository"], Value::Null);
        assert_eq!(report(&[], false, &ctx, None), json!([]));
        // The tools are offered when the probe found none, fixing no row.
        let tools = report(&[], true, &ctx, None);
        assert_eq!(tools[0]["package"], "gstreamer1.0-tools");
        assert_eq!(tools[0]["fixes"], json!([]));
        assert_eq!(tools[0]["needs"], json!(["gst-tools"]));
    }

    #[test]
    fn rows_carry_their_computed_install() {
        let (_d, ctx) = ubuntu();
        let rows = vec![
            row("cpu", Api::Software, Codec::H264, need(NeedId::H264Encoder)),
            row("gpu", Api::Vaapi, Codec::Av1, None),
            VideoResult {
                install: Some(LegacyInstall {
                    package: "mesa-va-drivers".into(),
                    version: None,
                }),
                ..row("gpu", Api::Vaapi, Codec::H264, None)
            },
        ];
        let json = rows_json(&rows, &ctx);
        assert_eq!(json[0]["install"]["package"], "gstreamer1.0-plugins-ugly");
        assert_eq!(json[0]["install"]["manager"], "apt");
        assert_eq!(json[0]["install"]["version"], Value::Null);
        assert_eq!(json[0]["need"]["id"], "h264-encoder");
        // Ubuntu's ugly plugin is in universe, which is on: no line on the page.
        assert_eq!(json[0]["install"]["repository"]["id"], "ubuntu-universe");
        assert_eq!(json[0]["install"]["repository"]["enabled"], true);
        assert_eq!(json[1]["install"], Value::Null);
        assert_eq!(json[1]["need"], Value::Null);
        // The older row maps through the fixed table.
        assert_eq!(json[2]["need"]["id"], "amd-va-driver");
        assert_eq!(json[2]["install"]["package"], "mesa-va-drivers");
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
    fn a_row_stored_before_needs_has_none_and_new_rows_write_no_install() {
        let mut value = serde_json::to_value(row("cpu", Api::Software, Codec::H264, None)).unwrap();
        assert!(value.get("need").is_none() && value.get("install").is_none());
        value.as_object_mut().unwrap().remove("install");
        let old: VideoResult = serde_json::from_value(value).unwrap();
        assert_eq!((old.install.clone(), old.need_of()), (None, None));
        let stored = json!({
            "device": "cpu", "pciAddress": null, "api": "software", "codec": "h264",
            "direction": "encode", "element": null, "confirmed": false,
            "failure": "missing-element", "error": null, "hint": null,
            "install": {"package": "gstreamer1.0-plugins-ugly", "version": null},
            "ms": 5, "bytes": null
        });
        let old: VideoResult = serde_json::from_value(stored).unwrap();
        assert_eq!(old.need_of().map(|n| n.id), Some(NeedId::H264Encoder));
        let new = row("cpu", Api::Software, Codec::H264, need(NeedId::H264Encoder));
        let value = serde_json::to_value(new).unwrap();
        assert_eq!(value["need"], json!({"id": "h264-encoder"}));
        assert!(value.get("install").is_none());
    }

    /// A copy of a fixture root that reads as Ubuntu with apt, the NVIDIA
    /// driver's library file in place, and an owner for it.
    fn ubuntu_root(case: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let (dir, root) = copy_root(case);
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/os-release"), os("ubuntu-2604")).unwrap();
        fs::create_dir_all(root.join("etc/apt")).unwrap();
        fs::write(
            root.join("etc/apt/sources.list"),
            "deb http://x/ s main universe multiverse\n",
        )
        .unwrap();
        for file in ["usr/bin/apt-get", "usr/bin/dpkg-query"] {
            fs::write(root.join(file), "").unwrap();
        }
        let lib = root.join("usr/lib/x86_64-linux-gnu");
        fs::write(lib.join("libnvidia-ml.so.595.112.07"), "").unwrap();
        (dir, root)
    }

    async fn hardware_at(root: std::path::PathBuf) -> (Arc<Hardware>, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::connect(&dir.path().join("rast.db"), 1)
            .await
            .expect("database");
        let hardware = Arc::new(Hardware::build(
            db,
            crate::events::EventBus::new(),
            root,
            Some(Memory::default()),
            Some(TerminalClient::new("/nonexistent/helper.sock")),
        ));
        hardware.set_owner_for_tests(Arc::new(FixedOwner::with(MARKER, "libnvidia-compute-595")));
        (hardware, dir)
    }

    fn seed(hardware: &Hardware, rows: Vec<VideoResult>) {
        hardware.lock().probe = ProbeView {
            state: "done".into(),
            message: None,
            from_cache: false,
            answer: Some(Arc::new(answer_with(rows))),
        };
    }

    #[tokio::test]
    async fn the_install_is_claimed_for_a_suggested_package_only() {
        let (_root_dir, root) = ubuntu_root("nvidia");
        let (hardware, _dir) = hardware_at(root).await;
        hardware.inventory().await;
        seed(
            &hardware,
            vec![
                row("gpu", Api::Nvenc, Codec::H264, nvidia(NeedId::NvidiaEncode)),
                row("cpu", Api::Software, Codec::H264, need(NeedId::H264Encoder)),
            ],
        );

        for name in [
            "gstreamer1.0-libav",
            "bash",
            "",
            "libnvidia-encode-550",
            "gstreamer1.0-plugins-ugly; reboot",
        ] {
            assert!(
                matches!(
                    hardware.begin_install(name).await,
                    Err(Refusal::NotSuggested)
                ),
                "{name}"
            );
        }
        // While a scan runs, the answer is "in progress".
        hardware.lock().scanning = true;
        assert!(matches!(
            hardware.begin_install("gstreamer1.0-plugins-ugly").await,
            Err(Refusal::InProgress)
        ));
        hardware.lock().scanning = false;

        let claim = hardware
            .begin_install("libnvidia-encode-595")
            .await
            .unwrap();
        let install = claim.install().expect("a package manager install");
        assert_eq!(install.version.as_deref(), Some("595.112.07"));
        assert_eq!(install.manager, Manager::Apt);
        assert_eq!(install.marker.as_deref(), Some(MARKER));
        assert_eq!(claim.label, "NVIDIA video encoding library");
        assert_eq!(claim.package(), "libnvidia-encode-595");
        assert!(
            install.fallback_nvidia,
            "the download answers what apt cannot"
        );
        assert!(scripts::valid_nonce(&claim.nonce));
        // One at a time.
        assert!(matches!(
            hardware.begin_install("gstreamer1.0-plugins-ugly").await,
            Err(Refusal::InProgress)
        ));
        let report = hardware.report().await;
        assert_eq!(report["install"][0]["package"], "libnvidia-encode-595");
        assert_eq!(report["install"][0]["installing"], true);
        assert_eq!(report["system"]["family"], "apt");
        assert_eq!(
            report["video"][0]["install"]["package"],
            "libnvidia-encode-595"
        );
        hardware.set_install_job("libnvidia-encode-595", "job-7");
        assert_eq!(hardware.report().await["install"][0]["jobId"], "job-7");
        // Dropping the claim (a job that ended, never ran or panicked)
        // releases it.
        drop(InstallClaim(hardware.clone()));
        assert!(hardware
            .begin_install("gstreamer1.0-plugins-ugly")
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn an_nvidia_package_needs_the_module_that_is_loaded_now() {
        // The probe suggests 595.112.07 but the module loaded now is 595.99.02.
        let (_root_dir, root) = ubuntu_root("nvidia");
        fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let (hardware, _dir) = hardware_at(root).await;
        hardware.inventory().await;
        seed(
            &hardware,
            vec![row(
                "gpu",
                Api::Nvenc,
                Codec::H264,
                nvidia(NeedId::NvidiaEncode),
            )],
        );
        assert!(matches!(
            hardware.begin_install("libnvidia-encode-595").await,
            Err(Refusal::NotSuggested)
        ));
    }

    #[tokio::test]
    async fn a_repository_that_is_off_is_named_not_installed_from() {
        let (_root_dir, root) = ubuntu_root("intel-igpu");
        // multiverse is off: Ubuntu's Intel driver comes from there.
        fs::create_dir_all(root.join("etc/apt")).unwrap();
        fs::write(
            root.join("etc/apt/sources.list"),
            "deb http://x/ s main universe\n",
        )
        .unwrap();
        let (hardware, _dir) = hardware_at(root.clone()).await;
        hardware.inventory().await;
        seed(
            &hardware,
            vec![row(
                "gpu",
                Api::Vaapi,
                Codec::H264,
                need(NeedId::IntelVaDriver),
            )],
        );
        let report = hardware.report().await;
        assert_eq!(
            report["install"][0]["package"],
            "intel-media-va-driver-non-free"
        );
        assert_eq!(
            report["install"][0]["repository"]["id"],
            "ubuntu-multiverse"
        );
        assert_eq!(report["install"][0]["repository"]["enabled"], false);
        match hardware
            .begin_install("intel-media-va-driver-non-free")
            .await
        {
            Err(Refusal::RepositoryOff(repo)) => assert_eq!(repo["name"], "Ubuntu multiverse"),
            other => panic!("{other:?}"),
        }
        // Nothing was claimed.
        assert!(hardware.lock().installing.is_none());
    }

    #[tokio::test]
    async fn nvidia_without_an_owner_is_offered_from_nvidia() {
        let (_root_dir, root) = ubuntu_root("nvidia");
        let (hardware, _dir) = hardware_at(root).await;
        hardware.set_owner_for_tests(Arc::new(crate::hardware::distro::NoOwner));
        hardware.inventory().await;
        seed(
            &hardware,
            vec![row(
                "gpu",
                Api::Nvenc,
                Codec::H264,
                nvidia(NeedId::NvidiaEncode),
            )],
        );
        let report = hardware.report().await;
        let entry = &report["install"][0];
        assert_eq!(entry["source"], "nvidia");
        assert_eq!(entry["manager"], Value::Null);
        assert_eq!(entry["fallback"], Value::Null);
        assert!(entry["package"]
            .as_str()
            .unwrap()
            .starts_with("NVIDIA-Linux-"));
        assert!(entry["package"].as_str().unwrap().ends_with("-595.112.07"));
        let package = entry["package"].as_str().unwrap().to_string();
        assert!(entry["licenseUrl"]
            .as_str()
            .unwrap()
            .ends_with("/Linux-x86_64/595.112.07/license.txt"));
        // The root helper's `hardware` must be 4 or later: none answering,
        // one that is older, one that is current.
        assert!(matches!(
            hardware.begin_install(&package).await,
            Err(Refusal::Failed(_))
        ));
        let old = FakeHelper::start(Some(3), false);
        hardware.set_client_for_tests(old.client());
        assert!(matches!(
            hardware.begin_install(&package).await,
            Err(Refusal::HelperRestart)
        ));
        assert!(hardware.lock().installing.is_none());
        let current = FakeHelper::start(Some(crate::terminal::HARDWARE_NVIDIA_SINCE), false);
        hardware.set_client_for_tests(current.client());
        for other in [
            "NVIDIA-Linux-aarch64-595.112.07",
            "NVIDIA-Linux-x86_64-595.1.1",
            "NVIDIA-Linux-x86_64-",
        ] {
            assert!(
                matches!(
                    hardware.begin_install(other).await,
                    Err(Refusal::NotSuggested)
                ),
                "{other}"
            );
        }
        let claim = hardware.begin_install(&package).await.unwrap();
        match &claim.plan {
            Plan::Nvidia(plan) => {
                assert_eq!(plan.version, "595.112.07");
                assert_eq!(plan.arch, Arch::X86_64);
                assert_eq!(plan.package, package);
            }
            other => panic!("{other:?}"),
        }
        assert!(claim.install().is_none());
        assert_eq!(
            hardware.lock().installing.as_ref().unwrap().package,
            package
        );
        // The report shows it as installing, like any other install.
        assert_eq!(hardware.report().await["install"][0]["installing"], true);
    }

    // ------------------------------------------------- browser sessions

    /// `ctx` with the missing session needs `ids`.
    fn with_session<T>(ctx: &Context, ids: &[NeedId], f: impl FnOnce(&Context) -> T) -> T {
        let mut ctx = ctx.clone();
        ctx.session = ids.to_vec();
        f(&ctx)
    }

    fn flavor_context(os_name: &str, files: &[&str]) -> (tempfile::TempDir, Context) {
        context(&os(os_name), files, None)
    }

    #[test]
    fn a_missing_pasta_is_suggested_with_the_package_of_each_flavor() {
        let fedora = flavor_context("fedora-44", &["usr/bin/dnf", "usr/bin/rpm"]);
        let suse = flavor_context("tumbleweed", &["usr/bin/zypper", "usr/bin/rpm"]);
        let arch = flavor_context("arch", &["usr/bin/pacman"]);
        let ubuntu = ubuntu();
        for ((_dir, ctx), manager) in [
            (ubuntu, "apt"),
            (fedora, "dnf"),
            (suse, "zypper"),
            (arch, "pacman"),
        ] {
            let json = with_session(&ctx, &[NeedId::Pasta], |c| report(&[], false, c, None));
            assert_eq!(json.as_array().unwrap().len(), 1, "{manager}");
            let row = &json[0];
            assert_eq!(row["for"], "sessions");
            assert_eq!(row["package"], "passt");
            assert_eq!(row["manager"], manager);
            assert_eq!(row["need"], "pasta");
            assert_eq!(row["label"], "pasta network helper");
            assert_eq!(row["upstream"], "passt");
            assert_eq!(row["needs"], json!(["pasta"]));
            assert_eq!(row["fixes"], json!([]));
            assert_eq!(row.get("manual"), None);
        }
        // Ubuntu's passt is in universe; with it off the answer names it.
        let (_dir, ctx) = ubuntu_with_sources("deb http://x/ s main\n");
        let json = with_session(&ctx, &[NeedId::Pasta], |c| report(&[], false, c, None));
        assert_eq!(json[0]["repository"]["id"], "ubuntu-universe");
        assert_eq!(json[0]["repository"]["enabled"], false);
    }

    fn ubuntu_with_sources(sources: &str) -> (tempfile::TempDir, Context) {
        let (dir, _) = ubuntu();
        fs::write(dir.path().join("etc/apt/sources.list"), sources).unwrap();
        let system = System::read(dir.path());
        let repos = Repositories::read(dir.path(), system.family);
        let ctx = Context {
            system,
            repos,
            owners: BTreeMap::new(),
            session: Vec::new(),
        };
        (dir, ctx)
    }

    #[test]
    fn session_needs_share_a_package_with_a_video_row() {
        let (_d, ctx) = ubuntu();
        let rows = vec![row(
            "cpu",
            Api::Software,
            Codec::H264,
            need(NeedId::GstParsers),
        )];
        // `webrtcbin` comes in the "bad" plugins the video row already names.
        let json = with_session(&ctx, &[NeedId::GstWebrtc, NeedId::Xvfb], |c| {
            report(&rows, false, c, None)
        });
        assert_eq!(json.as_array().unwrap().len(), 2);
        assert_eq!(json[0]["package"], "gstreamer1.0-plugins-bad");
        assert_eq!(json[0]["for"], "video");
        assert_eq!(json[0]["needs"], json!(["gst-parsers", "gst-webrtc"]));
        assert_eq!(json[1]["package"], "xvfb");
        assert_eq!(json[1]["for"], "sessions");
        // A need that is not a session's is left out.
        let json = with_session(&ctx, &[NeedId::H264Encoder], |c| {
            report(&[], false, c, None)
        });
        assert_eq!(json, json!([]));
    }

    #[test]
    fn ubuntus_chromium_is_a_page_not_a_package() {
        let (_d, ctx) = ubuntu();
        let json = with_session(&ctx, &[NeedId::Chromium], |c| report(&[], false, c, None));
        let row = &json[0];
        assert_eq!(row["for"], "sessions");
        assert_eq!(row["package"], Value::Null);
        assert_eq!(row["manager"], Value::Null);
        assert_eq!(row["manual"]["name"], "Google Chrome");
        assert_eq!(row["manual"]["url"], "https://www.google.com/chrome/");
        // Debian follows the table.
        let debian = flavor_context("debian-13", &["usr/bin/apt-get", "usr/bin/dpkg-query"]);
        let json = with_session(&debian.1, &[NeedId::Chromium], |c| {
            report(&[], false, c, None)
        });
        assert_eq!(json[0]["package"], "chromium");
        assert_eq!(json[0].get("manual"), None);
    }

    #[test]
    fn requirements_name_the_needs_that_are_missing() {
        use crate::hardware::needs::missing_session_needs;
        use crate::sessions::service::{build_requirements, Helper};
        let status = json!({
            "browser": {"state": "missing"}, "pasta": {"state": "missing"},
            "xvfb": {"state": "missing"}, "nft": {"state": "ok"}, "ip": {"state": "ok"},
            "pulseaudio": {"state": "missing"},
        });
        let r = build_requirements(Helper::Ok, Some(&status), true);
        assert_eq!(
            missing_session_needs(&r.json),
            vec![
                NeedId::Chromium,
                NeedId::Pasta,
                NeedId::Xvfb,
                NeedId::GstBase,
                NeedId::Pulseaudio
            ]
        );
        let unknown = build_requirements(Helper::Off, None, false);
        assert!(missing_session_needs(&unknown.json).is_empty());
        assert!(missing_session_needs(&Value::Null).is_empty());
    }

    fn sessions_app(dir: &Path) -> Arc<crate::apphost::App> {
        let spec = serde_json::from_value(json!({
            "id": "browser", "window": {"entry": "index.js", "sdk": 1},
            "server": {"executable": "bin/x", "hostApi": 13, "apiPrefix": "/api/browser",
                       "eventPrefix": "browser.", "sessions": {"kinds": ["browser"], "stream": "bin/stream"}}
        }))
        .unwrap();
        crate::apphost::App::for_tests("browser", spec, dir.to_path_buf())
    }

    #[tokio::test]
    async fn session_rows_need_an_app_that_declares_sessions() {
        let (_root_dir, root) = ubuntu_root("no-gpu");
        let (hardware, dir) = hardware_at(root).await;
        hardware.inventory().await;
        seed(&hardware, vec![]);
        let apps = crate::apphost::AppHost::new();
        hardware.attach_apps(&apps);
        hardware.set_session_needs_for_tests(vec![NeedId::Pasta, NeedId::Chromium]);
        // No app: no rows, and nothing to install.
        assert_eq!(hardware.report().await["install"], json!([]));
        assert!(matches!(
            hardware.begin_install("passt").await,
            Err(Refusal::NotSuggested)
        ));
        // An app that declares sessions: the rows show.
        apps.insert_for_tests(sessions_app(dir.path()));
        let report = hardware.report().await;
        assert_eq!(report["install"][0]["package"], "passt");
        assert_eq!(report["install"][0]["for"], "sessions");
        assert_eq!(report["install"][1]["package"], Value::Null);
        assert_eq!(report["install"][1]["manual"]["name"], "Google Chrome");
        // Taking the app away takes the rows away.
        apps.remove_for_tests("browser");
        assert_eq!(hardware.report().await["install"], json!([]));
    }

    #[tokio::test]
    async fn a_session_package_is_installed_when_suggested_only() {
        let (_root_dir, root) = ubuntu_root("no-gpu");
        let (hardware, dir) = hardware_at(root).await;
        hardware.inventory().await;
        seed(&hardware, vec![]);
        let apps = crate::apphost::AppHost::new();
        hardware.attach_apps(&apps);
        apps.insert_for_tests(sessions_app(dir.path()));
        // Not missing: not suggested.
        hardware.set_session_needs_for_tests(vec![NeedId::Xvfb]);
        assert!(matches!(
            hardware.begin_install("passt").await,
            Err(Refusal::NotSuggested)
        ));
        // Missing: the same claim as any package.
        hardware.set_session_needs_for_tests(vec![NeedId::Pasta, NeedId::Chromium]);
        let claim = hardware.begin_install("passt").await.unwrap();
        let install = claim.install().expect("a package manager install");
        assert_eq!(install.package, "passt");
        assert_eq!(install.manager, Manager::Apt);
        assert_eq!(install.version, None);
        assert_eq!(claim.label, "pasta network helper");
        assert!(scripts::start_script(install, &claim.nonce, scripts::Mode::Full).is_some());
        assert_eq!(hardware.report().await["install"][0]["installing"], true);
        drop(InstallClaim(hardware.clone()));
        // Ubuntu's Chromium has no package: nothing to claim, by any name.
        for name in ["chromium", "chromium-browser", "google-chrome-stable", ""] {
            assert!(
                matches!(
                    hardware.begin_install(name).await,
                    Err(Refusal::NotSuggested)
                ),
                "{name:?}"
            );
        }
        assert!(hardware.lock().installing.is_none());
        // A repository that is off answers as for a video package.
        fs::write(
            hardware.effective_root().join("etc/apt/sources.list"),
            "deb http://x/ s main\n",
        )
        .unwrap();
        hardware.distro.lock().unwrap().take();
        match hardware.begin_install("passt").await {
            Err(Refusal::RepositoryOff(repo)) => assert_eq!(repo["id"], "ubuntu-universe"),
            other => panic!("{other:?}"),
        }
    }
}
