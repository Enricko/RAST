//! What a video row misses, named by function, and the package that supplies
//! it on each distribution (`docs/BROWSER-DESIGN.md` §17.18.3 to §17.18.5).
//!
//! A probe row names a [`Need`] (`intel-va-driver`), never a package. RAST
//! turns needs into package names when it builds the report, from the
//! distribution it reads at that moment. Repositories are only read: a
//! package from a repository that is off is shown with the repository's
//! name and its how-to link.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    distro::{Flavor, Manager, Repositories, System},
    install::valid_version,
    video::Api,
};

/// What a video row needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NeedId {
    /// `h264parse`, `h265parse`, `av1parse` (`libgstvideoparsersbad.so`).
    GstParsers,
    /// `libgstva.so`.
    GstVa,
    /// `libgstnvcodec.so`.
    GstNvcodec,
    /// `libgstvideo4linux2.so`.
    GstV4l2,
    /// `x264enc` and `openh264enc`.
    H264Encoder,
    /// `avdec_h264` and `openh264dec`.
    H264Decoder,
    /// `iHD_drv_video.so`, or a build without encoders.
    IntelVaDriver,
    /// `radeonsi_drv_video.so`, or a Mesa build without H.264/HEVC.
    AmdVaDriver,
    /// `libnvidia-encode.so.1` at the module's version.
    NvidiaEncode,
    /// `libnvcuvid.so.1` at the module's version.
    NvidiaDecode,
    /// `/usr/bin/gst-launch-1.0`.
    GstTools,
    /// `/usr/bin/pasta`, from the `passt` package: a session's uplink
    /// (§18.2).
    Pasta,
    /// `/usr/bin/Xvfb`: a session's display.
    Xvfb,
    /// `/usr/bin/pulseaudio`: a session's sound.
    Pulseaudio,
    /// Chromium, or Google Chrome from Google's page (§18.8).
    Chromium,
    /// `/usr/sbin/nft`: a session's rules inside its network namespace.
    Nftables,
    /// `libgstwebrtc.so` (`webrtcbin`).
    GstWebrtc,
    /// `libgstnice.so` (ICE for `webrtcbin`).
    GstNice,
    /// `appsrc`, `audioconvert`, `opusenc` and the rest of GStreamer's base
    /// plugins.
    GstBase,
}

impl NeedId {
    pub const ALL: [NeedId; 19] = [
        Self::GstParsers,
        Self::GstVa,
        Self::GstNvcodec,
        Self::GstV4l2,
        Self::H264Encoder,
        Self::H264Decoder,
        Self::IntelVaDriver,
        Self::AmdVaDriver,
        Self::NvidiaEncode,
        Self::NvidiaDecode,
        Self::GstTools,
        Self::Pasta,
        Self::Xvfb,
        Self::Pulseaudio,
        Self::Chromium,
        Self::Nftables,
        Self::GstWebrtc,
        Self::GstNice,
        Self::GstBase,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::GstParsers => "gst-parsers",
            Self::GstVa => "gst-va",
            Self::GstNvcodec => "gst-nvcodec",
            Self::GstV4l2 => "gst-v4l2",
            Self::H264Encoder => "h264-encoder",
            Self::H264Decoder => "h264-decoder",
            Self::IntelVaDriver => "intel-va-driver",
            Self::AmdVaDriver => "amd-va-driver",
            Self::NvidiaEncode => "nvidia-encode",
            Self::NvidiaDecode => "nvidia-decode",
            Self::GstTools => "gst-tools",
            Self::Pasta => "pasta",
            Self::Xvfb => "xvfb",
            Self::Pulseaudio => "pulseaudio",
            Self::Chromium => "chromium",
            Self::Nftables => "nftables",
            Self::GstWebrtc => "gst-webrtc",
            Self::GstNice => "gst-nice",
            Self::GstBase => "gst-base",
        }
    }

    /// The need's name on the page.
    pub fn label(self) -> &'static str {
        match self {
            Self::GstParsers => "GStreamer video parsers",
            Self::GstVa => "GStreamer VA-API plugin",
            Self::GstNvcodec => "GStreamer NVIDIA plugin",
            Self::GstV4l2 => "GStreamer V4L2 plugin",
            Self::H264Encoder => "Software H.264 encoder",
            Self::H264Decoder => "Software H.264 decoder",
            Self::IntelVaDriver => "Intel VA-API driver",
            Self::AmdVaDriver => "AMD VA-API driver",
            Self::NvidiaEncode => "NVIDIA video encoding library",
            Self::NvidiaDecode => "NVIDIA video decoding library",
            Self::GstTools => "GStreamer tools",
            Self::Pasta => "pasta network helper",
            Self::Xvfb => "Xvfb virtual display",
            Self::Pulseaudio => "PulseAudio sound server",
            Self::Chromium => "Chromium or Google Chrome",
            Self::Nftables => "nftables firewall tool",
            Self::GstWebrtc => "GStreamer WebRTC plugin",
            Self::GstNice => "GStreamer ICE plugin",
            Self::GstBase => "GStreamer base plugins",
        }
    }

    /// The project that makes it.
    pub fn upstream(self) -> &'static str {
        match self {
            Self::GstParsers | Self::GstVa | Self::GstNvcodec => "GStreamer \"bad\" plugins",
            Self::GstV4l2 => "GStreamer \"good\" plugins",
            Self::H264Encoder => "x264 or OpenH264",
            Self::H264Decoder => "FFmpeg (gst-libav) or OpenH264",
            Self::IntelVaDriver => "Intel media-driver",
            Self::AmdVaDriver => "Mesa",
            Self::NvidiaEncode | Self::NvidiaDecode => "NVIDIA driver",
            Self::GstTools => "GStreamer",
            Self::Pasta => "passt",
            Self::Xvfb => "X.Org",
            Self::Pulseaudio => "PulseAudio",
            Self::Chromium => "Chromium or Google Chrome",
            Self::Nftables => "netfilter.org",
            Self::GstWebrtc => "GStreamer \"bad\" plugins",
            Self::GstNice => "libnice",
            Self::GstBase => "GStreamer \"base\" plugins",
        }
    }

    /// The needs of a browser session (§18.8): the ones its requirements
    /// name.
    pub const SESSION: [NeedId; 8] = [
        Self::Pasta,
        Self::Xvfb,
        Self::Pulseaudio,
        Self::Chromium,
        Self::Nftables,
        Self::GstWebrtc,
        Self::GstNice,
        Self::GstBase,
    ];

    /// One of [`Self::SESSION`].
    pub fn is_session(self) -> bool {
        Self::SESSION.contains(&self)
    }

    fn is_nvidia(self) -> bool {
        matches!(self, Self::NvidiaEncode | Self::NvidiaDecode)
    }
}

/// The session needs a `requirements` object (§18.3) calls missing, in the
/// order of its rows (browser, network, display, media, audio), once each.
pub fn missing_session_needs(requirements: &Value) -> Vec<NeedId> {
    let mut out = Vec::new();
    for key in ["browser", "network", "display", "media", "audio"] {
        let row = &requirements[key];
        if row["state"] != "missing" {
            continue;
        }
        let id = row["need"]
            .as_str()
            .and_then(|name| NeedId::SESSION.iter().find(|n| n.as_str() == name));
        if let Some(id) = id {
            if !out.contains(id) {
                out.push(*id);
            }
        }
    }
    out
}

/// A stored version that fails [`valid_version`] reads as none.
fn version_or_none<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let version = Option::<String>::deserialize(deserializer)?;
    Ok(version.filter(|v| valid_version(v)))
}

/// A need and, for the NVIDIA ones, the loaded module's version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Need {
    pub id: NeedId,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "version_or_none"
    )]
    pub version: Option<String>,
}

impl Need {
    pub fn new(id: NeedId) -> Self {
        Self { id, version: None }
    }

    /// An NVIDIA need at `version`; `None` for a version that fails
    /// [`valid_version`].
    pub fn nvidia(id: NeedId, version: &str) -> Option<Self> {
        (id.is_nvidia() && valid_version(version)).then(|| Self {
            id,
            version: Some(version.to_string()),
        })
    }

    /// The hint line for a row that misses this need.
    pub fn hint(&self) -> String {
        let label = self.id.label();
        match &self.version {
            Some(version) => format!(
                "Needs {label} at {version}, the loaded driver's version ({}).",
                self.id.upstream()
            ),
            None => format!("Needs {label} ({}).", self.id.upstream()),
        }
    }
}

// ---------------------------------------------------- stored rows (§17.17)

/// The package a row stored by an earlier build names (`install`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyInstall {
    pub package: String,
    pub version: Option<String>,
}

/// The need behind a package of §17.17's fixed list, for a row of `api`
/// whose `error` is given. Other names map to nothing.
pub fn legacy_need(legacy: &LegacyInstall, api: Api, error: Option<&str>) -> Option<Need> {
    let package = legacy.package.as_str();
    if let Some(digits) = package
        .strip_prefix("libnvidia-encode-")
        .or_else(|| package.strip_prefix("libnvidia-decode-"))
    {
        let version = legacy.version.as_deref()?;
        let major_ok = !digits.is_empty()
            && digits.len() <= 4
            && digits.bytes().all(|b| b.is_ascii_digit())
            && version.split('.').next() == Some(digits);
        let id = if package.starts_with("libnvidia-encode-") {
            NeedId::NvidiaEncode
        } else {
            NeedId::NvidiaDecode
        };
        return major_ok.then(|| Need::nvidia(id, version)).flatten();
    }
    if legacy.version.is_some() {
        return None;
    }
    let id = match package {
        "gstreamer1.0-plugins-bad" => {
            let parser = error.is_some_and(|e| {
                ["h264parse", "h265parse", "av1parse"]
                    .iter()
                    .any(|p| e.contains(p))
            });
            match api {
                _ if parser => NeedId::GstParsers,
                Api::Vaapi => NeedId::GstVa,
                Api::Nvenc => NeedId::GstNvcodec,
                _ => NeedId::GstParsers,
            }
        }
        "gstreamer1.0-plugins-good" => NeedId::GstV4l2,
        "gstreamer1.0-plugins-ugly" => NeedId::H264Encoder,
        "gstreamer1.0-libav" => NeedId::H264Decoder,
        "intel-media-va-driver-non-free" => NeedId::IntelVaDriver,
        "mesa-va-drivers" => NeedId::AmdVaDriver,
        _ => return None,
    };
    Some(Need::new(id))
}

// ------------------------------------------------------------ repositories

/// A repository RAST recognises, and only reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Repo {
    DebianNonFree,
    UbuntuUniverse,
    UbuntuMultiverse,
    RpmFusionFree,
    RpmFusionNonfree,
    FedoraOpenh264,
    Epel,
    EpelOpenh264,
    OpensuseOpenh264,
}

impl Repo {
    pub const ALL: [Repo; 9] = [
        Self::DebianNonFree,
        Self::UbuntuUniverse,
        Self::UbuntuMultiverse,
        Self::RpmFusionFree,
        Self::RpmFusionNonfree,
        Self::FedoraOpenh264,
        Self::Epel,
        Self::EpelOpenh264,
        Self::OpensuseOpenh264,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::DebianNonFree => "debian-non-free",
            Self::UbuntuUniverse => "ubuntu-universe",
            Self::UbuntuMultiverse => "ubuntu-multiverse",
            Self::RpmFusionFree => "rpmfusion-free",
            Self::RpmFusionNonfree => "rpmfusion-nonfree",
            Self::FedoraOpenh264 => "fedora-cisco-openh264",
            Self::Epel => "epel",
            Self::EpelOpenh264 => "epel-cisco-openh264",
            Self::OpensuseOpenh264 => "opensuse-openh264",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::DebianNonFree => "Debian non-free",
            Self::UbuntuUniverse => "Ubuntu universe",
            Self::UbuntuMultiverse => "Ubuntu multiverse",
            Self::RpmFusionFree => "RPM Fusion free",
            Self::RpmFusionNonfree => "RPM Fusion nonfree",
            Self::FedoraOpenh264 => "Fedora's OpenH264",
            Self::Epel => "EPEL",
            Self::EpelOpenh264 => "EPEL OpenH264",
            Self::OpensuseOpenh264 => "openSUSE OpenH264",
        }
    }

    /// The official how-to for turning the repository on.
    pub fn url(self) -> &'static str {
        match self {
            Self::DebianNonFree => "https://wiki.debian.org/SourcesList",
            Self::UbuntuUniverse | Self::UbuntuMultiverse => {
                "https://help.ubuntu.com/community/Repositories/Ubuntu"
            }
            Self::RpmFusionFree | Self::RpmFusionNonfree => "https://rpmfusion.org/Configuration",
            Self::FedoraOpenh264 => "https://docs.fedoraproject.org/en-US/quick-docs/openh264/",
            Self::Epel | Self::EpelOpenh264 => "https://docs.fedoraproject.org/en-US/epel/",
            Self::OpensuseOpenh264 => "https://en.opensuse.org/Openh264",
        }
    }

    /// Whether the manager's own files enable it.
    pub fn enabled(self, repos: &Repositories) -> bool {
        match self {
            Self::DebianNonFree => repos.has_component("non-free"),
            Self::UbuntuUniverse => repos.has_component("universe"),
            Self::UbuntuMultiverse => repos.has_component("multiverse"),
            Self::RpmFusionFree => repos.section_on(&["rpmfusion-free", "rpmfusion-free-updates"]),
            Self::RpmFusionNonfree => {
                repos.section_on(&["rpmfusion-nonfree", "rpmfusion-nonfree-updates"])
            }
            Self::FedoraOpenh264 => repos.section_on(&["fedora-cisco-openh264"]),
            Self::Epel => repos.section_on(&["epel"]),
            Self::EpelOpenh264 => repos.section_on(&["epel-cisco-openh264"]),
            Self::OpensuseOpenh264 => repos.url_on("codecs.opensuse.org"),
        }
    }

    fn json(self, enabled: bool) -> Value {
        json!({"id": self.id(), "name": self.name(), "enabled": enabled, "url": self.url()})
    }
}

// ------------------------------------------------------------ the tables

/// One candidate package and the repository it comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub package: &'static str,
    /// `None`: the distribution's default repositories.
    pub repo: Option<Repo>,
}

// Struct literals, not functions: a slice of them is promoted to a static.
macro_rules! e {
    ($package:expr) => {
        Entry {
            package: $package,
            repo: None,
        }
    };
}

macro_rules! from {
    ($package:expr, $repo:expr) => {
        Entry {
            package: $package,
            repo: Some($repo),
        }
    };
}

const NONE: &[Entry] = &[];

/// The candidate packages for `need` on `flavor`, in order (§17.18.4).
/// The NVIDIA needs follow the driver's owner instead (see [`nvidia_package`]).
/// Entries marked "to confirm" in the plan are kept as written; the container
/// run settles them.
pub fn entries(flavor: Flavor, need: NeedId) -> &'static [Entry] {
    use Flavor::*;
    use NeedId::*;
    match (flavor, need) {
        (Debian | Ubuntu, GstParsers | GstVa | GstNvcodec) => &[e!("gstreamer1.0-plugins-bad")],
        (Fedora | El, GstParsers | GstVa | GstNvcodec) => &[e!("gstreamer1-plugins-bad-free")],
        (Opensuse, GstParsers | GstVa | GstNvcodec) => &[e!("gstreamer-plugins-bad")],
        (Arch, GstVa) => &[e!("gst-plugin-va")],
        (Arch, GstParsers | GstNvcodec) => &[e!("gst-plugins-bad-libs")],

        (Debian | Ubuntu, GstV4l2) => &[e!("gstreamer1.0-plugins-good")],
        (Fedora | El, GstV4l2) => &[e!("gstreamer1-plugins-good")],
        (Opensuse, GstV4l2) => &[e!("gstreamer-plugins-good")],
        (Arch, GstV4l2) => &[e!("gst-plugins-good")],

        (Debian, H264Encoder) => &[e!("gstreamer1.0-plugins-ugly")],
        (Ubuntu, H264Encoder) => &[from!("gstreamer1.0-plugins-ugly", Repo::UbuntuUniverse)],
        (Fedora, H264Encoder | H264Decoder) => {
            &[from!("gstreamer1-plugin-openh264", Repo::FedoraOpenh264)]
        }
        (El, H264Encoder | H264Decoder) => {
            &[from!("gstreamer1-plugin-openh264", Repo::EpelOpenh264)]
        }
        (Opensuse, H264Encoder | H264Decoder) => {
            &[from!("gstreamer-plugins-bad", Repo::OpensuseOpenh264)]
        }
        (Arch, H264Encoder) => &[e!("gst-plugins-ugly")],

        (Debian, H264Decoder) => &[e!("gstreamer1.0-libav")],
        (Ubuntu, H264Decoder) => &[from!("gstreamer1.0-libav", Repo::UbuntuUniverse)],
        (Arch, H264Decoder) => &[e!("gst-libav")],

        (Debian, IntelVaDriver) => &[from!("intel-media-va-driver-non-free", Repo::DebianNonFree)],
        (Ubuntu, IntelVaDriver) => &[from!(
            "intel-media-va-driver-non-free",
            Repo::UbuntuMultiverse
        )],
        (Fedora | El, IntelVaDriver) => &[from!("intel-media-driver", Repo::RpmFusionNonfree)],
        (Opensuse | Arch, IntelVaDriver) => &[e!("intel-media-driver")],

        (Debian | Ubuntu, AmdVaDriver) => &[e!("mesa-va-drivers")],
        (Fedora, AmdVaDriver) => &[from!("mesa-va-drivers-freeworld", Repo::RpmFusionFree)],
        // EL 9's AppStream Mesa has no VA drivers (recorded); EL 10 to confirm.
        (El, AmdVaDriver) => NONE,
        (Opensuse, AmdVaDriver) => &[e!("Mesa-libva")],
        (Arch, AmdVaDriver) => &[e!("mesa")],

        (Debian | Ubuntu, GstTools) => &[e!("gstreamer1.0-tools")],
        (Fedora | El, GstTools) => &[e!("gstreamer1")],
        (Opensuse, GstTools) => &[e!("gstreamer-utils")],
        (Arch, GstTools) => &[e!("gstreamer")],

        (_, NvidiaEncode | NvidiaDecode) => NONE,

        // Browser sessions (§18.8, §18.9). Entries marked "to confirm" are
        // the usual names; the container run settles them.
        (Ubuntu, Pasta) => &[from!("passt", Repo::UbuntuUniverse)],
        (Debian | Fedora | El | Opensuse | Arch, Pasta) => &[e!("passt")],

        (Debian | Ubuntu, Xvfb) => &[e!("xvfb")],
        (Fedora | El | Opensuse, Xvfb) => &[e!("xorg-x11-server-Xvfb")],
        (Arch, Xvfb) => &[e!("xorg-server-xvfb")],

        // EL's AppStream may carry only pipewire-pulseaudio (to confirm).
        (_, Pulseaudio) => &[e!("pulseaudio")],

        // Ubuntu's `chromium` package is a snap, and RAST adds no
        // repository: the row links Google Chrome's page (see `manual`).
        (Ubuntu, Chromium) => NONE,
        (El, Chromium) => &[from!("chromium", Repo::Epel)],
        (Debian | Fedora | Opensuse | Arch, Chromium) => &[e!("chromium")],

        (_, Nftables) => &[e!("nftables")],

        // `webrtcbin` lives in the "bad" plugins; Fedora, the RHEL family
        // and Arch's package for it are to confirm.
        (Debian | Ubuntu, GstWebrtc) => &[e!("gstreamer1.0-plugins-bad")],
        (Fedora | El, GstWebrtc) => &[e!("gstreamer1-plugins-bad-free")],
        (Opensuse, GstWebrtc) => &[e!("gstreamer-plugins-bad")],
        (Arch, GstWebrtc) => &[e!("gst-plugins-bad-libs")],

        (Debian | Ubuntu, GstNice) => &[e!("gstreamer1.0-nice")],
        (Fedora | El, GstNice) => &[e!("libnice-gstreamer1")],
        (Opensuse, GstNice) => &[e!("gstreamer-plugins-libnice")],
        (Arch, GstNice) => &[e!("libnice")],

        (Debian | Ubuntu, GstBase) => &[e!("gstreamer1.0-plugins-base")],
        (Fedora | El, GstBase) => &[e!("gstreamer1-plugins-base")],
        (Opensuse, GstBase) => &[e!("gstreamer-plugins-base")],
        (Arch, GstBase) => &[e!("gst-plugins-base")],
    }
}

/// Software the distribution cannot supply and the administrator gets from
/// the project's own page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Manual {
    /// What to get.
    pub name: &'static str,
    /// Where (an https page).
    pub url: &'static str,
}

/// The page that supplies `need` on `flavor` when the tables list no
/// package for it: Ubuntu's Chromium is a snap, so its row links Google
/// Chrome's download page instead of an Install button.
pub fn manual(flavor: Flavor, need: NeedId) -> Option<Manual> {
    match (flavor, need) {
        (Flavor::Ubuntu, NeedId::Chromium) => Some(Manual {
            name: "Google Chrome",
            url: "https://www.google.com/chrome/",
        }),
        _ => None,
    }
}

/// Every package name the tables list for `flavor` (the NVIDIA libraries
/// follow the driver's owner instead; see [`nvidia_listed`]).
pub fn listed_packages(flavor: Flavor) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = NeedId::ALL
        .iter()
        .flat_map(|need| entries(flavor, *need).iter().map(|e| e.package))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether `package` is an NVIDIA library package named by the owner rules
/// of `flavor` and `manager` for `version` (`libnvidia-encode-<major>`,
/// `xorg-x11-drv-nvidia[-<branch>xx]-cuda-libs`, `nvidia-video-G0<d>`).
pub fn nvidia_listed(flavor: Flavor, package: &str, version: &str) -> bool {
    match flavor {
        Flavor::Ubuntu => ["libnvidia-encode-", "libnvidia-decode-"]
            .iter()
            .find_map(|p| package.strip_prefix(p))
            .is_some_and(|rest| {
                let (digits, _server) = split_server(rest);
                valid_major(digits) && version.split('.').next() == Some(digits)
            }),
        Flavor::Debian => matches!(package, "libnvidia-encode1" | "libnvcuvid1"),
        Flavor::Fedora | Flavor::El => {
            package == "nvidia-driver-cuda-libs"
                || package
                    .strip_prefix("xorg-x11-drv-nvidia")
                    .and_then(|r| r.strip_suffix("-cuda-libs"))
                    .is_some_and(|branch| branch.is_empty() || valid_branch(branch))
        }
        Flavor::Opensuse => package
            .strip_prefix("nvidia-video-G0")
            .is_some_and(|d| d.len() == 1 && d.bytes().all(|b| b.is_ascii_digit())),
        Flavor::Arch => false,
    }
}

fn valid_major(digits: &str) -> bool {
    !digits.is_empty() && digits.len() <= 4 && digits.bytes().all(|b| b.is_ascii_digit())
}

/// `-<digits>xx` with three or four digits.
fn valid_branch(text: &str) -> bool {
    text.strip_prefix('-')
        .and_then(|t| t.strip_suffix("xx"))
        .is_some_and(|d| (3..=4).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

/// `595-server` → (`595`, true); `595` → (`595`, false).
fn split_server(rest: &str) -> (&str, bool) {
    match rest.strip_suffix("-server") {
        Some(digits) => (digits, true),
        None => (rest, false),
    }
}

/// The library package that matches the distribution package `owner`, which
/// owns the loaded driver's userspace (§17.18.5): `None` when the owner is
/// not one of the driver packages RAST knows, so NVIDIA's download takes
/// over.
pub fn nvidia_package(
    flavor: Flavor,
    need: NeedId,
    version: &str,
    owner: Option<&str>,
) -> Option<String> {
    let owner = owner?;
    let encode = need == NeedId::NvidiaEncode;
    let major = version.split('.').next()?;
    if !need.is_nvidia() || !valid_version(version) {
        return None;
    }
    match flavor {
        Flavor::Ubuntu => {
            // libnvidia-(compute|gl|extra|common)-<major>[-server]
            let rest = ["compute", "gl", "extra", "common"]
                .iter()
                .find_map(|kind| owner.strip_prefix(&format!("libnvidia-{kind}-")))?;
            let (digits, server) = split_server(rest);
            if !valid_major(digits) || digits != major {
                return None;
            }
            let suffix = if server { "-server" } else { "" };
            let kind = if encode { "encode" } else { "decode" };
            Some(format!("libnvidia-{kind}-{digits}{suffix}"))
        }
        Flavor::Debian => {
            matches!(owner, "libnvidia-ml1" | "libcuda1" | "libnvidia-glcore").then(|| {
                if encode {
                    "libnvidia-encode1"
                } else {
                    "libnvcuvid1"
                }
                .to_string()
            })
        }
        Flavor::Fedora | Flavor::El => {
            if let Some(rest) = owner.strip_prefix("xorg-x11-drv-nvidia") {
                // xorg-x11-drv-nvidia[-<branch>xx][-cuda]-libs
                let rest = rest.strip_suffix("-libs")?;
                let branch = rest.strip_suffix("-cuda").unwrap_or(rest);
                (branch.is_empty() || valid_branch(branch))
                    .then(|| format!("xorg-x11-drv-nvidia{branch}-cuda-libs"))
            } else {
                matches!(
                    owner,
                    "nvidia-driver-libs" | "nvidia-driver-cuda-libs" | "libnvidia-ml"
                )
                .then(|| "nvidia-driver-cuda-libs".to_string())
            }
        }
        Flavor::Opensuse => {
            // nvidia-(compute|gl|video|common)-G0<d>
            let generation = ["compute", "gl", "video", "common"]
                .iter()
                .find_map(|kind| owner.strip_prefix(&format!("nvidia-{kind}-G0")))?;
            (generation.len() == 1 && generation.bytes().all(|b| b.is_ascii_digit()))
                .then(|| format!("nvidia-video-G0{generation}"))
        }
        Flavor::Arch => None,
    }
}

// ------------------------------------------------------------ suggestions

/// Where a suggestion's software comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// The distribution's package manager.
    Distro,
    /// NVIDIA's own download.
    Nvidia,
}

/// What the report offers for one need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub need: Need,
    /// The package (or, for NVIDIA's download, the file) to install; `None`
    /// when the system has nothing to install here.
    pub package: Option<String>,
    pub manager: Option<Manager>,
    pub source: Option<Source>,
    /// The distribution's NVIDIA libraries fall back to NVIDIA's download
    /// inside one Install.
    pub fallback_nvidia: bool,
    /// The repository the package comes from, when it is not a default one.
    pub repository: Option<Repo>,
    pub repository_enabled: bool,
    /// The file whose owner the install script checks again (NVIDIA).
    pub marker: Option<String>,
    /// Where to get it when there is nothing to install (§18.8).
    pub manual: Option<Manual>,
}

impl Suggestion {
    /// The `install` object of an API row (§17.18.8).
    pub fn row_json(&self) -> Value {
        let mut row = json!({
            "need": self.need.id.as_str(),
            "label": self.need.id.label(),
            "upstream": self.need.id.upstream(),
            "package": self.package,
            "manager": self.manager.map(Manager::as_str),
            "version": self.need.version,
            "source": self.source,
            "fallback": self.fallback_nvidia.then_some("nvidia"),
            "repository": self.repository_json(),
        });
        // Only the rows that need it carry the key.
        if let (Some(manual), Some(object)) = (self.manual, row.as_object_mut()) {
            object.insert(
                "manual".into(),
                json!({"name": manual.name, "url": manual.url}),
            );
        }
        row
    }

    pub fn repository_json(&self) -> Value {
        self.repository
            .map_or(Value::Null, |r| r.json(self.repository_enabled))
    }
}

/// What the owner lookup found for the loaded driver.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriverOwner {
    /// The file the owner was asked about.
    pub marker: String,
    pub package: String,
}

/// The ingredients of a report's suggestions.
pub struct Resolver<'a> {
    pub system: &'a System,
    pub repos: &'a Repositories,
    /// The driver's owner per module version.
    pub owners: &'a BTreeMap<String, DriverOwner>,
    /// `x86_64` or `aarch64` (RAST's own build): NVIDIA's download folder.
    pub arch: &'a str,
}

impl Resolver<'_> {
    /// The suggestion for `need`.
    pub fn resolve(&self, need: &Need) -> Suggestion {
        let mut out = Suggestion {
            need: need.clone(),
            package: None,
            manager: None,
            source: None,
            fallback_nvidia: false,
            repository: None,
            repository_enabled: true,
            marker: None,
            manual: None,
        };
        if need.id.is_nvidia() {
            return self.resolve_nvidia(out);
        }
        let (Some(manager), Some(flavor)) = (self.system.manager, self.system.flavor) else {
            return out;
        };
        out.manual = manual(flavor, need.id);
        let list = entries(flavor, need.id);
        // The first entry whose repository is on; with none on, the first
        // entry and its repository line.
        let chosen = list
            .iter()
            .find(|entry| entry.repo.is_none_or(|r| r.enabled(self.repos)))
            .or_else(|| list.first());
        if let Some(entry) = chosen {
            out.package = Some(entry.package.to_string());
            out.manager = Some(manager);
            out.source = Some(Source::Distro);
            if let Some(repo) = entry.repo {
                out.repository = Some(repo);
                out.repository_enabled = repo.enabled(self.repos);
            }
        }
        out
    }

    fn resolve_nvidia(&self, mut out: Suggestion) -> Suggestion {
        let Some(version) = out.need.version.clone() else {
            return out;
        };
        let owner = self.owners.get(&version);
        let from_distro = match (self.system.manager, self.system.flavor, owner) {
            (Some(manager), Some(flavor), Some(owner)) => {
                nvidia_package(flavor, out.need.id, &version, Some(&owner.package))
                    .map(|package| (manager, package, owner.marker.clone()))
            }
            _ => None,
        };
        if let Some((manager, package, marker)) = from_distro {
            out.package = Some(package);
            out.manager = Some(manager);
            out.source = Some(Source::Distro);
            out.fallback_nvidia = self.system.nvidia_download;
            out.marker = Some(marker);
        } else if self.system.nvidia_download {
            out.package = Some(format!("NVIDIA-Linux-{}-{version}", self.arch));
            out.source = Some(Source::Nvidia);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_stored_need_with_a_bad_version_reads_as_none() {
        let read = |text: &str| serde_json::from_str::<Need>(text).unwrap();
        assert_eq!(
            read(r#"{"id":"nvidia-encode","version":"595.112.07"}"#).version,
            Some("595.112.07".to_string())
        );
        for bad in ["595.1; id", "", "a.b", "1..2", "../x", "1.2.3.4.5.6.7.8.9"] {
            let json = serde_json::json!({"id": "nvidia-encode", "version": bad}).to_string();
            assert_eq!(read(&json).version, None, "{bad}");
        }
        assert_eq!(read(r#"{"id":"nvidia-encode"}"#).version, None);
        assert_eq!(
            read(r#"{"id":"nvidia-encode","version":null}"#).version,
            None
        );
    }

    use super::*;
    use crate::hardware::distro::Family;

    const FLAVORS: [Flavor; 6] = [
        Flavor::Debian,
        Flavor::Ubuntu,
        Flavor::Fedora,
        Flavor::El,
        Flavor::Opensuse,
        Flavor::Arch,
    ];

    fn system(flavor: Flavor) -> System {
        let family = match flavor {
            Flavor::Debian | Flavor::Ubuntu => Family::Apt,
            Flavor::Fedora | Flavor::El => Family::Dnf,
            Flavor::Opensuse => Family::Zypper,
            Flavor::Arch => Family::Pacman,
        };
        System {
            name: "Test".into(),
            id: Some("test".into()),
            version_id: None,
            family: Some(family),
            flavor: Some(flavor),
            manager: Some(family),
            dnf5: false,
            immutable: false,
            nvidia_download: true,
        }
    }

    fn repos_with(on: &[Repo]) -> Repositories {
        let mut repos = Repositories::default();
        let mut yum = String::new();
        let mut apt = String::new();
        for repo in on {
            match repo {
                Repo::DebianNonFree => apt.push_str("deb http://x/ s main non-free\n"),
                Repo::UbuntuUniverse => apt.push_str("deb http://x/ s universe\n"),
                Repo::UbuntuMultiverse => apt.push_str("deb http://x/ s multiverse\n"),
                Repo::RpmFusionFree => yum.push_str("[rpmfusion-free]\n"),
                Repo::RpmFusionNonfree => yum.push_str("[rpmfusion-nonfree-updates]\n"),
                Repo::FedoraOpenh264 => yum.push_str("[fedora-cisco-openh264]\n"),
                Repo::Epel => yum.push_str("[epel]\n"),
                Repo::EpelOpenh264 => yum.push_str("[epel-cisco-openh264]\n"),
                Repo::OpensuseOpenh264 => {
                    yum.push_str("[o]\nbaseurl=http://codecs.opensuse.org/openh264/x\n")
                }
            }
        }
        repos.add_sources_list(&apt);
        repos.add_repo_file(&yum);
        repos
    }

    fn resolve(
        flavor: Flavor,
        repos: &Repositories,
        owners: &BTreeMap<String, DriverOwner>,
        need: Need,
    ) -> Suggestion {
        let system = system(flavor);
        Resolver {
            system: &system,
            repos,
            owners,
            arch: "x86_64",
        }
        .resolve(&need)
    }

    #[test]
    fn every_need_has_a_package_or_a_reason_per_family() {
        let none = BTreeMap::new();
        let all = repos_with(&Repo::ALL);
        for flavor in FLAVORS {
            for id in NeedId::ALL {
                if id.is_nvidia() {
                    continue;
                }
                let list = entries(flavor, id);
                if list.is_empty() {
                    // EL has no AMD VA-API package, and Ubuntu's Chromium is
                    // a snap (Google Chrome's page instead): the known gaps.
                    assert!(
                        matches!(
                            (flavor, id),
                            (Flavor::El, NeedId::AmdVaDriver) | (Flavor::Ubuntu, NeedId::Chromium)
                        ),
                        "{flavor:?} {id:?}"
                    );
                    let s = resolve(flavor, &all, &none, Need::new(id));
                    assert_eq!((s.package, s.source), (None, None));
                } else {
                    let s = resolve(flavor, &all, &none, Need::new(id));
                    assert_eq!(
                        s.package.as_deref(),
                        Some(list[0].package),
                        "{flavor:?} {id:?}"
                    );
                    assert_eq!(s.source, Some(Source::Distro));
                }
            }
        }
        // Spot checks against the plan's table.
        let package = |flavor, id| entries(flavor, id)[0].package;
        assert_eq!(package(Flavor::Arch, NeedId::GstVa), "gst-plugin-va");
        assert_eq!(
            package(Flavor::Arch, NeedId::GstParsers),
            "gst-plugins-bad-libs"
        );
        assert_eq!(
            package(Flavor::Arch, NeedId::GstNvcodec),
            "gst-plugins-bad-libs"
        );
        assert_eq!(
            package(Flavor::Fedora, NeedId::H264Encoder),
            "gstreamer1-plugin-openh264"
        );
        assert_eq!(
            package(Flavor::El, NeedId::H264Decoder),
            "gstreamer1-plugin-openh264"
        );
        assert_eq!(
            package(Flavor::Opensuse, NeedId::H264Encoder),
            "gstreamer-plugins-bad"
        );
        assert_eq!(
            package(Flavor::Ubuntu, NeedId::IntelVaDriver),
            "intel-media-va-driver-non-free"
        );
        assert_eq!(
            package(Flavor::Fedora, NeedId::AmdVaDriver),
            "mesa-va-drivers-freeworld"
        );
        assert_eq!(
            package(Flavor::Opensuse, NeedId::GstTools),
            "gstreamer-utils"
        );
    }

    #[test]
    fn session_needs_have_a_package_per_family() {
        let none = BTreeMap::new();
        let all = repos_with(&Repo::ALL);
        let session = [
            NeedId::Pasta,
            NeedId::Xvfb,
            NeedId::Pulseaudio,
            NeedId::Chromium,
            NeedId::Nftables,
            NeedId::GstWebrtc,
            NeedId::GstNice,
            NeedId::GstBase,
        ];
        for id in session {
            for flavor in FLAVORS {
                let list = entries(flavor, id);
                if (flavor, id) == (Flavor::Ubuntu, NeedId::Chromium) {
                    assert!(list.is_empty());
                    continue;
                }
                assert_eq!(list.len(), 1, "{flavor:?} {id:?}");
                let s = resolve(flavor, &all, &none, Need::new(id));
                assert_eq!(s.package.as_deref(), Some(list[0].package));
                assert_eq!(s.source, Some(Source::Distro));
                assert_eq!(s.row_json().get("manual"), None, "{flavor:?} {id:?}");
            }
        }
        let package = |flavor, id| entries(flavor, id)[0].package;
        // pasta is `passt` everywhere; Ubuntu has it in universe.
        for flavor in FLAVORS {
            assert_eq!(package(flavor, NeedId::Pasta), "passt", "{flavor:?}");
            assert_eq!(package(flavor, NeedId::Nftables), "nftables", "{flavor:?}");
            assert_eq!(
                package(flavor, NeedId::Pulseaudio),
                "pulseaudio",
                "{flavor:?}"
            );
        }
        assert_eq!(
            entries(Flavor::Ubuntu, NeedId::Pasta)[0].repo,
            Some(Repo::UbuntuUniverse)
        );
        assert_eq!(entries(Flavor::Debian, NeedId::Pasta)[0].repo, None);
        let off = resolve(
            Flavor::Ubuntu,
            &Repositories::default(),
            &none,
            Need::new(NeedId::Pasta),
        );
        assert_eq!(off.package.as_deref(), Some("passt"));
        assert_eq!(off.repository, Some(Repo::UbuntuUniverse));
        assert!(!off.repository_enabled);
        // Xvfb, per family.
        assert_eq!(package(Flavor::Debian, NeedId::Xvfb), "xvfb");
        assert_eq!(package(Flavor::Ubuntu, NeedId::Xvfb), "xvfb");
        assert_eq!(
            package(Flavor::Fedora, NeedId::Xvfb),
            "xorg-x11-server-Xvfb"
        );
        assert_eq!(package(Flavor::El, NeedId::Xvfb), "xorg-x11-server-Xvfb");
        assert_eq!(
            package(Flavor::Opensuse, NeedId::Xvfb),
            "xorg-x11-server-Xvfb"
        );
        assert_eq!(package(Flavor::Arch, NeedId::Xvfb), "xorg-server-xvfb");
        // Chromium: a package where the distribution ships a real one.
        for flavor in [
            Flavor::Debian,
            Flavor::Fedora,
            Flavor::Opensuse,
            Flavor::Arch,
        ] {
            assert_eq!(package(flavor, NeedId::Chromium), "chromium", "{flavor:?}");
            assert_eq!(entries(flavor, NeedId::Chromium)[0].repo, None);
            assert_eq!(manual(flavor, NeedId::Chromium), None);
        }
        // The RHEL family gets it from EPEL.
        assert_eq!(package(Flavor::El, NeedId::Chromium), "chromium");
        assert_eq!(
            entries(Flavor::El, NeedId::Chromium)[0].repo,
            Some(Repo::Epel)
        );
        let epel_off = resolve(
            Flavor::El,
            &Repositories::default(),
            &none,
            Need::new(NeedId::Chromium),
        );
        assert_eq!(epel_off.repository, Some(Repo::Epel));
        assert!(!epel_off.repository_enabled);
        // Ubuntu's Chromium is a snap: no package, Google Chrome's page.
        let ubuntu = resolve(Flavor::Ubuntu, &all, &none, Need::new(NeedId::Chromium));
        assert_eq!(
            (ubuntu.package.clone(), ubuntu.manager, ubuntu.source),
            (None, None, None)
        );
        let row = ubuntu.row_json();
        assert_eq!(row["need"], "chromium");
        assert_eq!(row["package"], Value::Null);
        assert_eq!(row["manual"]["name"], "Google Chrome");
        let url = row["manual"]["url"].as_str().unwrap();
        assert!(url.starts_with("https://www.google.com/"), "{url}");
        for flavor in FLAVORS {
            for id in NeedId::ALL {
                if let Some(m) = manual(flavor, id) {
                    assert_eq!((flavor, id), (Flavor::Ubuntu, NeedId::Chromium));
                    assert!(m.url.starts_with("https://") && !m.name.is_empty());
                    assert!(entries(flavor, id).is_empty(), "a link replaces the button");
                }
            }
        }
        // WebRTC parts.
        assert_eq!(
            package(Flavor::Debian, NeedId::GstWebrtc),
            "gstreamer1.0-plugins-bad"
        );
        assert_eq!(
            package(Flavor::Ubuntu, NeedId::GstNice),
            "gstreamer1.0-nice"
        );
        assert_eq!(
            package(Flavor::Fedora, NeedId::GstNice),
            "libnice-gstreamer1"
        );
        assert_eq!(package(Flavor::El, NeedId::GstNice), "libnice-gstreamer1");
        assert_eq!(
            package(Flavor::Opensuse, NeedId::GstNice),
            "gstreamer-plugins-libnice"
        );
        assert_eq!(package(Flavor::Arch, NeedId::GstNice), "libnice");
        assert_eq!(
            package(Flavor::Debian, NeedId::GstBase),
            "gstreamer1.0-plugins-base"
        );
        assert_eq!(
            package(Flavor::Fedora, NeedId::GstBase),
            "gstreamer1-plugins-base"
        );
        assert_eq!(
            package(Flavor::Opensuse, NeedId::GstBase),
            "gstreamer-plugins-base"
        );
        assert_eq!(package(Flavor::Arch, NeedId::GstBase), "gst-plugins-base");
        // Ids, labels and the page's lines.
        let ids: Vec<&str> = session.iter().map(|id| id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "pasta",
                "xvfb",
                "pulseaudio",
                "chromium",
                "nftables",
                "gst-webrtc",
                "gst-nice",
                "gst-base"
            ]
        );
        assert_eq!(
            Need::new(NeedId::Pasta).hint(),
            "Needs pasta network helper (passt)."
        );
        // Every id stays unique and listed once.
        let mut all_ids: Vec<&str> = NeedId::ALL.iter().map(|id| id.as_str()).collect();
        all_ids.sort_unstable();
        all_ids.dedup();
        assert_eq!(all_ids.len(), NeedId::ALL.len());
        // The new needs are no NVIDIA ones and carry no version.
        for id in session {
            assert!(Need::nvidia(id, "595.1").is_none());
        }
    }

    #[test]
    fn packages_are_plain_tokens() {
        for flavor in FLAVORS {
            for package in listed_packages(flavor) {
                assert!(
                    !package.starts_with('-')
                        && package
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"+-._".contains(&b)),
                    "{package}"
                );
            }
        }
        // The NVIDIA names are no table entries: the owner decides them.
        assert!(!listed_packages(Flavor::Debian).contains(&"libnvcuvid1"));
        for (flavor, package, version, listed) in [
            (Flavor::Ubuntu, "libnvidia-encode-595", "595.112.07", true),
            (
                Flavor::Ubuntu,
                "libnvidia-decode-595-server",
                "595.112.07",
                true,
            ),
            (Flavor::Ubuntu, "libnvidia-encode-550", "595.112.07", false),
            (Flavor::Ubuntu, "libnvidia-encode-5a5", "5a5.1", false),
            (Flavor::Ubuntu, "libnvidia-encode-12345", "12345.1", false),
            (Flavor::Ubuntu, "libnvidia-encode-", "595.1", false),
            (Flavor::Debian, "libnvidia-encode1", "535.1", true),
            (Flavor::Debian, "libnvidia-encode-535", "535.1", false),
            (
                Flavor::Fedora,
                "xorg-x11-drv-nvidia-cuda-libs",
                "620.73.04",
                true,
            ),
            (
                Flavor::Fedora,
                "xorg-x11-drv-nvidia-470xx-cuda-libs",
                "470.1",
                true,
            ),
            (Flavor::El, "nvidia-driver-cuda-libs", "595.1", true),
            (
                Flavor::Fedora,
                "xorg-x11-drv-nvidia-47xx-cuda-libs",
                "470.1",
                false,
            ),
            (Flavor::Fedora, "xorg-x11-drv-nvidia-cuda", "620.1", false),
            (Flavor::Opensuse, "nvidia-video-G07", "595.1", true),
            (Flavor::Opensuse, "nvidia-video-G007", "595.1", false),
            (Flavor::Opensuse, "nvidia-video-Gxx", "595.1", false),
            (Flavor::Arch, "nvidia-utils", "595.1", false),
        ] {
            assert_eq!(nvidia_listed(flavor, package, version), listed, "{package}");
        }
    }

    fn owner(version: &str, package: &str) -> BTreeMap<String, DriverOwner> {
        BTreeMap::from([(
            version.to_string(),
            DriverOwner {
                marker: format!("/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.{version}"),
                package: package.to_string(),
            },
        )])
    }

    #[test]
    fn nvidia_packages_follow_the_owner() {
        let repos = Repositories::default();
        let v = "595.112.07";
        let enc = Need::nvidia(NeedId::NvidiaEncode, v).unwrap();
        let dec = Need::nvidia(NeedId::NvidiaDecode, v).unwrap();
        let pkg = |flavor, owners: &BTreeMap<String, DriverOwner>, need: &Need| {
            let s = resolve(flavor, &repos, owners, need.clone());
            (s.package, s.source, s.fallback_nvidia)
        };
        // This server: Ubuntu names, the owner holds the major.
        let ubuntu = owner(v, "libnvidia-compute-595");
        assert_eq!(
            pkg(Flavor::Ubuntu, &ubuntu, &enc),
            (
                Some("libnvidia-encode-595".into()),
                Some(Source::Distro),
                true
            )
        );
        assert_eq!(
            pkg(Flavor::Ubuntu, &ubuntu, &dec).0.as_deref(),
            Some("libnvidia-decode-595")
        );
        let server = owner(v, "libnvidia-gl-595-server");
        assert_eq!(
            pkg(Flavor::Ubuntu, &server, &enc).0.as_deref(),
            Some("libnvidia-encode-595-server")
        );
        // An owner of another major, or one RAST does not know: NVIDIA's download.
        for other in [
            "libnvidia-compute-550",
            "nvidia-kernel-source-595",
            "cuda-drivers",
        ] {
            let got = pkg(Flavor::Ubuntu, &owner(v, other), &enc);
            assert_eq!(
                got,
                (
                    Some("NVIDIA-Linux-x86_64-595.112.07".into()),
                    Some(Source::Nvidia),
                    false
                ),
                "{other}"
            );
        }
        // No owner at all.
        assert_eq!(
            pkg(Flavor::Ubuntu, &BTreeMap::new(), &enc).1,
            Some(Source::Nvidia)
        );
        // Debian.
        assert_eq!(
            pkg(
                Flavor::Debian,
                &owner("535.1", "libnvidia-ml1"),
                &Need::nvidia(NeedId::NvidiaEncode, "535.1").unwrap()
            )
            .0
            .as_deref(),
            Some("libnvidia-encode1")
        );
        assert_eq!(
            pkg(
                Flavor::Debian,
                &owner("535.1", "libcuda1"),
                &Need::nvidia(NeedId::NvidiaDecode, "535.1").unwrap()
            )
            .0
            .as_deref(),
            Some("libnvcuvid1")
        );
        // RPM Fusion's packages, with and without a legacy branch.
        for (owner_name, want) in [
            ("xorg-x11-drv-nvidia-libs", "xorg-x11-drv-nvidia-cuda-libs"),
            (
                "xorg-x11-drv-nvidia-cuda-libs",
                "xorg-x11-drv-nvidia-cuda-libs",
            ),
            (
                "xorg-x11-drv-nvidia-470xx-libs",
                "xorg-x11-drv-nvidia-470xx-cuda-libs",
            ),
            (
                "xorg-x11-drv-nvidia-470xx-cuda-libs",
                "xorg-x11-drv-nvidia-470xx-cuda-libs",
            ),
            ("nvidia-driver-libs", "nvidia-driver-cuda-libs"),
            ("libnvidia-ml", "nvidia-driver-cuda-libs"),
        ] {
            let got = pkg(Flavor::Fedora, &owner(v, owner_name), &enc);
            assert_eq!(got.0.as_deref(), Some(want), "{owner_name}");
            // Both libraries live in one package.
            assert_eq!(
                pkg(Flavor::El, &owner(v, owner_name), &dec).0.as_deref(),
                Some(want)
            );
        }
        assert_eq!(
            pkg(
                Flavor::Fedora,
                &owner(v, "xorg-x11-drv-nvidia-bogus-libs"),
                &enc
            )
            .1,
            Some(Source::Nvidia)
        );
        // openSUSE by generation.
        assert_eq!(
            pkg(Flavor::Opensuse, &owner(v, "nvidia-compute-G07"), &enc)
                .0
                .as_deref(),
            Some("nvidia-video-G07")
        );
        assert_eq!(
            pkg(Flavor::Opensuse, &owner(v, "nvidia-gl-G06"), &dec)
                .0
                .as_deref(),
            Some("nvidia-video-G06")
        );
        // Arch always downloads, owner or not.
        assert_eq!(
            pkg(Flavor::Arch, &owner(v, "nvidia-utils"), &enc),
            (
                Some("NVIDIA-Linux-x86_64-595.112.07".into()),
                Some(Source::Nvidia),
                false
            )
        );
        // The owner of another version does not count.
        assert_eq!(
            pkg(
                Flavor::Ubuntu,
                &owner("550.1", "libnvidia-compute-550"),
                &enc
            )
            .1,
            Some(Source::Nvidia)
        );
        // The owner's package carries the marker for the script's check.
        let s = resolve(Flavor::Ubuntu, &repos, &ubuntu, enc.clone());
        assert_eq!(
            s.marker.as_deref(),
            Some("/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07")
        );
        // Without a manager or the download there is nothing to install.
        let mut bare = system(Flavor::Ubuntu);
        bare.manager = None;
        bare.nvidia_download = false;
        let none = BTreeMap::new();
        let s = Resolver {
            system: &bare,
            repos: &repos,
            owners: &none,
            arch: "x86_64",
        }
        .resolve(&enc);
        assert_eq!((s.package, s.source), (None, None));
        // A manager-less system with the download offers NVIDIA's file.
        bare.nvidia_download = true;
        let s = Resolver {
            system: &bare,
            repos: &repos,
            owners: &ubuntu,
            arch: "aarch64",
        }
        .resolve(&enc);
        assert_eq!(
            s.package.as_deref(),
            Some("NVIDIA-Linux-aarch64-595.112.07")
        );
        assert_eq!(s.manager, None);
    }

    #[test]
    fn a_repository_that_is_off_shows_its_line() {
        let none = BTreeMap::new();
        let need = Need::new(NeedId::IntelVaDriver);
        let off = resolve(
            Flavor::Fedora,
            &Repositories::default(),
            &none,
            need.clone(),
        );
        assert_eq!(off.package.as_deref(), Some("intel-media-driver"));
        assert_eq!(off.repository, Some(Repo::RpmFusionNonfree));
        assert!(!off.repository_enabled);
        let json = off.row_json();
        assert_eq!(json["repository"]["id"], "rpmfusion-nonfree");
        assert_eq!(json["repository"]["name"], "RPM Fusion nonfree");
        assert_eq!(json["repository"]["enabled"], false);
        assert_eq!(
            json["repository"]["url"],
            "https://rpmfusion.org/Configuration"
        );
        assert_eq!(json["manager"], "dnf");
        assert_eq!(json["source"], "distro");
        assert_eq!(json["fallback"], Value::Null);
        let on = resolve(
            Flavor::Fedora,
            &repos_with(&[Repo::RpmFusionNonfree]),
            &none,
            need,
        );
        assert!(on.repository_enabled);
        assert_eq!(on.repository_json()["enabled"], true);
        // Default repositories carry no repository line.
        let plain = resolve(
            Flavor::Fedora,
            &Repositories::default(),
            &none,
            Need::new(NeedId::GstV4l2),
        );
        assert_eq!(plain.repository_json(), Value::Null);
        // Each recognised repository has a name and an https how-to.
        for repo in Repo::ALL {
            assert!(
                !repo.name().is_empty() && repo.url().starts_with("https://"),
                "{repo:?}"
            );
            assert!(!repo.enabled(&Repositories::default()), "{repo:?}");
            assert!(repo.enabled(&repos_with(&[repo])), "{repo:?}");
        }
        // Debian's non-free and OpenH264 on openSUSE.
        let s = resolve(
            Flavor::Debian,
            &Repositories::default(),
            &none,
            Need::new(NeedId::IntelVaDriver),
        );
        assert_eq!(s.repository, Some(Repo::DebianNonFree));
        let s = resolve(
            Flavor::Opensuse,
            &Repositories::default(),
            &none,
            Need::new(NeedId::H264Encoder),
        );
        assert_eq!(
            (s.package.as_deref(), s.repository),
            (Some("gstreamer-plugins-bad"), Some(Repo::OpensuseOpenh264))
        );
    }

    #[test]
    fn nvidia_entries_never_wait_for_a_repository() {
        let v = "595.112.07";
        for flavor in FLAVORS {
            for id in [NeedId::NvidiaEncode, NeedId::NvidiaDecode] {
                assert!(entries(flavor, id).is_empty(), "{flavor:?}");
                let s = resolve(
                    flavor,
                    &Repositories::default(),
                    &BTreeMap::new(),
                    Need::nvidia(id, v).unwrap(),
                );
                assert_eq!(s.repository, None, "{flavor:?}");
                assert!(s.repository_enabled);
                assert!(
                    s.package.is_some(),
                    "{flavor:?}: NVIDIA's download is offered"
                );
            }
        }
    }

    #[test]
    fn no_manager_names_the_need_only() {
        let mut system = system(Flavor::Fedora);
        system.manager = None;
        let repos = Repositories::default();
        let owners = BTreeMap::new();
        let s = Resolver {
            system: &system,
            repos: &repos,
            owners: &owners,
            arch: "x86_64",
        }
        .resolve(&Need::new(NeedId::GstParsers));
        assert_eq!((s.package.clone(), s.manager, s.source), (None, None, None));
        let json = s.row_json();
        assert_eq!(json["label"], "GStreamer video parsers");
        assert_eq!(json["upstream"], "GStreamer \"bad\" plugins");
        assert_eq!(json["package"], Value::Null);
    }

    #[test]
    fn rows_from_the_install_button_map_to_needs() {
        let legacy = |package: &str, version: Option<&str>| LegacyInstall {
            package: package.into(),
            version: version.map(str::to_string),
        };
        let map = |package: &str, version, api, error: Option<&str>| {
            legacy_need(&legacy(package, version), api, error).map(|n| (n.id, n.version))
        };
        use NeedId::*;
        assert_eq!(
            map("gstreamer1.0-plugins-bad", None, Api::Vaapi, None),
            Some((GstVa, None))
        );
        assert_eq!(
            map("gstreamer1.0-plugins-bad", None, Api::Nvenc, None),
            Some((GstNvcodec, None))
        );
        assert_eq!(
            map(
                "gstreamer1.0-plugins-bad",
                None,
                Api::Vaapi,
                Some("GStreamer has no h265parse")
            ),
            Some((GstParsers, None))
        );
        assert_eq!(
            map("gstreamer1.0-plugins-bad", None, Api::Software, None),
            Some((GstParsers, None))
        );
        assert_eq!(
            map("gstreamer1.0-plugins-good", None, Api::V4l2, None),
            Some((GstV4l2, None))
        );
        assert_eq!(
            map("gstreamer1.0-plugins-ugly", None, Api::Software, None),
            Some((H264Encoder, None))
        );
        assert_eq!(
            map("gstreamer1.0-libav", None, Api::Software, None),
            Some((H264Decoder, None))
        );
        assert_eq!(
            map("intel-media-va-driver-non-free", None, Api::Vaapi, None),
            Some((IntelVaDriver, None))
        );
        assert_eq!(
            map("mesa-va-drivers", None, Api::Vaapi, None),
            Some((AmdVaDriver, None))
        );
        assert_eq!(
            map("libnvidia-encode-595", Some("595.112.07"), Api::Nvenc, None),
            Some((NvidiaEncode, Some("595.112.07".into())))
        );
        assert_eq!(
            map("libnvidia-decode-595", Some("595.112.07"), Api::Nvenc, None),
            Some((NvidiaDecode, Some("595.112.07".into())))
        );
        for (package, version) in [
            ("i965-va-driver", None),
            ("bash", None),
            ("libnvidia-encode-595", None),
            ("libnvidia-encode-550", Some("595.112.07")),
            ("libnvidia-encode-595", Some("595.1; id")),
            ("gstreamer1.0-plugins-bad", Some("1.0")),
            ("", None),
        ] {
            assert_eq!(map(package, version, Api::Vaapi, None), None, "{package}");
        }
    }

    #[test]
    fn needs_have_labels_and_serialise_plainly() {
        for id in NeedId::ALL {
            assert!(!id.label().is_empty() && !id.upstream().is_empty());
            assert_eq!(serde_json::to_value(id).unwrap(), json!(id.as_str()));
        }
        assert_eq!(
            serde_json::to_value(Need::new(NeedId::GstVa)).unwrap(),
            json!({"id": "gst-va"})
        );
        let nv = Need::nvidia(NeedId::NvidiaEncode, "595.112.07").unwrap();
        assert_eq!(
            serde_json::to_value(&nv).unwrap(),
            json!({"id": "nvidia-encode", "version": "595.112.07"})
        );
        assert!(Need::nvidia(NeedId::GstVa, "595.1").is_none());
        assert!(Need::nvidia(NeedId::NvidiaEncode, "595;1").is_none());
        assert!(nv
            .hint()
            .contains("NVIDIA video encoding library at 595.112.07"));
        assert_eq!(
            Need::new(NeedId::GstParsers).hint(),
            "Needs GStreamer video parsers (GStreamer \"bad\" plugins)."
        );
    }

    #[test]
    fn builds_without_encoders_need_the_full_driver() {
        // The rule lives in video::hint (it reads the userspace files);
        // here: the need it names resolves to RPM Fusion's builds.
        let none = BTreeMap::new();
        let amd = resolve(
            Flavor::Fedora,
            &Repositories::default(),
            &none,
            Need::new(NeedId::AmdVaDriver),
        );
        assert_eq!(amd.package.as_deref(), Some("mesa-va-drivers-freeworld"));
        assert_eq!(amd.repository, Some(Repo::RpmFusionFree));
        let intel = resolve(
            Flavor::Fedora,
            &Repositories::default(),
            &none,
            Need::new(NeedId::IntelVaDriver),
        );
        assert_eq!(intel.package.as_deref(), Some("intel-media-driver"));
        assert_eq!(intel.repository, Some(Repo::RpmFusionNonfree));
    }
}
