//! Which distribution the server runs, which package manager adds software
//! to it, and which repositories that manager reads (`docs/BROWSER-DESIGN.md`
//! §17.18.2).
//!
//! Everything here is file reads below a root (`/` in production, a fixture
//! root in tests), and repositories are only read, never changed. The one
//! command is the package-owner lookup of the loaded NVIDIA driver, behind
//! [`OwnerLookup`] so tests answer it with [`FixedOwner`].

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::detect::{read_text, NVIDIA_LIB_DIRS, READ_CAP};

/// At most this many repository files are read per folder.
const MAX_REPO_FILES: usize = 64;
/// The longest `ID`, `ID_LIKE` token and `VERSION_ID` kept.
const MAX_TOKEN: usize = 32;
/// The longest `PRETTY_NAME` shown.
const MAX_NAME: usize = 80;
/// The owner lookup waits this long for the package tool.
const OWNER_WAIT: Duration = Duration::from_secs(5);

/// A package-manager family: the tool that adds software to the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Apt,
    Dnf,
    Zypper,
    Pacman,
}

/// The package manager that runs an install (the family's tool).
pub type Manager = Family;

impl Family {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Zypper => "zypper",
            Self::Pacman => "pacman",
        }
    }

    /// The `Manager` named `name` (`apt`, `dnf`, `zypper`, `pacman`).
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Apt, Self::Dnf, Self::Zypper, Self::Pacman]
            .into_iter()
            .find(|f| f.as_str() == name)
    }
}

/// A family's distribution flavor: the package names differ by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flavor {
    Debian,
    Ubuntu,
    Fedora,
    /// The RHEL family: RHEL, CentOS Stream, Rocky, AlmaLinux, Oracle.
    El,
    Opensuse,
    Arch,
}

impl Flavor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debian => "debian",
            Self::Ubuntu => "ubuntu",
            Self::Fedora => "fedora",
            Self::El => "el",
            Self::Opensuse => "opensuse",
            Self::Arch => "arch",
        }
    }
}

/// What the helper and RAST read from os-release: enough to choose package
/// names. Part of the inventory (`os`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OsInfo {
    pub id: Option<String>,
    pub id_like: Vec<String>,
    pub platform_id: Option<String>,
}

/// The os-release keys RAST keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OsRelease {
    pub id: Option<String>,
    pub id_like: Vec<String>,
    pub version_id: Option<String>,
    pub platform_id: Option<String>,
    pub variant_id: Option<String>,
    pub pretty_name: Option<String>,
}

impl OsRelease {
    pub fn info(&self) -> OsInfo {
        OsInfo {
            id: self.id.clone(),
            id_like: self.id_like.clone(),
            platform_id: self.platform_id.clone(),
        }
    }
}

/// `[a-z0-9._-]{1,32}`.
fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// A value as os-release writes it: plain, or in `"…"` / `'…'`, with the
/// backslash escapes of the spec (`\"`, `\\`, `` \` ``, `\$`).
fn unquote(raw: &str) -> String {
    let raw = raw.trim();
    let (quote, body) = match raw.chars().next() {
        Some(q @ ('"' | '\'')) => (Some(q), &raw[1..]),
        _ => (None, raw),
    };
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(e @ ('"' | '\\' | '`' | '$')) => out.push(e),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            },
            c if Some(c) == quote => break,
            c => out.push(c),
        }
    }
    out
}

/// Parses os-release text. Comment lines and other keys are skipped; a
/// later assignment replaces an earlier one, as in a shell.
pub fn parse_os_release(text: &str) -> OsRelease {
    let mut os = OsRelease::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = unquote(value);
        let token = |v: &str| {
            let v = v.trim().to_ascii_lowercase();
            valid_token(&v).then_some(v)
        };
        match key.trim() {
            "ID" => os.id = token(&value),
            "ID_LIKE" => {
                os.id_like = value.split_whitespace().filter_map(&token).collect();
            }
            "VERSION_ID" => os.version_id = token(&value),
            "PLATFORM_ID" => {
                let v = value.trim().to_ascii_lowercase();
                os.platform_id = (v.len() <= MAX_NAME
                    && !v.is_empty()
                    && v.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-:".contains(&b)
                    }))
                .then_some(v);
            }
            "VARIANT_ID" => os.variant_id = token(&value),
            "PRETTY_NAME" => {
                let name: String = value
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_NAME)
                    .collect();
                os.pretty_name = (!name.trim().is_empty()).then(|| name.trim().to_string());
            }
            _ => {}
        }
    }
    os
}

/// `etc/os-release`, else `usr/lib/os-release`, below `root`.
pub fn read_os_release(root: &Path) -> OsRelease {
    ["etc/os-release", "usr/lib/os-release"]
        .iter()
        .find_map(|rel| read_text(&root.join(rel), READ_CAP))
        .map(|text| parse_os_release(&text))
        .unwrap_or_default()
}

/// The family and flavor of a system: `ID` first, then each `ID_LIKE` token
/// in order; the first known one wins. A dnf system that is neither Fedora
/// nor of the RHEL family counts as unknown.
pub fn classify(os: &OsInfo) -> Option<(Family, Flavor)> {
    let tokens = os.id.iter().chain(os.id_like.iter());
    let family = tokens.clone().find_map(|t| match t.as_str() {
        "debian" | "ubuntu" => Some(Family::Apt),
        "fedora" | "rhel" | "centos" | "rocky" | "almalinux" | "ol" => Some(Family::Dnf),
        "suse" | "sles" => Some(Family::Zypper),
        t if t.starts_with("opensuse") => Some(Family::Zypper),
        "arch" => Some(Family::Pacman),
        _ => None,
    })?;
    let flavor = match family {
        Family::Apt => {
            if tokens.clone().any(|t| t == "ubuntu") {
                Flavor::Ubuntu
            } else {
                Flavor::Debian
            }
        }
        Family::Dnf => {
            let platform = os.platform_id.as_deref().unwrap_or("");
            let id = os.id.as_deref().unwrap_or("");
            if platform.starts_with("platform:el")
                || matches!(id, "rhel" | "centos" | "rocky" | "almalinux" | "ol")
            {
                Flavor::El
            } else if platform.starts_with("platform:f") {
                Flavor::Fedora
            } else {
                return None;
            }
        }
        Family::Zypper => Flavor::Opensuse,
        Family::Pacman => Flavor::Arch,
    };
    Some((family, flavor))
}

/// What RAST knows about the system's package tooling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    /// `PRETTY_NAME` (at most 80 characters), else the `ID`, else `Linux`.
    pub name: String,
    pub id: Option<String>,
    pub version_id: Option<String>,
    pub family: Option<Family>,
    pub flavor: Option<Flavor>,
    /// The tool that installs here: `None` when the family is unknown, its
    /// tool is missing, or the system is image-based.
    pub manager: Option<Manager>,
    /// dnf 5 (`/usr/bin/dnf5` exists), else dnf 4.
    pub dnf5: bool,
    /// Image-based (rpm-ostree, transactional-update): packages are added
    /// another way, with a restart.
    pub immutable: bool,
    /// An NVIDIA module is loaded and RAST runs on `x86_64` or `aarch64`.
    pub nvidia_download: bool,
}

fn exists(root: &Path, rel: &str) -> bool {
    root.join(rel).is_file()
}

/// Whether `/` is mounted read-only according to `proc/self/mountinfo`.
fn root_is_read_only(root: &Path) -> bool {
    let Some(text) = read_text(&root.join("proc/self/mountinfo"), READ_CAP) else {
        return false;
    };
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mount_point = fields.nth(4)?;
            let options = fields.next()?;
            (mount_point == "/").then(|| options.split(',').any(|o| o == "ro"))
        })
        .next_back()
        .unwrap_or(false)
}

impl System {
    /// Reads the system below `root`.
    pub fn read(root: &Path) -> Self {
        let os = read_os_release(root);
        let classified = classify(&os.info());
        let family = classified.map(|(f, _)| f);
        let present = match family {
            Some(Family::Apt) => {
                exists(root, "usr/bin/apt-get") && exists(root, "usr/bin/dpkg-query")
            }
            Some(Family::Dnf) => exists(root, "usr/bin/dnf") && exists(root, "usr/bin/rpm"),
            Some(Family::Zypper) => exists(root, "usr/bin/zypper") && exists(root, "usr/bin/rpm"),
            Some(Family::Pacman) => exists(root, "usr/bin/pacman"),
            None => false,
        };
        let immutable = root.join("run/ostree-booted").exists()
            || (exists(root, "usr/sbin/transactional-update") && root_is_read_only(root));
        let name = os
            .pretty_name
            .clone()
            .or_else(|| os.id.clone())
            .unwrap_or_else(|| "Linux".to_string());
        Self {
            name,
            id: os.id.clone(),
            version_id: os.version_id.clone(),
            family,
            flavor: classified.map(|(_, f)| f),
            manager: if present && !immutable { family } else { None },
            dnf5: family == Some(Family::Dnf) && exists(root, "usr/bin/dnf5"),
            immutable,
            nvidia_download: root.join("sys/module/nvidia/version").exists()
                && cfg!(any(target_arch = "x86_64", target_arch = "aarch64")),
        }
    }

    /// The `system` block of `GET /api/hardware`.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "id": self.id,
            "versionId": self.version_id,
            "family": self.family.map(Family::as_str),
            "flavor": self.flavor.map(Flavor::as_str),
            "manager": self.manager.map(Family::as_str),
            "immutable": self.immutable,
            "nvidiaDownload": self.nvidia_download,
        })
    }
}

// ------------------------------------------------------- repositories

/// One section of a `.repo` file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoSection {
    id: String,
    enabled: bool,
    /// `baseurl`, `metalink` and `mirrorlist` values.
    urls: Vec<String>,
}

/// The repositories the manager's own files enable. Read only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Repositories {
    /// apt: the components of every enabled `deb` source.
    components: BTreeSet<String>,
    /// dnf and zypper: the `.repo` sections.
    sections: Vec<RepoSection>,
}

/// The names of the regular files in `dir` ending in `.<extension>`, sorted,
/// at most [`MAX_REPO_FILES`].
fn files_with(dir: &Path, extension: &str) -> Vec<std::path::PathBuf> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<std::path::PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(extension) && p.is_file())
        .collect();
    files.sort();
    files.truncate(MAX_REPO_FILES);
    files
}

fn truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

impl Repositories {
    /// Reads the repositories of `family` below `root`; pacman needs none.
    pub fn read(root: &Path, family: Option<Family>) -> Self {
        let mut repos = Self::default();
        match family {
            Some(Family::Apt) => {
                let mut files = vec![root.join("etc/apt/sources.list")];
                let dir = root.join("etc/apt/sources.list.d");
                files.extend(files_with(&dir, "list"));
                for file in files {
                    if let Some(text) = read_text(&file, READ_CAP) {
                        repos.add_sources_list(&text);
                    }
                }
                for file in files_with(&dir, "sources") {
                    if let Some(text) = read_text(&file, READ_CAP) {
                        repos.add_deb822(&text);
                    }
                }
            }
            Some(Family::Dnf) => repos.add_repo_dir(&root.join("etc/yum.repos.d")),
            Some(Family::Zypper) => repos.add_repo_dir(&root.join("etc/zypp/repos.d")),
            Some(Family::Pacman) | None => {}
        }
        repos
    }

    fn add_repo_dir(&mut self, dir: &Path) {
        for file in files_with(dir, "repo") {
            if let Some(text) = read_text(&file, READ_CAP) {
                self.add_repo_file(&text);
            }
        }
    }

    /// `deb [options] uri suite component…` lines; `deb-src` is skipped.
    pub fn add_sources_list(&mut self, text: &str) {
        for line in text.lines() {
            let mut words = line.split('#').next().unwrap_or("").split_whitespace();
            if words.next() != Some("deb") {
                continue;
            }
            let mut rest: Vec<&str> = words.collect();
            if rest.first().is_some_and(|w| w.starts_with('[')) {
                let end = rest.iter().position(|w| w.ends_with(']')).map(|i| i + 1);
                rest.drain(..end.unwrap_or(rest.len()));
            }
            // uri, suite, then the components.
            for component in rest.iter().skip(2) {
                self.components.insert(component.to_string());
            }
        }
    }

    /// deb822 stanzas: `Types` with `deb`, `Components`, `Enabled: no`.
    pub fn add_deb822(&mut self, text: &str) {
        let mut stanzas: Vec<BTreeMap<String, String>> = vec![BTreeMap::new()];
        let mut last: Option<String> = None;
        for line in text.lines() {
            if line.trim().is_empty() {
                if !stanzas.last().is_some_and(BTreeMap::is_empty) {
                    stanzas.push(BTreeMap::new());
                }
                last = None;
            } else if line.starts_with('#') {
            } else if line.starts_with([' ', '\t']) {
                if let (Some(key), Some(stanza)) = (&last, stanzas.last_mut()) {
                    if let Some(value) = stanza.get_mut(key) {
                        value.push(' ');
                        value.push_str(line.trim());
                    }
                }
            } else if let Some((key, value)) = line.split_once(':') {
                let key = key.trim().to_ascii_lowercase();
                if let Some(stanza) = stanzas.last_mut() {
                    stanza.insert(key.clone(), value.trim().to_string());
                }
                last = Some(key);
            }
        }
        for stanza in stanzas {
            let is_deb = stanza
                .get("types")
                .is_some_and(|t| t.split_whitespace().any(|w| w == "deb"));
            let on = stanza.get("enabled").is_none_or(|v| truthy(v));
            if !(is_deb && on) {
                continue;
            }
            if let Some(components) = stanza.get("components") {
                self.components
                    .extend(components.split_whitespace().map(str::to_string));
            }
        }
    }

    /// `[id]` sections with `enabled=` (on when absent) and their URLs.
    pub fn add_repo_file(&mut self, text: &str) {
        let mut current: Option<RepoSection> = None;
        let mut last_key = String::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if let Some(id) = trimmed.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
                self.sections.extend(current.take());
                current = Some(RepoSection {
                    id: id.trim().to_string(),
                    enabled: true,
                    urls: Vec::new(),
                });
                last_key.clear();
                continue;
            }
            let Some(section) = current.as_mut() else {
                continue;
            };
            let url_words = |value: &str, urls: &mut Vec<String>| {
                urls.extend(
                    value
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .filter(|w| !w.is_empty())
                        .map(str::to_string),
                );
            };
            if line.starts_with([' ', '\t']) {
                if matches!(last_key.as_str(), "baseurl" | "metalink" | "mirrorlist") {
                    url_words(trimmed, &mut section.urls);
                }
            } else if let Some((key, value)) = trimmed.split_once('=') {
                last_key = key.trim().to_ascii_lowercase();
                match last_key.as_str() {
                    "enabled" => section.enabled = truthy(value),
                    "baseurl" | "metalink" | "mirrorlist" => url_words(value, &mut section.urls),
                    _ => {}
                }
            }
        }
        self.sections.extend(current);
    }

    /// apt: `component` is listed by an enabled `deb` source.
    pub fn has_component(&self, component: &str) -> bool {
        self.components.contains(component)
    }

    /// dnf, zypper: one of the sections `ids` is enabled.
    pub fn section_on(&self, ids: &[&str]) -> bool {
        self.sections
            .iter()
            .any(|s| s.enabled && ids.contains(&s.id.as_str()))
    }

    /// dnf, zypper: an enabled section whose URL holds `needle` (a host,
    /// or a host and path).
    pub fn url_on(&self, needle: &str) -> bool {
        self.sections
            .iter()
            .any(|s| s.enabled && s.urls.iter().any(|u| u.contains(needle)))
    }
}

// -------------------------------------------------------- owner lookup

/// Finds the package that owns a file of the installed system.
pub trait OwnerLookup: Send + Sync {
    /// The package of `manager` that owns `path` (absolute), `None` when
    /// nobody does or the lookup fails.
    fn owner(&self, manager: Manager, path: &str) -> Option<String>;
}

/// Asks the system: `dpkg-query -S` or `rpm -qf`, unprivileged, `LC_ALL=C`,
/// five seconds at most. Pacman and the other families answer `None`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemOwner;

impl OwnerLookup for SystemOwner {
    fn owner(&self, manager: Manager, path: &str) -> Option<String> {
        if !plain_path(path) {
            return None;
        }
        let mut command = match manager {
            Manager::Apt => {
                let mut c = Command::new("/usr/bin/dpkg-query");
                c.args(["-S", path]);
                c
            }
            Manager::Dnf | Manager::Zypper => {
                let mut c = Command::new("/usr/bin/rpm");
                c.args(["-qf", "--qf", "%{NAME}\\n", path]);
                c
            }
            Manager::Pacman => return None,
        };
        let mut child = command
            .env_clear()
            .env("LC_ALL", "C")
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + OWNER_WAIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        if !status.success() {
            return None;
        }
        let mut out = String::new();
        child
            .stdout
            .take()?
            .take(READ_CAP)
            .read_to_string(&mut out)
            .ok()?;
        parse_owner(manager, &out)
    }
}

/// Letters, digits and `._/-` only, absolute.
fn plain_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

/// The package name in the tool's first output line: dpkg's
/// `name[:arch][, other]: /path`, rpm's `name`.
pub fn parse_owner(manager: Manager, output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    let name = match manager {
        Manager::Apt => line.split_once(':')?.0.split(',').next()?.trim(),
        _ => line,
    };
    let plain = !name.is_empty()
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-._".contains(&b));
    plain.then(|| name.to_string())
}

/// An owner lookup with fixed answers: a path → its package (tests).
#[derive(Debug, Default, Clone)]
pub struct FixedOwner(pub BTreeMap<String, String>);

impl FixedOwner {
    pub fn with(path: &str, package: &str) -> Self {
        Self(BTreeMap::from([(path.to_string(), package.to_string())]))
    }
}

impl OwnerLookup for FixedOwner {
    fn owner(&self, _manager: Manager, path: &str) -> Option<String> {
        self.0.get(path).cloned()
    }
}

/// No owner is ever found (a fixture root has no installed packages).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoOwner;

impl OwnerLookup for NoOwner {
    fn owner(&self, _manager: Manager, _path: &str) -> Option<String> {
        None
    }
}

/// The file whose owner is the NVIDIA driver's package: the first of
/// `libnvidia-ml.so.<v>`, `libcuda.so.<v>` and `libnvidia-glcore.so.<v>`
/// found in the NVIDIA library folders below `root`, as an absolute path.
pub fn nvidia_marker(root: &Path, version: &str) -> Option<String> {
    ["nvidia-ml", "cuda", "nvidia-glcore"]
        .iter()
        .find_map(|name| {
            NVIDIA_LIB_DIRS.iter().find_map(|dir| {
                let path = format!("/{dir}/lib{name}.so.{version}");
                (valid_marker(&path, version) && root.join(path.trim_start_matches('/')).is_file())
                    .then_some(path)
            })
        })
}

/// `/usr/lib(64)?(/(x86_64|aarch64)-linux-gnu)?/lib(nvidia-ml|cuda|nvidia-glcore).so.<v>`.
pub fn valid_marker(path: &str, version: &str) -> bool {
    if !super::install::valid_version(version) {
        return false;
    }
    let Some(rest) = path.strip_prefix("/usr/lib") else {
        return false;
    };
    let rest = rest.strip_prefix("64").unwrap_or(rest);
    let rest = ["/x86_64-linux-gnu", "/aarch64-linux-gnu"]
        .iter()
        .find_map(|m| rest.strip_prefix(m))
        .unwrap_or(rest);
    let Some(file) = rest.strip_prefix('/') else {
        return false;
    };
    ["libnvidia-ml", "libcuda", "libnvidia-glcore"]
        .iter()
        .any(|lib| file.strip_prefix(lib).and_then(|f| f.strip_prefix(".so.")) == Some(version))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/os-release")
            .join(name);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn repos_root(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/os-release/repos")
            .join(name)
    }

    fn info(name: &str) -> OsInfo {
        parse_os_release(&fixture(name)).info()
    }

    /// A root with `os-release` and empty files at `files`.
    fn root_with(os_release: &str, files: &[&str]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        fs::create_dir_all(root.join("etc")).unwrap();
        fs::write(root.join("etc/os-release"), os_release).unwrap();
        for file in files {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        (dir, root)
    }

    #[test]
    fn os_release_follows_the_spec() {
        let os = parse_os_release(&fixture("escapes"));
        assert_eq!(os.id.as_deref(), Some("my-distro"));
        // Tokens that fail the pattern are dropped; case is folded.
        assert_eq!(os.id_like, ["debian", "ubuntu"]);
        assert_eq!(os.version_id.as_deref(), Some("1.2"));
        assert_eq!(
            os.pretty_name.as_deref(),
            Some(r#"Odd "Quoted" $HOME \ Linux"#)
        );
        // An empty value and unknown keys leave nothing behind.
        assert_eq!(os.variant_id, None);
        assert_eq!(os.platform_id, None);

        let fedora = parse_os_release(&fixture("fedora-44"));
        assert_eq!(fedora.id.as_deref(), Some("fedora"));
        assert_eq!(fedora.version_id.as_deref(), Some("44"));
        assert_eq!(fedora.platform_id.as_deref(), Some("platform:f44"));
        assert_eq!(fedora.variant_id.as_deref(), Some("container"));
        // Single quotes and commented keys.
        let tumbleweed = parse_os_release(&fixture("tumbleweed"));
        assert_eq!(tumbleweed.version_id.as_deref(), Some("20261204"));
        assert_eq!(parse_os_release("ID='x y'").id, None);
        assert_eq!(
            parse_os_release("ID='arch'\nID=\"debian\"").id.as_deref(),
            Some("debian")
        );

        // Control characters leave the shown name; it is cut at 80.
        let long = format!("PRETTY_NAME=\"A\u{7}B{}\"", "x".repeat(200));
        let name = parse_os_release(&long).pretty_name.unwrap();
        assert_eq!(name.chars().count(), 80);
        assert!(name.starts_with("AB") && !name.contains('\u{7}'));
        assert_eq!(parse_os_release(&format!("ID={}", "a".repeat(33))).id, None);

        // etc/os-release first, usr/lib/os-release otherwise.
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("usr/lib")).unwrap();
        fs::write(dir.path().join("usr/lib/os-release"), "ID=arch\n").unwrap();
        assert_eq!(read_os_release(dir.path()).id.as_deref(), Some("arch"));
        fs::create_dir_all(dir.path().join("etc")).unwrap();
        fs::write(dir.path().join("etc/os-release"), "ID=debian\n").unwrap();
        assert_eq!(read_os_release(dir.path()).id.as_deref(), Some("debian"));
        // A file over 64 KiB is read up to the cap only.
        let big = format!("ID=debian\n{}", "# x\n".repeat(40_000));
        fs::write(dir.path().join("etc/os-release"), big).unwrap();
        assert_eq!(read_os_release(dir.path()).id.as_deref(), Some("debian"));
        assert_eq!(
            read_os_release(Path::new("/nonexistent")),
            OsRelease::default()
        );
    }

    #[test]
    fn families_from_id_and_id_like() {
        use Family::*;
        use Flavor as F;
        for (name, expected) in [
            ("ubuntu-2604", Some((Apt, F::Ubuntu))),
            ("debian-12", Some((Apt, F::Debian))),
            ("debian-13", Some((Apt, F::Debian))),
            ("mint-22", Some((Apt, F::Ubuntu))),
            ("pop-2404", Some((Apt, F::Ubuntu))),
            ("raspbian", Some((Apt, F::Debian))),
            ("fedora-44", Some((Dnf, F::Fedora))),
            ("fedora-silverblue-44", Some((Dnf, F::Fedora))),
            ("rocky-9", Some((Dnf, F::El))),
            ("almalinux-10", Some((Dnf, F::El))),
            ("rhel-10", Some((Dnf, F::El))),
            ("oracle-9", Some((Dnf, F::El))),
            ("centos-stream-10", Some((Dnf, F::El))),
            ("tumbleweed", Some((Zypper, F::Opensuse))),
            ("leap-16", Some((Zypper, F::Opensuse))),
            ("sles-16", Some((Zypper, F::Opensuse))),
            ("microos", Some((Zypper, F::Opensuse))),
            ("arch", Some((Pacman, F::Arch))),
            ("manjaro", Some((Pacman, F::Arch))),
            ("endeavouros", Some((Pacman, F::Arch))),
            ("nixos", None),
            ("alpine", None),
        ] {
            assert_eq!(classify(&info(name)), expected, "{name}");
        }
        // ID_LIKE decides when ID is unknown, in order.
        let like = OsInfo {
            id: Some("mystery".into()),
            id_like: vec!["nothing".into(), "arch".into(), "debian".into()],
            platform_id: None,
        };
        assert_eq!(classify(&like), Some((Pacman, F::Arch)));
        assert_eq!(classify(&OsInfo::default()), None);
    }

    #[test]
    fn el_and_fedora_by_platform_id() {
        // The EL flavor follows PLATFORM_ID or the ID, whatever ID_LIKE says.
        for name in [
            "rocky-9",
            "almalinux-10",
            "rhel-10",
            "oracle-9",
            "centos-stream-10",
        ] {
            assert_eq!(
                classify(&info(name)).map(|c| c.1),
                Some(Flavor::El),
                "{name}"
            );
        }
        let mut derived = info("fedora-44");
        derived.id = Some("nobara".into());
        derived.id_like = vec!["rhel".into(), "centos".into(), "fedora".into()];
        derived.platform_id = Some("platform:f42".into());
        assert_eq!(classify(&derived), Some((Family::Dnf, Flavor::Fedora)));
        derived.platform_id = Some("platform:el9".into());
        assert_eq!(classify(&derived), Some((Family::Dnf, Flavor::El)));
        // Any other dnf system counts as unknown.
        derived.platform_id = None;
        assert_eq!(classify(&derived), None);
    }

    #[test]
    fn a_missing_manager_is_none() {
        let os = fixture("ubuntu-2604");
        let (_d, root) = root_with(&os, &[]);
        let system = System::read(&root);
        assert_eq!(system.family, Some(Family::Apt));
        assert_eq!(system.manager, None);
        let (_d, root) = root_with(&os, &["usr/bin/apt-get"]);
        assert_eq!(System::read(&root).manager, None, "dpkg-query is missing");
        let (_d, root) = root_with(&os, &["usr/bin/apt-get", "usr/bin/dpkg-query"]);
        let system = System::read(&root);
        assert_eq!(system.manager, Some(Manager::Apt));
        assert_eq!(system.name, "Ubuntu 26.04 LTS");
        assert_eq!(system.version_id.as_deref(), Some("26.04"));
        assert!(!system.immutable && !system.nvidia_download);

        let fedora = fixture("fedora-44");
        let (_d, root) = root_with(&fedora, &["usr/bin/dnf", "usr/bin/rpm"]);
        let system = System::read(&root);
        assert_eq!((system.manager, system.dnf5), (Some(Manager::Dnf), false));
        let (_d, root) = root_with(&fedora, &["usr/bin/dnf", "usr/bin/dnf5", "usr/bin/rpm"]);
        assert!(System::read(&root).dnf5);
        let (_d, root) = root_with(&fedora, &["usr/bin/dnf"]);
        assert_eq!(System::read(&root).manager, None, "rpm is missing");
        let (_d, root) = root_with(&fixture("tumbleweed"), &["usr/bin/zypper", "usr/bin/rpm"]);
        assert_eq!(System::read(&root).manager, Some(Manager::Zypper));
        let (_d, root) = root_with(&fixture("arch"), &["usr/bin/pacman"]);
        assert_eq!(System::read(&root).manager, Some(Manager::Pacman));

        // The NVIDIA download needs a loaded module (and a supported CPU).
        let (_d, root) = root_with(&fixture("arch"), &["sys/module/nvidia/version"]);
        assert_eq!(
            System::read(&root).nvidia_download,
            cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
        );
    }

    #[test]
    fn image_based_systems_have_no_manager() {
        let (_d, root) = root_with(
            &fixture("fedora-silverblue-44"),
            &["usr/bin/dnf", "usr/bin/rpm", "run/ostree-booted"],
        );
        let system = System::read(&root);
        assert!(system.immutable);
        assert_eq!(system.manager, None);
        assert_eq!(system.family, Some(Family::Dnf));

        let files = [
            "usr/bin/zypper",
            "usr/bin/rpm",
            "usr/sbin/transactional-update",
        ];
        let (_d, root) = root_with(&fixture("microos"), &files);
        // Writable root: an ordinary system.
        fs::create_dir_all(root.join("proc/self")).unwrap();
        fs::write(
            root.join("proc/self/mountinfo"),
            "30 1 0:27 /@/.snapshots/1/snapshot / rw,relatime - btrfs /dev/vda2 rw\n",
        )
        .unwrap();
        assert!(!System::read(&root).immutable);
        assert_eq!(System::read(&root).manager, Some(Manager::Zypper));
        // Read-only root: MicroOS.
        fs::write(
            root.join("proc/self/mountinfo"),
            "30 1 0:27 /@/.snapshots/1/snapshot / ro,relatime - btrfs /dev/vda2 ro\n\
             31 30 0:28 / /proc rw - proc proc rw\n",
        )
        .unwrap();
        let system = System::read(&root);
        assert!(system.immutable);
        assert_eq!(system.manager, None);
        assert_eq!(system.to_json()["immutable"], true);
    }

    #[test]
    fn unknown_systems_name_needs_only() {
        for name in ["nixos", "alpine"] {
            let (_d, root) = root_with(&fixture(name), &["usr/bin/apt-get", "usr/bin/dpkg-query"]);
            let system = System::read(&root);
            assert_eq!(
                (system.family, system.flavor, system.manager),
                (None, None, None)
            );
            assert!(!system.immutable);
        }
        let (_d, root) = root_with(&fixture("alpine"), &[]);
        let json = System::read(&root).to_json();
        assert_eq!(json["name"], "Alpine Linux v3.22");
        assert_eq!(json["id"], "alpine");
        assert_eq!(json["versionId"], "3.22.0");
        assert_eq!(json["family"], Value::Null);
        assert_eq!(json["manager"], Value::Null);
        assert_eq!(json["nvidiaDownload"], false);
        // No os-release at all.
        let system = System::read(Path::new("/nonexistent"));
        assert_eq!((system.name.as_str(), system.id), ("Linux", None));
    }

    #[test]
    fn system_json_names_every_field() {
        let (_d, root) = root_with(&fixture("fedora-44"), &["usr/bin/dnf", "usr/bin/rpm"]);
        let json = System::read(&root).to_json();
        assert_eq!(
            json,
            json!({
                "name": "Fedora Linux 44 (Container Image)", "id": "fedora", "versionId": "44",
                "family": "dnf", "flavor": "fedora", "manager": "dnf",
                "immutable": false, "nvidiaDownload": false,
            })
        );
    }

    #[test]
    fn repositories_from_apt_sources() {
        let debian = Repositories::read(&repos_root("apt-debian"), Some(Family::Apt));
        assert!(debian.has_component("main"));
        assert!(debian.has_component("non-free-firmware"));
        // `deb-src` lines do not count, and `non-free-firmware` is no `non-free`.
        assert!(!debian.has_component("non-free"));
        let nonfree = Repositories::read(&repos_root("apt-debian-nonfree"), Some(Family::Apt));
        assert!(nonfree.has_component("non-free"));
        assert!(
            nonfree.has_component("non-free-firmware"),
            "continuation line"
        );
        let ubuntu = Repositories::read(&repos_root("apt-ubuntu"), Some(Family::Apt));
        assert!(ubuntu.has_component("universe"));
        assert!(!ubuntu.has_component("multiverse"), "Enabled: no");
        // Another family reads nothing from apt's folders.
        assert!(
            !Repositories::read(&repos_root("apt-ubuntu"), Some(Family::Dnf)).has_component("main")
        );
        assert!(
            !Repositories::read(&repos_root("apt-ubuntu"), Some(Family::Pacman))
                .has_component("main")
        );
    }

    #[test]
    fn repositories_from_yum_and_zypp_files() {
        let fedora = Repositories::read(&repos_root("yum-fedora"), Some(Family::Dnf));
        assert!(fedora.section_on(&["fedora"]));
        assert!(!fedora.section_on(&["fedora-debuginfo"]), "enabled=0");
        assert!(fedora.section_on(&["rpmfusion-free", "rpmfusion-free-updates"]));
        assert!(!fedora.section_on(&["rpmfusion-nonfree", "rpmfusion-nonfree-updates"]));
        assert!(fedora.section_on(&["fedora-cisco-openh264"]));
        assert!(!fedora.section_on(&["epel"]));
        assert!(fedora.url_on("developer.download.nvidia.com"));
        assert!(!fedora.url_on("codecs.opensuse.org"));

        let suse = Repositories::read(&repos_root("zypp-tumbleweed"), Some(Family::Zypper));
        assert!(suse.section_on(&["repo-oss"]));
        assert!(!suse.url_on("codecs.opensuse.org"), "repo-openh264 is off");
        assert!(suse.url_on("download.nvidia.com/opensuse"));

        // No `enabled=` means on.
        let mut repos = Repositories::default();
        repos.add_repo_file("[epel]\nname=EPEL\nbaseurl=https://x/a\n  https://y/b\n[off]\nenabled=false\nbaseurl=https://z\n");
        assert!(repos.section_on(&["epel"]) && repos.url_on("https://y/b"));
        assert!(!repos.section_on(&["off"]) && !repos.url_on("https://z"));
        // A folder that is missing leaves nothing.
        assert_eq!(
            Repositories::read(Path::new("/nonexistent"), Some(Family::Dnf)),
            Repositories::default()
        );
    }

    #[test]
    fn repository_files_are_capped() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("etc/yum.repos.d");
        fs::create_dir_all(&folder).unwrap();
        for i in 0..70 {
            fs::write(folder.join(format!("r{i:02}.repo")), format!("[r{i:02}]\n")).unwrap();
        }
        let repos = Repositories::read(dir.path(), Some(Family::Dnf));
        assert!(repos.section_on(&["r00"]) && repos.section_on(&["r63"]));
        assert!(!repos.section_on(&["r64"]));
    }

    #[test]
    fn the_owner_lookup_has_a_fake_and_parses_tool_output() {
        assert_eq!(
            parse_owner(
                Manager::Apt,
                "libnvidia-compute-595:amd64: /usr/lib/x86_64-linux-gnu/libcuda.so.595.112.07\n"
            )
            .as_deref(),
            Some("libnvidia-compute-595")
        );
        assert_eq!(
            parse_owner(
                Manager::Apt,
                "libnvidia-ml1, libcuda1: /usr/lib/x/libcuda.so.1\n"
            )
            .as_deref(),
            Some("libnvidia-ml1")
        );
        assert_eq!(parse_owner(Manager::Apt, ""), None);
        assert_eq!(parse_owner(Manager::Apt, "no colon here"), None);
        assert_eq!(
            parse_owner(Manager::Dnf, "xorg-x11-drv-nvidia-cuda-libs\n").as_deref(),
            Some("xorg-x11-drv-nvidia-cuda-libs")
        );
        assert_eq!(
            parse_owner(Manager::Dnf, "file /x is not owned by any package"),
            None
        );
        let path = "/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07";
        let fake = FixedOwner::with(path, "libnvidia-compute-595");
        assert_eq!(
            fake.owner(Manager::Apt, path).as_deref(),
            Some("libnvidia-compute-595")
        );
        assert_eq!(fake.owner(Manager::Apt, "/usr/lib/other"), None);
        assert_eq!(NoOwner.owner(Manager::Apt, path), None);
        // The system lookup refuses what is not a plain absolute path, and
        // pacman has none.
        assert_eq!(SystemOwner.owner(Manager::Apt, "relative"), None);
        assert_eq!(SystemOwner.owner(Manager::Apt, "/usr/lib/$(id)"), None);
        assert_eq!(SystemOwner.owner(Manager::Pacman, path), None);
    }

    #[test]
    fn the_ubuntu_owner_line_and_the_versioned_marker() {
        // Recorded on Ubuntu 26.04: dpkg-query names the package that owns
        // the versioned file, `libnvidia-compute-595:amd64`.
        let line =
            "libnvidia-compute-595:amd64: /usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07\n";
        assert_eq!(
            parse_owner(Manager::Apt, line).as_deref(),
            Some("libnvidia-compute-595")
        );
        // The marker is the versioned file, never the `.so.1` link (whose
        // owner can be another package, or none).
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("usr/lib/x86_64-linux-gnu");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libnvidia-ml.so.1"), "").unwrap();
        assert_eq!(nvidia_marker(dir.path(), "595.112.07"), None);
        fs::write(lib.join("libnvidia-ml.so.595.112.07"), "").unwrap();
        assert_eq!(
            nvidia_marker(dir.path(), "595.112.07").as_deref(),
            Some("/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07")
        );
        for link in ["libnvidia-ml.so.1", "libcuda.so.1", "libnvidia-ml.so"] {
            let path = format!("/usr/lib/x86_64-linux-gnu/{link}");
            assert!(!valid_marker(&path, "595.112.07"), "{path}");
        }
    }

    #[test]
    fn rpm_answers_an_unprivileged_user_on_a_read_only_root() {
        // Recorded as uid 65534 on a read-only root (Fedora 44, Rocky 9):
        // an owned file names its package, others answer `None`.
        for name in ["fedora", "rocky9"] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("tests/fixtures/install/rpm/qf-readonly-{name}.txt"));
            let text = fs::read_to_string(&path).unwrap();
            let answer = |title: &str| -> String {
                let rest = text
                    .split(title)
                    .nth(1)
                    .unwrap_or_else(|| panic!("{title}"));
                let body = rest.split("\nrc=").next().unwrap();
                body.trim_start_matches('\n').to_string()
            };
            assert_eq!(
                parse_owner(Manager::Dnf, &answer("uid 65534, read-only root, owned:")).as_deref(),
                Some("bash"),
                "{name}"
            );
            for title in [
                "uid 65534, read-only root, not owned:",
                "uid 65534, owned path that is missing:",
            ] {
                assert_eq!(
                    parse_owner(Manager::Dnf, &answer(title)),
                    None,
                    "{name}: {title}"
                );
            }
        }
    }

    #[test]
    fn the_marker_is_the_first_library_at_the_loaded_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(nvidia_marker(root, "595.112.07"), None);
        let lib = root.join("usr/lib/x86_64-linux-gnu");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("libcuda.so.595.112.07"), "").unwrap();
        fs::write(lib.join("libnvidia-glcore.so.595.112.07"), "").unwrap();
        assert_eq!(
            nvidia_marker(root, "595.112.07").as_deref(),
            Some("/usr/lib/x86_64-linux-gnu/libcuda.so.595.112.07")
        );
        fs::write(lib.join("libnvidia-ml.so.595.112.07"), "").unwrap();
        assert_eq!(
            nvidia_marker(root, "595.112.07").as_deref(),
            Some("/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07")
        );
        assert_eq!(nvidia_marker(root, "595.1"), None);
        assert_eq!(nvidia_marker(root, "595.1; id"), None);

        let v = "595.112.07";
        for good in [
            "/usr/lib/x86_64-linux-gnu/libcuda.so.595.112.07",
            "/usr/lib64/libnvidia-ml.so.595.112.07",
            "/usr/lib/aarch64-linux-gnu/libnvidia-glcore.so.595.112.07",
            "/usr/lib/libcuda.so.595.112.07",
        ] {
            assert!(valid_marker(good, v), "{good}");
        }
        for bad in [
            "/usr/lib/x86_64-linux-gnu/libcuda.so.595.112.08",
            "/usr/local/lib/libcuda.so.595.112.07",
            "/usr/lib/i386-linux-gnu/libcuda.so.595.112.07",
            "/usr/lib/x86_64-linux-gnu/../libcuda.so.595.112.07",
            "/usr/lib/x86_64-linux-gnu/libcuda.so.595.112.07 ",
            "/usr/lib/libfoo.so.595.112.07",
            "usr/lib/libcuda.so.595.112.07",
        ] {
            assert!(!valid_marker(bad, v), "{bad}");
        }
    }
}
