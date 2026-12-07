//! The test plan for video codecs (pure): which test encodes and decodes
//! to run for an inventory, the argv of each transient unit, the output
//! check, failure classes, hints that name missing userspace, and the
//! summary in the broker's order (`docs/BROWSER-DESIGN.md` §15.5).
//!
//! Nothing here runs a process or opens a device. Every argv comes from the
//! fixed templates below; nothing from a request reaches it.

use serde::{Deserialize, Serialize};

use super::{
    detect::Inventory,
    distro::{classify as classify_os, Family},
    needs::{LegacyInstall, Need, NeedId},
};

/// `systemd-run`, called by absolute path.
pub const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
/// The encoder tool, called by absolute path.
pub const GST_LAUNCH: &str = "/usr/bin/gst-launch-1.0";
/// A test unit's runtime limit, in seconds.
pub const TEST_RUNTIME_SECS: u64 = 15;
/// RAST's own inspect units (`rast hardware nvml | v4l2`).
pub const INSPECT_RUNTIME_SECS: u64 = 10;
/// A successful encode writes at least this much.
pub const MIN_ENCODE_BYTES: u64 = 1024;
/// How much stdout is kept (and searched for the sequence header).
pub const HEAD_CAP: usize = 64 * 1024;
/// How much stderr is kept (the tail).
pub const STDERR_CAP: usize = 64 * 1024;
/// The longest `error` text.
pub const ERROR_CAP: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    Vaapi,
    Nvenc,
    V4l2,
    Software,
}

impl Api {
    pub fn as_str(self) -> &'static str {
        match self {
            Api::Vaapi => "vaapi",
            Api::Nvenc => "nvenc",
            Api::V4l2 => "v4l2",
            Api::Software => "software",
        }
    }

    /// The broker's order (§11): NVENC, VA-API, V4L2 M2M, software.
    fn broker_rank(self) -> u8 {
        match self {
            Api::Nvenc => 0,
            Api::Vaapi => 1,
            Api::V4l2 => 2,
            Api::Software => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Encode,
    Decode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    MissingElement,
    Failed,
    NoOutput,
    Timeout,
    NoDevice,
    DriverMismatch,
    Skipped,
}

/// The supplementary group a unit's account needs for its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Render,
    Video,
}

/// One test: a device, a codec and the elements to try, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Test {
    pub api: Api,
    /// The node, or `cpu`.
    pub device: String,
    pub pci_address: Option<String>,
    /// The kernel driver of the GPU (for hints).
    pub driver: Option<String>,
    pub codec: Codec,
    pub direction: Direction,
    /// GStreamer elements with their properties, e.g.
    /// `x264enc tune=zerolatency speed-preset=ultrafast`. The next one is
    /// tried only when GStreamer lacks the one before.
    pub elements: Vec<&'static str>,
    /// Nodes bound into the unit.
    pub nodes: Vec<String>,
    pub group: Option<Group>,
    /// The software encoder that feeds a decode test.
    pub feeder: Option<&'static str>,
    /// A test that is not run: the verdict is known beforehand.
    pub preset: Option<(Failure, String)>,
}

impl Test {
    /// Key of one element attempt: `<api> <device> <element>`.
    pub fn key(&self, element: &str) -> String {
        format!(
            "{} {} {}",
            self.api.as_str(),
            self.device,
            element_name(element)
        )
    }
}

/// The element's name: its first token.
pub fn element_name(element: &str) -> &str {
    element.split_whitespace().next().unwrap_or(element)
}

const X264: &str = "x264enc tune=zerolatency speed-preset=ultrafast";

fn elements(api: Api, codec: Codec, direction: Direction) -> &'static [&'static str] {
    use {Api::*, Codec::*, Direction::*};
    match (api, codec, direction) {
        (Vaapi, H264, Encode) => &["vah264enc", "vah264lpenc"],
        (Vaapi, Hevc, Encode) => &["vah265enc", "vah265lpenc"],
        (Vaapi, Av1, Encode) => &["vaav1enc", "vaav1lpenc"],
        (Vaapi, H264, Decode) => &["vah264dec"],
        (Nvenc, H264, Encode) => &["nvh264enc", "nvcudah264enc"],
        (Nvenc, Hevc, Encode) => &["nvh265enc", "nvcudah265enc"],
        (Nvenc, Av1, Encode) => &["nvav1enc", "nvcudaav1enc"],
        (Nvenc, H264, Decode) => &["nvh264dec"],
        (V4l2, H264, Encode) => &["v4l2h264enc"],
        (V4l2, Hevc, Encode) => &["v4l2h265enc"],
        (V4l2, H264, Decode) => &["v4l2h264dec"],
        (Software, H264, Encode) => &[X264, "openh264enc"],
        (Software, H264, Decode) => &["avdec_h264", "openh264dec"],
        _ => &[],
    }
}

fn has_plugin(inv: &Inventory, file: &str) -> bool {
    inv.userspace
        .iter()
        .any(|f| f.path.rsplit('/').next() == Some(file))
}

/// The four tests of a GPU node, in the plan's order.
#[allow(clippy::too_many_arguments)]
fn gpu_tests(
    api: Api,
    device: &str,
    pci: &str,
    driver: Option<&str>,
    nodes: &[String],
    group: Option<Group>,
    feeder: &'static str,
    preset: Option<&(Failure, String)>,
) -> Vec<Test> {
    [
        (Codec::H264, Direction::Encode),
        (Codec::Hevc, Direction::Encode),
        (Codec::Av1, Direction::Encode),
        (Codec::H264, Direction::Decode),
    ]
    .into_iter()
    .map(|(codec, direction)| Test {
        api,
        device: device.to_string(),
        pci_address: Some(pci.to_string()),
        driver: driver.map(str::to_string),
        codec,
        direction,
        elements: elements(api, codec, direction).to_vec(),
        nodes: nodes.to_vec(),
        group,
        feeder: (direction == Direction::Decode).then_some(feeder),
        preset: preset.cloned(),
    })
    .collect()
}

/// The tests for an inventory, in the plan's order: VA-API, NVENC, V4L2
/// M2M, software. V4L2 tests need the nodes' `m2m`, `encodes` and
/// `decodes` (filled from the V4L2 unit's answer).
pub fn plan(inv: &Inventory) -> Vec<Test> {
    let feeder = if has_plugin(inv, "libgstx264.so") || !has_plugin(inv, "libgstopenh264.so") {
        X264
    } else {
        "openh264enc"
    };
    let mut vaapi = Vec::new();
    let mut nvenc = Vec::new();
    for gpu in &inv.gpus {
        let driver = gpu.driver.as_deref();
        if driver == Some("nvidia") {
            if gpu.nvidia.as_ref().is_some_and(|n| n.mismatch) {
                let node = gpu.render_node.clone().unwrap_or_default();
                let problem = gpu.problem.clone().unwrap_or_default();
                nvenc.extend(gpu_tests(
                    Api::Nvenc,
                    &node,
                    &gpu.pci_address,
                    driver,
                    &[],
                    None,
                    feeder,
                    Some(&(Failure::DriverMismatch, problem)),
                ));
                continue;
            }
            if !gpu.available {
                continue;
            }
            let Some(render) = gpu.render_node.clone() else {
                continue;
            };
            let minor = gpu.nvidia.as_ref().and_then(|n| n.device_minor);
            let (nodes, preset) = match minor {
                Some(minor) => (
                    vec![
                        render.clone(),
                        "/dev/nvidiactl".to_string(),
                        format!("/dev/nvidia{minor}"),
                        "/dev/nvidia-uvm".to_string(),
                    ],
                    None,
                ),
                None => (
                    vec![render.clone()],
                    Some((
                        Failure::NoDevice,
                        "the NVIDIA device minor is unknown".to_string(),
                    )),
                ),
            };
            nvenc.extend(gpu_tests(
                Api::Nvenc,
                &render,
                &gpu.pci_address,
                driver,
                &nodes,
                Some(Group::Render),
                feeder,
                preset.as_ref(),
            ));
        } else if gpu.available {
            let Some(render) = gpu.render_node.clone() else {
                continue;
            };
            vaapi.extend(gpu_tests(
                Api::Vaapi,
                &render,
                &gpu.pci_address,
                driver,
                std::slice::from_ref(&render),
                Some(Group::Render),
                feeder,
                None,
            ));
        }
    }

    let mut v4l2 = Vec::new();
    for node in inv.v4l2.iter().filter(|n| !n.camera && n.m2m == Some(true)) {
        let offers = |list: &Option<Vec<String>>, fourcc: &str| {
            list.as_ref().is_some_and(|l| l.iter().any(|f| f == fourcc))
        };
        let mut push = |codec, direction| {
            v4l2.push(Test {
                api: Api::V4l2,
                device: node.node.clone(),
                pci_address: None,
                driver: node.driver.clone(),
                codec,
                direction,
                elements: elements(Api::V4l2, codec, direction).to_vec(),
                nodes: vec![node.node.clone()],
                group: Some(Group::Video),
                feeder: (direction == Direction::Decode).then_some(feeder),
                preset: None,
            });
        };
        if offers(&node.encodes, "H264") {
            push(Codec::H264, Direction::Encode);
        }
        if offers(&node.encodes, "HEVC") {
            push(Codec::Hevc, Direction::Encode);
        }
        if offers(&node.decodes, "H264") {
            push(Codec::H264, Direction::Decode);
        }
    }

    let software = [Direction::Encode, Direction::Decode].map(|direction| Test {
        api: Api::Software,
        device: "cpu".to_string(),
        pci_address: None,
        driver: None,
        codec: Codec::H264,
        direction,
        elements: elements(Api::Software, Codec::H264, direction).to_vec(),
        nodes: Vec::new(),
        group: None,
        feeder: (direction == Direction::Decode).then_some(feeder),
        preset: None,
    });

    let mut out = vaapi;
    out.extend(nvenc);
    out.extend(v4l2);
    out.extend(software);
    out
}

/// What a skip list names a test's device by: the GPU's PCI address or the
/// V4L2 node's name (`video11`). The CPU has none: its tests always run.
fn skip_key(test: &Test) -> Option<&str> {
    match test.api {
        Api::Software => None,
        Api::V4l2 => test.device.strip_prefix("/dev/"),
        _ => test.pci_address.as_deref(),
    }
}

/// [`plan`] without the tests of the devices in `skip` (PCI addresses and
/// V4L2 node names); an entry that matches no device changes nothing. The
/// list only removes tests: no entry adds one or changes an argv.
pub fn plan_skipping(inv: &Inventory, skip: &[String]) -> Vec<Test> {
    let mut tests = plan(inv);
    if !skip.is_empty() {
        tests.retain(|t| !skip_key(t).is_some_and(|key| skip.iter().any(|s| s == key)));
    }
    tests
}

/// Whether `result` is a row of the device `key` names (a PCI address or a
/// V4L2 node name): what a Rescan keeps for a device in use.
pub fn result_is_of(result: &VideoResult, key: &str) -> bool {
    match result.api {
        Api::Software => false,
        Api::V4l2 => result.device.strip_prefix("/dev/") == Some(key),
        _ => result.pci_address.as_deref() == Some(key),
    }
}

/// Puts the earlier rows of the devices in `skip` into `rows` (marked
/// `kept`), after dropping any row of theirs `rows` holds: a Rescan leaves
/// devices in use alone and shows what the last probe found for them.
pub fn keep_earlier(rows: &mut Vec<VideoResult>, earlier: &[VideoResult], skip: &[String]) {
    if skip.is_empty() {
        return;
    }
    rows.retain(|r| !skip.iter().any(|key| result_is_of(r, key)));
    for row in earlier {
        if skip.iter().any(|key| result_is_of(row, key)) {
            let mut kept = row.clone();
            kept.kept = true;
            rows.push(kept);
        }
    }
}

// ------------------------------------------------------------- argv

/// `/dev/dri/renderD128`, `/dev/video11`, `/dev/nvidia0`, `/dev/nvidiactl`,
/// `/dev/nvidia-uvm`; nothing else is bound into a unit.
pub fn valid_node(path: &str) -> bool {
    let digits = |s: &str, min: usize, max: usize| {
        (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    };
    if let Some(n) = path.strip_prefix("/dev/dri/renderD") {
        return digits(n, 3, 3);
    }
    if let Some(n) = path.strip_prefix("/dev/video") {
        return digits(n, 1, 3);
    }
    if let Some(n) = path.strip_prefix("/dev/nvidia") {
        return n == "ctl" || n == "-uvm" || digits(n, 1, 2);
    }
    false
}

/// A unit's name: `rast-hwprobe-<scan>-<nn>`.
pub(crate) fn valid_unit_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("rast-hwprobe-") else {
        return false;
    };
    let Some((scan, nn)) = rest.split_once('-') else {
        return false;
    };
    !scan.is_empty()
        && scan.len() <= 16
        && scan.bytes().all(|b| b.is_ascii_alphanumeric())
        && nn.len() == 2
        && nn.bytes().all(|b| b.is_ascii_digit())
}

/// One transient unit to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    /// What the unit answers for: `version`, `nvml`, `v4l2` or
    /// `<api> <device> <element>`.
    pub key: String,
    /// RAST's own binary (`nvml`, `v4l2`): shorter limits.
    pub inspect: bool,
    pub nodes: Vec<String>,
    pub group: Option<Group>,
    /// The command after `--`; the first token is an absolute path.
    pub command: Vec<String>,
    /// RAST's own NVIDIA library folder, for NVENC test units only: becomes
    /// the unit's `LD_LIBRARY_PATH` (nothing else ever sets it). The probe
    /// walks the folder first (`docs/BROWSER-DESIGN.md` §17.18.7).
    pub library_dir: Option<String>,
}

/// The `gst-launch-1.0` arguments for one element of a test.
pub fn pipeline_args(test: &Test, element: &str) -> Vec<String> {
    let mut args: Vec<String> = [
        "-q",
        "videotestsrc",
        "num-buffers=30",
        "!",
        "video/x-raw,width=1280,height=720,framerate=30/1",
        "!",
        "videoconvert",
        "!",
    ]
    .map(str::to_string)
    .to_vec();
    if test.direction == Direction::Encode {
        // `pattern=smpte` follows the source's `num-buffers`.
        args.insert(3, "pattern=smpte".to_string());
        let (parse, caps) = match test.codec {
            Codec::H264 => ("h264parse", "video/x-h264,stream-format=byte-stream"),
            Codec::Hevc => ("h265parse", "video/x-h265,stream-format=byte-stream"),
            Codec::Av1 => ("av1parse", "video/x-av1,stream-format=obu-stream"),
        };
        args.extend(element.split_whitespace().map(str::to_string));
        for token in ["!", parse, "!", caps, "!", "fdsink", "fd=1"] {
            args.push(token.to_string());
        }
    } else {
        args.extend(
            test.feeder
                .unwrap_or(X264)
                .split_whitespace()
                .map(str::to_string),
        );
        for token in ["!", "h264parse", "!"] {
            args.push(token.to_string());
        }
        args.extend(element.split_whitespace().map(str::to_string));
        for token in ["!", "fakesink"] {
            args.push(token.to_string());
        }
    }
    args
}

/// The unit that runs one element of a test.
pub fn test_unit(name: String, test: &Test, element: &str) -> Unit {
    let mut command = vec![GST_LAUNCH.to_string()];
    command.extend(pipeline_args(test, element));
    Unit {
        name,
        key: test.key(element),
        inspect: false,
        nodes: test.nodes.clone(),
        group: test.group,
        command,
        library_dir: None,
    }
}

/// The first unit of a probe: `gst-launch-1.0 --version`.
pub fn version_unit(name: String) -> Unit {
    Unit {
        name,
        key: "version".to_string(),
        inspect: false,
        nodes: Vec::new(),
        group: None,
        command: vec![GST_LAUNCH.to_string(), "--version".to_string()],
        library_dir: None,
    }
}

/// The full argv (starting with `/usr/bin/systemd-run`) from the fixed
/// template of §15.5. Refuses a name or node that does not match the
/// fixed patterns, and a command that does not start with an absolute path.
pub fn unit_argv(unit: &Unit) -> Result<Vec<String>, &'static str> {
    if !valid_unit_name(&unit.name) {
        return Err("unit name");
    }
    if !unit.nodes.iter().all(|n| valid_node(n)) {
        return Err("device node");
    }
    if !unit.command.first().is_some_and(|c| c.starts_with('/')) {
        return Err("command path");
    }
    if let Some(dir) = &unit.library_dir {
        // Only a test encode loads libraries by name; RAST's own units do not.
        if unit.inspect || !super::nvidia_dir::valid_library_dir(dir) {
            return Err("library folder");
        }
    }
    let (runtime, memory, tasks) = if unit.inspect {
        (INSPECT_RUNTIME_SECS, "256M", 32)
    } else {
        (TEST_RUNTIME_SECS, "512M", 128)
    };
    let mut argv: Vec<String> = vec![
        SYSTEMD_RUN.to_string(),
        "--quiet".to_string(),
        "--wait".to_string(),
        "--pipe".to_string(),
        "--collect".to_string(),
        format!("--unit={}", unit.name),
        "--description=RAST hardware test".to_string(),
    ];
    let mut property = |p: String| {
        argv.push("-p".to_string());
        argv.push(p);
    };
    for p in [
        "DynamicUser=yes",
        "PrivateNetwork=yes",
        "IPAddressDeny=any",
        "RestrictAddressFamilies=AF_UNIX",
        "PrivateDevices=yes",
    ] {
        property(p.to_string());
    }
    for node in &unit.nodes {
        property(format!("BindPaths={node}"));
        property(format!("DeviceAllow={node} rw"));
    }
    match unit.group {
        Some(Group::Render) => property("SupplementaryGroups=render".to_string()),
        Some(Group::Video) => property("SupplementaryGroups=video".to_string()),
        None => {}
    }
    for p in [
        "CapabilityBoundingSet=",
        "ProtectHome=yes",
        "ProtectKernelTunables=yes",
        "ProtectKernelModules=yes",
        "ProtectKernelLogs=yes",
        "ProtectControlGroups=yes",
        "ProtectClock=yes",
        "ProtectHostname=yes",
        "ProtectProc=invisible",
        "RestrictNamespaces=yes",
        "RestrictRealtime=yes",
        "LockPersonality=yes",
        "SystemCallArchitectures=native",
        "LimitCORE=0",
        "UMask=0077",
    ] {
        property(p.to_string());
    }
    property(format!("MemoryMax={memory}"));
    property(format!("TasksMax={tasks}"));
    property("CPUWeight=20".to_string());
    property(format!("RuntimeMaxSec={runtime}"));
    property("TimeoutStopSec=2".to_string());
    for env in [
        "GST_REGISTRY=/tmp/gst-registry.bin",
        "GST_PLUGIN_PATH_1_0=",
        "GST_PLUGIN_PATH=",
        "HOME=/tmp",
        "XDG_CACHE_HOME=/tmp",
        "LANG=C.UTF-8",
    ] {
        argv.push(format!("--setenv={env}"));
    }
    if let Some(dir) = &unit.library_dir {
        argv.push(format!("--setenv=LD_LIBRARY_PATH={dir}"));
    }
    argv.push("--".to_string());
    argv.extend(unit.command.iter().cloned());
    Ok(argv)
}

// ---------------------------------------------------------- outcomes

/// What a unit produced. Stdout is counted to its end with the first
/// 64 KiB kept; of stderr the last 64 KiB are kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitOutput {
    /// `None`: killed by a signal or never started.
    pub exit: Option<i32>,
    pub bytes: u64,
    pub head: Vec<u8>,
    pub stderr_tail: Vec<u8>,
    pub ms: u64,
    pub timed_out: bool,
}

/// Whether the start of an encoder's output holds the stream's sequence
/// header: H.264 NAL type 7, HEVC NAL type 33, AV1 OBU type 1.
pub fn has_sequence_header(codec: Codec, data: &[u8]) -> bool {
    let data = &data[..data.len().min(HEAD_CAP)];
    match codec {
        Codec::H264 | Codec::Hevc => {
            let mut i = 0;
            while i + 3 < data.len() {
                if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                    let b = data[i + 3];
                    let hit = match codec {
                        Codec::H264 => b & 0x1f == 7,
                        _ => (b >> 1) & 0x3f == 33,
                    };
                    if hit {
                        return true;
                    }
                    i += 3;
                } else {
                    i += 1;
                }
            }
            false
        }
        Codec::Av1 => {
            // Low-overhead OBUs: header byte, optional extension byte, a
            // leb128 size, then the payload.
            let mut i = 0;
            while i < data.len() {
                let header = data[i];
                if header & 0x80 != 0 {
                    return false;
                }
                if (header >> 3) & 0x0f == 1 {
                    return true;
                }
                if header & 0x02 == 0 {
                    return false; // no size field: the next OBU cannot be found
                }
                i += 1 + usize::from(header & 0x04 != 0);
                let mut size = 0usize;
                let mut shift = 0;
                loop {
                    let Some(&b) = data.get(i) else {
                        return false;
                    };
                    i += 1;
                    size |= usize::from(b & 0x7f) << shift;
                    shift += 7;
                    if b & 0x80 == 0 {
                        break;
                    }
                    if shift > 28 {
                        return false;
                    }
                }
                i = match i.checked_add(size) {
                    Some(next) => next,
                    None => return false,
                };
            }
            false
        }
    }
}

/// The last non-empty line of stderr, without control characters and cut
/// to 240 characters.
pub fn last_line(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .map(|l| l.chars().filter(|c| !c.is_control()).collect::<String>())
        .find(|l| !l.trim().is_empty())?;
    let line = line.trim();
    Some(line.chars().take(ERROR_CAP).collect())
}

/// The element named by `no element "X"` in stderr.
fn missing_element(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let rest = text.split("no element \"").nth(1)?;
    let name = rest.split('"').next()?;
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    ok.then(|| name.to_string())
}

/// The verdict of one element attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Confirmed,
    /// GStreamer lacks this element (it may be another than the one tried).
    Missing(String),
    Failed(String),
    NoOutput,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub element: String,
    pub verdict: Verdict,
    pub ms: u64,
    pub bytes: u64,
}

/// Classifies one unit's output. `exit` 0 with, for an encode, at least
/// 1 KiB and a sequence header is confirmed; a decode needs exit 0.
pub fn classify(test: &Test, element: &str, out: &UnitOutput) -> Attempt {
    let name = element_name(element).to_string();
    let verdict = if out.timed_out {
        Verdict::Timeout
    } else if out.exit == Some(0) {
        let confirmed = test.direction == Direction::Decode
            || (out.bytes >= MIN_ENCODE_BYTES && has_sequence_header(test.codec, &out.head));
        if confirmed {
            Verdict::Confirmed
        } else {
            Verdict::NoOutput
        }
    } else if let Some(missing) = missing_element(&out.stderr_tail) {
        Verdict::Missing(missing)
    } else {
        Verdict::Failed(
            last_line(&out.stderr_tail).unwrap_or_else(|| match out.exit {
                Some(code) => format!("exit status {code}"),
                None => "stopped by a signal".to_string(),
            }),
        )
    };
    Attempt {
        element: name,
        verdict,
        ms: out.ms,
        bytes: out.bytes,
    }
}

/// Whether the next element of the test is worth a try: GStreamer lacked
/// exactly the element that was tried.
pub fn try_next(attempt: &Attempt) -> bool {
    matches!(&attempt.verdict, Verdict::Missing(m) if *m == attempt.element)
}

/// One row of the `video` list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoResult {
    pub device: String,
    pub pci_address: Option<String>,
    pub api: Api,
    pub codec: Codec,
    pub direction: Direction,
    pub element: Option<String>,
    pub confirmed: bool,
    pub failure: Option<Failure>,
    pub error: Option<String>,
    pub hint: Option<String>,
    /// What the row needs, set where `hint` names it; RAST turns it into a
    /// package for the distribution it reads (`docs/BROWSER-DESIGN.md`
    /// §17.18.3). Absent in rows stored before needs existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need: Option<Need>,
    /// The package §17.17's build named: read from rows stored before needs
    /// existed (see [`VideoResult::need_of`]), never written by new rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install: Option<LegacyInstall>,
    pub ms: Option<u64>,
    pub bytes: Option<u64>,
    /// The device was in use during the last Rescan: this row is from an
    /// earlier probe.
    #[serde(default, skip_serializing_if = "is_false")]
    pub kept: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl VideoResult {
    /// The row's need: its own, else the one §17.17's package maps to.
    pub fn need_of(&self) -> Option<Need> {
        self.need.clone().or_else(|| {
            self.install.as_ref().and_then(|legacy| {
                super::needs::legacy_need(legacy, self.api, self.error.as_deref())
            })
        })
    }
}

fn base_result(test: &Test) -> VideoResult {
    VideoResult {
        device: test.device.clone(),
        pci_address: test.pci_address.clone(),
        api: test.api,
        codec: test.codec,
        direction: test.direction,
        element: None,
        confirmed: false,
        failure: None,
        error: None,
        hint: None,
        need: None,
        install: None,
        ms: None,
        bytes: None,
        kept: false,
    }
}

/// A test that is not run (`no-device`, `driver-mismatch`, `skipped`).
pub fn not_run(test: &Test, failure: Failure, error: &str) -> VideoResult {
    let mut result = base_result(test);
    result.failure = Some(failure);
    result.error = Some(error.chars().take(ERROR_CAP).collect());
    if failure == Failure::DriverMismatch {
        result.hint = Some(error.to_string());
    }
    result
}

/// What a hint says and the need it names.
type Hint = (String, Need);

/// The hint and the need for `id`.
fn need_hint(id: NeedId) -> Hint {
    let need = Need::new(id);
    (need.hint(), need)
}

/// Whether a userspace file sits at exactly `path` (`/usr/lib64/dri/…`).
fn has_path(inv: &Inventory, path: &str) -> bool {
    inv.userspace.iter().any(|f| f.path == path)
}

/// Whether the system is a dnf one (Fedora, the RHEL family).
fn on_dnf(inv: &Inventory) -> bool {
    classify_os(&inv.os).is_some_and(|(family, _)| family == Family::Dnf)
}

/// Fedora's own Mesa leaves out the H.264 and HEVC VA-API codecs and its
/// Intel media driver the non-free encoder kernels; RPM Fusion's builds
/// (`dri-freeworld`, `dri-nonfree`) carry them. True when `driver` is there
/// only as the distribution's build in `usr/lib64/dri`.
fn only_the_distribution_build(inv: &Inventory, driver: &str, full_folder: &str) -> bool {
    has_path(inv, &format!("/usr/lib64/dri/{driver}"))
        && !has_path(inv, &format!("/usr/lib64/{full_folder}/{driver}"))
}

/// The hint for a missing element, from the userspace files RAST read, and
/// the need it names. A missing element whose plugin and driver files are
/// present gets neither: the driver offers no such encoder on that device.
fn hint(test: &Test, missing: &str, inv: &Inventory) -> Option<Hint> {
    if matches!(missing, "h264parse" | "h265parse" | "av1parse") {
        return Some(need_hint(NeedId::GstParsers));
    }
    match test.api {
        Api::Vaapi => {
            if !has_plugin(inv, "libgstva.so") {
                return Some(need_hint(NeedId::GstVa));
            }
            let driver = test.driver.as_deref();
            let intel = matches!(driver, Some("i915" | "xe"));
            let amd = matches!(driver, Some("amdgpu" | "radeon"));
            if intel && !has_plugin(inv, "iHD_drv_video.so") {
                return Some(need_hint(NeedId::IntelVaDriver));
            }
            if amd && !has_plugin(inv, "radeonsi_drv_video.so") {
                return Some(need_hint(NeedId::AmdVaDriver));
            }
            // On a dnf system the distribution's own driver build has no
            // such encoder: the full build is the fix, not "unsupported".
            if on_dnf(inv) {
                let h26x = matches!(test.codec, Codec::H264 | Codec::Hevc);
                if intel
                    && test.direction == Direction::Encode
                    && only_the_distribution_build(inv, "iHD_drv_video.so", "dri-nonfree")
                {
                    return Some(need_hint(NeedId::IntelVaDriver));
                }
                if amd
                    && h26x
                    && only_the_distribution_build(inv, "radeonsi_drv_video.so", "dri-freeworld")
                {
                    return Some(need_hint(NeedId::AmdVaDriver));
                }
            }
            None
        }
        Api::Nvenc => {
            if !has_plugin(inv, "libgstnvcodec.so") {
                return Some(need_hint(NeedId::GstNvcodec));
            }
            let nvidia = inv
                .gpus
                .iter()
                .find(|g| Some(g.pci_address.as_str()) == test.pci_address.as_deref())
                .and_then(|g| g.nvidia.as_ref())?;
            let version = nvidia.kernel_module.as_deref()?;
            let (id, missing_library) = if test.direction == Direction::Encode {
                (NeedId::NvidiaEncode, !nvidia.has_encode())
            } else {
                (NeedId::NvidiaDecode, !nvidia.has_decode())
            };
            let need = Need::nvidia(id, version).filter(|_| missing_library)?;
            Some((need.hint(), need))
        }
        Api::V4l2 => {
            (!has_plugin(inv, "libgstvideo4linux2.so")).then(|| need_hint(NeedId::GstV4l2))
        }
        Api::Software => {
            if test.direction == Direction::Decode
                && missing == element_name(test.feeder.unwrap_or(X264))
            {
                return Some(need_hint(NeedId::H264Encoder));
            }
            Some(need_hint(if test.direction == Direction::Encode {
                NeedId::H264Encoder
            } else {
                NeedId::H264Decoder
            }))
        }
    }
}

/// The row for a test, from its attempts (the last one decides).
pub fn conclude(test: &Test, attempts: &[Attempt], inv: &Inventory) -> VideoResult {
    let mut result = base_result(test);
    result.ms = Some(attempts.iter().map(|a| a.ms).sum());
    let Some(last) = attempts.last() else {
        result.failure = Some(Failure::Skipped);
        return result;
    };
    match &last.verdict {
        Verdict::Confirmed => {
            result.confirmed = true;
            result.element = Some(last.element.clone());
            if test.direction == Direction::Encode {
                result.bytes = Some(last.bytes);
            }
        }
        Verdict::Missing(missing) => {
            result.failure = Some(Failure::MissingElement);
            if *missing == last.element {
                let names: Vec<&str> = test.elements.iter().map(|e| element_name(e)).collect();
                let tail = if test.api == Api::Vaapi {
                    " for this device"
                } else {
                    ""
                };
                result.error = Some(format!("GStreamer has no {}{tail}", names.join(" or ")));
            } else {
                result.error = Some(format!("GStreamer has no {missing}"));
            }
            if let Some((text, need)) = hint(test, missing, inv) {
                result.hint = Some(text);
                result.need = Some(need);
            }
        }
        Verdict::Failed(line) => {
            result.failure = Some(Failure::Failed);
            result.error = Some(line.clone());
        }
        Verdict::NoOutput => {
            result.failure = Some(Failure::NoOutput);
            result.error = Some(if test.direction == Direction::Encode {
                "the encoder wrote no stream header".to_string()
            } else {
                "the decoder wrote nothing".to_string()
            });
        }
        Verdict::Timeout => {
            result.failure = Some(Failure::Timeout);
            result.error = Some(format!("no answer within {TEST_RUNTIME_SECS} s"));
        }
    }
    result
}

// ----------------------------------------------------------- summary

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct H264Encoder {
    pub api: Api,
    pub device: String,
    pub element: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub h264_encoders: Vec<H264Encoder>,
}

/// The confirmed H.264 encoders in the broker's order: NVENC, VA-API,
/// V4L2 M2M, software. Within one API the plan's order stays.
pub fn summary(video: &[VideoResult]) -> Summary {
    let mut found: Vec<&VideoResult> = video
        .iter()
        .filter(|v| v.confirmed && v.codec == Codec::H264 && v.direction == Direction::Encode)
        .collect();
    found.sort_by_key(|v| v.api.broker_rank());
    Summary {
        h264_encoders: found
            .into_iter()
            .filter_map(|v| {
                Some(H264Encoder {
                    api: v.api,
                    device: v.device.clone(),
                    element: v.element.clone()?,
                })
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::hardware::{
        detect::Inventory,
        inspect::{merge_v4l2, V4l2Answer},
        tests::{case_dir, copy_root, fixture_root},
        Memory,
    };

    /// The inventory of a fixture, with the V4L2 answer from `probe.json`.
    pub(crate) fn inventory_with_probe(case: &str, root: &Path) -> Inventory {
        let mut inv = Inventory::read(root, Memory::default());
        let probe: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(case_dir(case).join("probe.json")).unwrap(),
        )
        .unwrap();
        if !probe["v4l2"].is_null() {
            let answer: V4l2Answer = serde_json::from_value(probe["v4l2"].clone()).unwrap();
            merge_v4l2(&mut inv.v4l2, &answer.nodes);
        }
        inv
    }

    fn keys(tests: &[Test]) -> Vec<String> {
        tests
            .iter()
            .map(|t| {
                format!(
                    "{} {} {:?} {:?}",
                    t.api.as_str(),
                    t.device,
                    t.codec,
                    t.direction
                )
            })
            .collect()
    }

    #[test]
    fn plan_for_each_fixture() {
        let expect: [(&str, usize); 5] = [
            ("no-gpu", 2),
            ("intel-igpu", 6),
            ("amd", 10),
            ("nvidia", 10),
            ("rpi-v4l2", 4),
        ];
        for (case, count) in expect {
            let tests = plan(&inventory_with_probe(case, &fixture_root(case)));
            assert_eq!(tests.len(), count, "{case}: {:?}", keys(&tests));
            // Software comes last.
            assert!(tests[tests.len() - 2..]
                .iter()
                .all(|t| t.api == Api::Software && t.device == "cpu"));
        }

        let no_gpu = plan(&inventory_with_probe("no-gpu", &fixture_root("no-gpu")));
        assert_eq!(no_gpu[0].direction, Direction::Encode);
        assert_eq!(no_gpu[1].direction, Direction::Decode);

        let nvidia = plan(&inventory_with_probe("nvidia", &fixture_root("nvidia")));
        let vaapi: Vec<&Test> = nvidia.iter().filter(|t| t.api == Api::Vaapi).collect();
        assert_eq!(vaapi.len(), 4);
        assert!(vaapi.iter().all(|t| t.device == "/dev/dri/renderD128"));
        let nvenc: Vec<&Test> = nvidia.iter().filter(|t| t.api == Api::Nvenc).collect();
        assert_eq!(nvenc.len(), 4);
        assert_eq!(
            nvenc[0].nodes,
            [
                "/dev/dri/renderD129",
                "/dev/nvidiactl",
                "/dev/nvidia0",
                "/dev/nvidia-uvm"
            ]
        );
        assert_eq!(nvenc[0].pci_address.as_deref(), Some("0000:01:00.0"));
        assert_eq!(nvenc[2].elements, ["nvav1enc", "nvcudaav1enc"]);
        assert_eq!(nvenc[3].elements, ["nvh264dec"]);

        let amd = plan(&inventory_with_probe("amd", &fixture_root("amd")));
        let devices: Vec<&str> = amd
            .iter()
            .filter(|t| t.api == Api::Vaapi)
            .map(|t| t.device.as_str())
            .collect();
        assert_eq!(
            devices
                .iter()
                .filter(|d| **d == "/dev/dri/renderD128")
                .count(),
            4
        );
        assert_eq!(
            devices
                .iter()
                .filter(|d| **d == "/dev/dri/renderD129")
                .count(),
            4
        );

        let pi = plan(&inventory_with_probe("rpi-v4l2", &fixture_root("rpi-v4l2")));
        // Nodes in number order: decode on video10, encode on video11.
        assert_eq!(pi[0].device, "/dev/video10");
        assert_eq!(
            (pi[0].codec, pi[0].direction),
            (Codec::H264, Direction::Decode)
        );
        assert_eq!(pi[1].device, "/dev/video11");
        assert_eq!(
            (pi[1].codec, pi[1].direction),
            (Codec::H264, Direction::Encode)
        );
        assert!(pi.iter().all(|t| t.device != "/dev/video0"));

        // A version mismatch is a known verdict and runs nothing.
        let (_dir, root) = copy_root("nvidia");
        std::fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let inv = Inventory::read(&root, Memory::default());
        let tests = plan(&inv);
        let mismatch: Vec<&Test> = tests.iter().filter(|t| t.api == Api::Nvenc).collect();
        assert_eq!(mismatch.len(), 4);
        assert!(mismatch.iter().all(
            |t| matches!(&t.preset, Some((Failure::DriverMismatch, m)) if m.contains("595.99.02"))
        ));
    }

    fn encode_test(api: Api, codec: Codec, element: &'static str) -> Test {
        Test {
            api,
            device: "/dev/dri/renderD128".to_string(),
            pci_address: None,
            driver: None,
            codec,
            direction: Direction::Encode,
            elements: vec![element],
            nodes: vec!["/dev/dri/renderD128".to_string()],
            group: Some(Group::Render),
            feeder: None,
            preset: None,
        }
    }

    #[test]
    fn the_library_folder_reaches_nvenc_units_only() {
        let dir = "/var/lib/rast/hardware/nvidia/595.112.07";
        let inv = Inventory::read(&fixture_root("nvidia"), Memory::default());
        let test = plan(&inv)
            .into_iter()
            .find(|t| t.api == Api::Nvenc && t.preset.is_none())
            .expect("an NVENC test");
        let mut nvenc = test_unit("rast-hwprobe-1-04".into(), &test, test.elements[0]);
        // Without a folder nothing sets the variable.
        let plain = unit_argv(&nvenc).unwrap();
        assert!(!plain.iter().any(|a| a.contains("LD_LIBRARY_PATH")));
        // With one, the variable comes after the fixed environment.
        nvenc.library_dir = Some(dir.to_string());
        let argv = unit_argv(&nvenc).unwrap();
        let at = argv
            .iter()
            .position(|a| a == &format!("--setenv=LD_LIBRARY_PATH={dir}"))
            .expect("LD_LIBRARY_PATH");
        assert!(argv[at - 1].starts_with("--setenv=LANG"));
        assert_eq!(argv[at + 1], "--");
        assert_eq!(
            argv.iter()
                .filter(|a| a.contains("LD_LIBRARY_PATH"))
                .count(),
            1
        );
        // The rest of the argv is the same.
        let mut without = argv.clone();
        without.remove(at);
        assert_eq!(without, plain);
        // Only the plain shape of RAST's folder is accepted, never on RAST's
        // own units.
        for bad in [
            "/usr/lib/x86_64-linux-gnu",
            "/var/lib/rast/hardware/nvidia/595.1:/tmp",
            "/var/lib/rast/hardware/nvidia/../595.1",
            "var/lib/rast/hardware/nvidia/595.1",
            "",
        ] {
            nvenc.library_dir = Some(bad.to_string());
            assert!(unit_argv(&nvenc).is_err(), "{bad}");
        }
        let mut inspect = version_unit("rast-hwprobe-1-01".into());
        inspect.inspect = true;
        inspect.library_dir = Some(dir.to_string());
        assert!(unit_argv(&inspect).is_err());
    }

    #[test]
    fn unit_argv_is_fixed() {
        let test = encode_test(Api::Vaapi, Codec::H264, "vah264enc");
        let unit = test_unit("rast-hwprobe-1796471980-02".to_string(), &test, "vah264enc");
        let argv = unit_argv(&unit).unwrap();
        let expect: Vec<&str> = "/usr/bin/systemd-run --quiet --wait --pipe --collect \
            --unit=rast-hwprobe-1796471980-02 --description=RAST<SP>hardware<SP>test \
            -p DynamicUser=yes -p PrivateNetwork=yes -p IPAddressDeny=any \
            -p RestrictAddressFamilies=AF_UNIX -p PrivateDevices=yes \
            -p BindPaths=/dev/dri/renderD128 -p DeviceAllow=/dev/dri/renderD128<SP>rw \
            -p SupplementaryGroups=render -p CapabilityBoundingSet= -p ProtectHome=yes \
            -p ProtectKernelTunables=yes -p ProtectKernelModules=yes -p ProtectKernelLogs=yes \
            -p ProtectControlGroups=yes -p ProtectClock=yes -p ProtectHostname=yes \
            -p ProtectProc=invisible -p RestrictNamespaces=yes -p RestrictRealtime=yes \
            -p LockPersonality=yes -p SystemCallArchitectures=native -p LimitCORE=0 \
            -p UMask=0077 -p MemoryMax=512M -p TasksMax=128 -p CPUWeight=20 \
            -p RuntimeMaxSec=15 -p TimeoutStopSec=2 \
            --setenv=GST_REGISTRY=/tmp/gst-registry.bin --setenv=GST_PLUGIN_PATH_1_0= \
            --setenv=GST_PLUGIN_PATH= --setenv=HOME=/tmp --setenv=XDG_CACHE_HOME=/tmp \
            --setenv=LANG=C.UTF-8 -- /usr/bin/gst-launch-1.0 -q videotestsrc num-buffers=30 \
            pattern=smpte ! video/x-raw,width=1280,height=720,framerate=30/1 ! videoconvert ! \
            vah264enc ! h264parse ! video/x-h264,stream-format=byte-stream ! fdsink fd=1"
            .split_whitespace()
            .collect();
        let expect: Vec<String> = expect.iter().map(|s| s.replace("<SP>", " ")).collect();
        assert_eq!(argv, expect);

        // The same pipeline for HEVC and AV1 changes only parser and caps.
        let hevc = pipeline_args(
            &encode_test(Api::Vaapi, Codec::Hevc, "vah265enc"),
            "vah265enc",
        );
        assert!(hevc.contains(&"h265parse".to_string()));
        assert!(hevc.contains(&"video/x-h265,stream-format=byte-stream".to_string()));
        let av1 = pipeline_args(&encode_test(Api::Vaapi, Codec::Av1, "vaav1enc"), "vaav1enc");
        assert!(av1.contains(&"av1parse".to_string()));
        assert!(av1.contains(&"video/x-av1,stream-format=obu-stream".to_string()));

        // Software encoder properties are separate tokens.
        let mut soft = encode_test(Api::Software, Codec::H264, X264);
        soft.nodes.clear();
        soft.group = None;
        let args = pipeline_args(&soft, X264);
        let at = args.iter().position(|a| a == "x264enc").unwrap();
        assert_eq!(
            &args[at..at + 3],
            ["x264enc", "tune=zerolatency", "speed-preset=ultrafast"]
        );
        let argv = unit_argv(&test_unit("rast-hwprobe-1-01".into(), &soft, X264)).unwrap();
        assert!(!argv
            .iter()
            .any(|a| a.starts_with("BindPaths") || a.contains("SupplementaryGroups")));

        // The decode pipeline feeds the decoder from the software encoder.
        let mut dec = soft.clone();
        dec.direction = Direction::Decode;
        dec.feeder = Some("openh264enc");
        let args = pipeline_args(&dec, "avdec_h264");
        assert_eq!(
            args.join(" "),
            "-q videotestsrc num-buffers=30 ! video/x-raw,width=1280,height=720,framerate=30/1 ! \
             videoconvert ! openh264enc ! h264parse ! avdec_h264 ! fakesink"
        );

        // Inspect units run RAST's own binary with shorter limits.
        let inspect = Unit {
            name: "rast-hwprobe-1-03".into(),
            key: "nvml".into(),
            inspect: true,
            nodes: vec!["/dev/nvidiactl".into(), "/dev/nvidia0".into()],
            group: None,
            command: vec![
                "/usr/local/bin/rast".into(),
                "hardware".into(),
                "nvml".into(),
            ],
            library_dir: None,
        };
        let argv = unit_argv(&inspect).unwrap();
        for p in [
            "RuntimeMaxSec=10",
            "MemoryMax=256M",
            "TasksMax=32",
            "DeviceAllow=/dev/nvidiactl rw",
        ] {
            assert!(argv.contains(&p.to_string()), "{p}");
        }

        // Names, nodes and commands outside the templates are refused.
        for bad in [
            "rast-hwprobe-x",
            "rast-hwprobe-1-1",
            "other-1-01",
            "rast-hwprobe-1-01 x",
        ] {
            let mut u = inspect.clone();
            u.name = bad.to_string();
            assert!(unit_argv(&u).is_err(), "{bad}");
        }
        for bad in [
            "/dev/sda",
            "/dev/dri/renderD12",
            "/dev/dri/../sda",
            "/dev/video1234",
            "/dev/nvidia123",
            "/dev/nvidia0 rw",
            "/etc/passwd",
        ] {
            let mut u = inspect.clone();
            u.nodes = vec![bad.to_string()];
            assert!(unit_argv(&u).is_err(), "{bad}");
        }
        let mut u = inspect.clone();
        u.command = vec!["rast".into()];
        assert!(unit_argv(&u).is_err());
    }

    #[test]
    fn output_check_finds_sequence_headers() {
        let h264 = [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce];
        assert!(has_sequence_header(Codec::H264, &h264));
        // A picture NAL (type 5) first, no SPS.
        assert!(!has_sequence_header(
            Codec::H264,
            &[0, 0, 1, 0x65, 0x88, 0x84]
        ));
        // Three-byte start codes count too.
        assert!(has_sequence_header(Codec::H264, &[9, 0, 0, 1, 0x27, 1]));
        // HEVC VPS (32), SPS (33).
        assert!(!has_sequence_header(Codec::Hevc, &[0, 0, 0, 1, 0x40, 0x01]));
        assert!(has_sequence_header(
            Codec::Hevc,
            &[0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01]
        ));
        // An H.264 SPS is no HEVC SPS: 0x67 >> 1 & 0x3f = 51.
        assert!(!has_sequence_header(Codec::Hevc, &h264));
        // AV1: temporal delimiter (0x12 0x00), then the sequence header (0x0a).
        assert!(has_sequence_header(
            Codec::Av1,
            &[0x12, 0x00, 0x0a, 0x02, 0xaa, 0xbb]
        ));
        assert!(has_sequence_header(Codec::Av1, &[0x0a, 0x00]));
        // A frame OBU (type 6) with a size and no sequence header.
        assert!(!has_sequence_header(
            Codec::Av1,
            &[0x12, 0x00, 0x32, 0x01, 0x00]
        ));
        // The forbidden bit set.
        assert!(!has_sequence_header(Codec::Av1, &[0x8a, 0x00]));
        // The header sits beyond the first 64 KiB: not found.
        let mut late = vec![0xffu8; HEAD_CAP];
        late.extend([0, 0, 0, 1, 0x67]);
        assert!(!has_sequence_header(Codec::H264, &late));
    }

    fn out(exit: Option<i32>, bytes: u64, head: &[u8], stderr: &str) -> UnitOutput {
        UnitOutput {
            exit,
            bytes,
            head: head.to_vec(),
            stderr_tail: stderr.as_bytes().to_vec(),
            ms: 500,
            timed_out: false,
        }
    }

    #[test]
    fn failures_are_classified() {
        let enc = encode_test(Api::Vaapi, Codec::H264, "vah264enc");
        let header = [0, 0, 0, 1, 0x67, 1, 2];

        let ok = classify(&enc, "vah264enc", &out(Some(0), 5000, &header, ""));
        assert_eq!(ok.verdict, Verdict::Confirmed);
        let small = classify(&enc, "vah264enc", &out(Some(0), 100, &header, ""));
        assert_eq!(small.verdict, Verdict::NoOutput);
        let headless = classify(
            &enc,
            "vah264enc",
            &out(Some(0), 5000, &[0, 0, 0, 1, 0x65], ""),
        );
        assert_eq!(headless.verdict, Verdict::NoOutput);

        let missing = classify(
            &enc,
            "vah264enc",
            &out(
                Some(1),
                0,
                b"",
                "WARNING: erroneous pipeline: no element \"vah264enc\"\n",
            ),
        );
        assert_eq!(missing.verdict, Verdict::Missing("vah264enc".into()));
        assert!(try_next(&missing));
        let parser = classify(
            &enc,
            "vah264enc",
            &out(Some(1), 0, b"", "no element \"h265parse\""),
        );
        assert_eq!(parser.verdict, Verdict::Missing("h265parse".into()));
        assert!(!try_next(&parser));

        let failed = classify(
            &enc,
            "vah264enc",
            &out(Some(1), 0, b"", "boom\x1b[31m red\n\n"),
        );
        assert_eq!(failed.verdict, Verdict::Failed("boom[31m red".into()));
        let silent = classify(&enc, "vah264enc", &out(Some(2), 0, b"", ""));
        assert_eq!(silent.verdict, Verdict::Failed("exit status 2".into()));
        let killed = classify(&enc, "vah264enc", &out(None, 0, b"", ""));
        assert_eq!(
            killed.verdict,
            Verdict::Failed("stopped by a signal".into())
        );
        let mut late = out(None, 0, b"", "");
        late.timed_out = true;
        assert_eq!(classify(&enc, "vah264enc", &late).verdict, Verdict::Timeout);

        // A decode needs exit 0 only.
        let mut dec = enc.clone();
        dec.direction = Direction::Decode;
        assert_eq!(
            classify(&dec, "vah264dec", &out(Some(0), 0, b"", "")).verdict,
            Verdict::Confirmed
        );

        // The error is the last line, cut to 240 characters.
        let long = format!("first\n{}\n", "x".repeat(500));
        assert_eq!(
            last_line(long.as_bytes()).unwrap().chars().count(),
            ERROR_CAP
        );
        assert_eq!(last_line(b"\n \n"), None);

        // Rows.
        let inv = Inventory::read(&fixture_root("intel-igpu"), Memory::default());
        let row = conclude(&enc, &[ok], &inv);
        assert!(row.confirmed && row.failure.is_none());
        assert_eq!(row.element.as_deref(), Some("vah264enc"));
        assert_eq!(row.bytes, Some(5000));
        let two = [
            classify(
                &enc,
                "vaav1enc",
                &out(Some(1), 0, b"", "no element \"vaav1enc\""),
            ),
            classify(
                &enc,
                "vaav1lpenc",
                &out(Some(1), 0, b"", "no element \"vaav1lpenc\""),
            ),
        ];
        let mut av1 = enc.clone();
        av1.elements = vec!["vaav1enc", "vaav1lpenc"];
        let row = conclude(&av1, &two, &inv);
        assert_eq!(row.failure, Some(Failure::MissingElement));
        assert_eq!(
            row.error.as_deref(),
            Some("GStreamer has no vaav1enc or vaav1lpenc for this device")
        );
        assert_eq!(row.ms, Some(1000));
        assert_eq!(
            conclude(&enc, &[failed], &inv).failure,
            Some(Failure::Failed)
        );
        assert_eq!(
            conclude(&enc, &[small], &inv).failure,
            Some(Failure::NoOutput)
        );
        assert_eq!(
            conclude(&enc, &[classify(&enc, "vah264enc", &late)], &inv).failure,
            Some(Failure::Timeout)
        );
        let skipped = not_run(&enc, Failure::Skipped, "probe budget spent");
        assert_eq!(skipped.failure, Some(Failure::Skipped));
        assert_eq!(skipped.ms, None);
        assert_eq!(
            serde_json::to_value(&skipped).unwrap()["failure"],
            "skipped"
        );
        assert_eq!(
            serde_json::to_value(Failure::MissingElement).unwrap(),
            "missing-element"
        );
    }

    fn missing_row(inv: &Inventory, case_api: Api, nth: usize) -> VideoResult {
        let tests = plan(inv);
        let test = tests.iter().filter(|t| t.api == case_api).nth(nth).unwrap();
        let attempts: Vec<Attempt> = test
            .elements
            .iter()
            .map(|e| {
                classify(
                    test,
                    e,
                    &out(
                        Some(1),
                        0,
                        b"",
                        &format!("no element \"{}\"", element_name(e)),
                    ),
                )
            })
            .collect();
        conclude(test, &attempts, inv)
    }

    fn need_id(row: &VideoResult) -> Option<NeedId> {
        row.need.as_ref().map(|n| n.id)
    }

    #[test]
    fn hints_name_needs() {
        let inv = Inventory::read(&fixture_root("nvidia"), Memory::default());

        // Plugins and drivers are present: the GPU offers no AV1 encoder.
        let av1 = missing_row(&inv, Api::Vaapi, 2);
        assert_eq!(av1.failure, Some(Failure::MissingElement));
        assert_eq!(av1.hint, None);
        assert_eq!(av1.need, None);

        // NVENC and NVDEC: the libraries at the loaded driver's version.
        let enc = missing_row(&inv, Api::Nvenc, 0);
        assert_eq!(
            enc.error.as_deref(),
            Some("GStreamer has no nvh264enc or nvcudah264enc")
        );
        let hint = enc.hint.clone().unwrap();
        assert!(
            hint.contains("NVIDIA video encoding library at 595.112.07"),
            "{hint}"
        );
        assert_eq!(enc.need, Need::nvidia(NeedId::NvidiaEncode, "595.112.07"));
        // New rows write the need only.
        assert_eq!(enc.install, None);
        let dec = missing_row(&inv, Api::Nvenc, 3);
        assert!(dec
            .hint
            .clone()
            .unwrap()
            .contains("NVIDIA video decoding library at 595.112.07"));
        assert_eq!(dec.need, Need::nvidia(NeedId::NvidiaDecode, "595.112.07"));

        // With the encode library present there is no encode hint.
        let (_dir, root) = copy_root("nvidia");
        let lib = root.join("usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1");
        std::os::unix::fs::symlink("libnvidia-encode.so.595.112.07", lib).unwrap();
        let with_lib = Inventory::read(&root, Memory::default());
        assert_eq!(missing_row(&with_lib, Api::Nvenc, 0).hint, None);
        assert_eq!(missing_row(&with_lib, Api::Nvenc, 0).need, None);

        // Missing plugin files.
        let (_dir, root) = copy_root("nvidia");
        for file in [
            "usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstva.so",
            "usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstnvcodec.so",
        ] {
            std::fs::remove_file(root.join(file)).unwrap();
        }
        let bare = Inventory::read(&root, Memory::default());
        for (api, nth, id) in [
            (Api::Vaapi, 0, NeedId::GstVa),
            (Api::Nvenc, 0, NeedId::GstNvcodec),
        ] {
            let row = missing_row(&bare, api, nth);
            assert!(row.hint.clone().unwrap().contains(id.label()));
            assert_eq!(need_id(&row), Some(id));
        }

        // VA drivers by kernel driver.
        std::fs::remove_file(root.join("usr/lib/x86_64-linux-gnu/dri/iHD_drv_video.so")).unwrap();
        std::fs::write(
            root.join("usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstva.so"),
            "",
        )
        .unwrap();
        let no_ihd = Inventory::read(&root, Memory::default());
        let row = missing_row(&no_ihd, Api::Vaapi, 0);
        assert!(row.hint.clone().unwrap().contains("Intel VA-API driver"));
        assert_eq!(need_id(&row), Some(NeedId::IntelVaDriver));

        let (_dir, amd_root) = copy_root("amd");
        std::fs::remove_file(amd_root.join("usr/lib/x86_64-linux-gnu/dri/radeonsi_drv_video.so"))
            .unwrap();
        let amd = Inventory::read(&amd_root, Memory::default());
        let row = missing_row(&amd, Api::Vaapi, 0);
        assert!(row.hint.clone().unwrap().contains("AMD VA-API driver"));
        assert_eq!(need_id(&row), Some(NeedId::AmdVaDriver));

        // V4L2.
        let pi = inventory_with_probe("rpi-v4l2", &fixture_root("rpi-v4l2"));
        assert_eq!(missing_row(&pi, Api::V4l2, 0).hint, None);
        assert_eq!(missing_row(&pi, Api::V4l2, 0).need, None);
        let (_dir, pi_root) = copy_root("rpi-v4l2");
        std::fs::remove_file(
            pi_root.join("usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstvideo4linux2.so"),
        )
        .unwrap();
        let mut pi = Inventory::read(&pi_root, Memory::default());
        pi.v4l2 = inventory_with_probe("rpi-v4l2", &fixture_root("rpi-v4l2")).v4l2;
        let row = missing_row(&pi, Api::V4l2, 0);
        assert!(row.hint.clone().unwrap().contains("GStreamer V4L2 plugin"));
        assert_eq!(need_id(&row), Some(NeedId::GstV4l2));

        // Software encode and decode, and the parsers.
        let soft_enc = missing_row(&inv, Api::Software, 0);
        assert!(soft_enc
            .hint
            .clone()
            .unwrap()
            .contains("Software H.264 encoder"));
        assert_eq!(need_id(&soft_enc), Some(NeedId::H264Encoder));
        let soft_dec = missing_row(&inv, Api::Software, 1);
        assert!(soft_dec
            .hint
            .clone()
            .unwrap()
            .contains("Software H.264 decoder"));
        assert_eq!(need_id(&soft_dec), Some(NeedId::H264Decoder));
        let tests = plan(&inv);
        let hevc = tests.iter().find(|t| t.codec == Codec::Hevc).unwrap();
        let row = conclude(
            hevc,
            &[classify(
                hevc,
                "vah265enc",
                &out(Some(1), 0, b"", "no element \"h265parse\""),
            )],
            &inv,
        );
        assert_eq!(row.error.as_deref(), Some("GStreamer has no h265parse"));
        assert!(row
            .hint
            .clone()
            .unwrap()
            .contains("GStreamer video parsers"));
        assert_eq!(need_id(&row), Some(NeedId::GstParsers));

        // A version mismatch names both versions and says to restart.
        let (_dir, root) = copy_root("nvidia");
        std::fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let inv = Inventory::read(&root, Memory::default());
        let test = plan(&inv)
            .into_iter()
            .find(|t| t.api == Api::Nvenc)
            .unwrap();
        let (failure, message) = test.preset.clone().unwrap();
        let row = not_run(&test, failure, &message);
        assert_eq!(row.failure, Some(Failure::DriverMismatch));
        // A restart fixes a mismatch: nothing to install.
        assert_eq!(row.need, None);
        let hint = row.hint.unwrap();
        assert!(
            hint.contains("Restart the server")
                && hint.contains("595.99.02")
                && hint.contains("595.112.07")
        );
    }

    #[test]
    fn builds_without_encoders_need_the_full_driver() {
        // Fedora with RPM Fusion's Mesa: its build has the H.264 encoder, so
        // a missing element means the GPU offers none.
        let full = Inventory::read(&fixture_root("fedora-amd"), Memory::default());
        assert_eq!(full.os.id.as_deref(), Some("fedora"));
        assert_eq!(missing_row(&full, Api::Vaapi, 0).need, None);

        // Only the distribution's own Mesa (`usr/lib64/dri`): the H.264 and
        // HEVC rows need the full driver; AV1 stays "not supported".
        let (_dir, root) = copy_root("fedora-amd");
        std::fs::remove_dir_all(root.join("usr/lib64/dri-freeworld")).unwrap();
        let own = Inventory::read(&root, Memory::default());
        for nth in [0, 1, 3] {
            let row = missing_row(&own, Api::Vaapi, nth);
            assert_eq!(need_id(&row), Some(NeedId::AmdVaDriver), "{nth}");
            assert!(row.hint.unwrap().contains("AMD VA-API driver"));
        }
        let av1 = missing_row(&own, Api::Vaapi, 2);
        assert_eq!((av1.hint, av1.need), (None, None));

        // The same files on a system that is not dnf-based: no such rule.
        std::fs::write(root.join("etc/os-release"), "ID=arch\n").unwrap();
        let other = Inventory::read(&root, Memory::default());
        assert_eq!(missing_row(&other, Api::Vaapi, 0).need, None);
        // A system without os-release (older fixtures) either.
        let none = Inventory::read(&fixture_root("amd"), Memory::default());
        assert_eq!(none.os, Default::default());
        assert_eq!(missing_row(&none, Api::Vaapi, 0).need, None);

        // Fedora's Intel media driver has no non-free encoder kernels:
        // encoders need RPM Fusion's, decoding does not.
        let (_dir, root) = copy_root("fedora-amd");
        std::fs::remove_dir_all(root.join("usr/lib64/dri-freeworld")).unwrap();
        std::fs::write(root.join("usr/lib64/dri/iHD_drv_video.so"), "").unwrap();
        let intel_inv = Inventory::read(&root, Memory::default());
        let intel_test = plan(&intel_inv)
            .into_iter()
            .find(|t| t.api == Api::Vaapi && t.direction == Direction::Encode)
            .unwrap();
        let mut intel_test = intel_test;
        intel_test.driver = Some("i915".to_string());
        let attempts = vec![classify(
            &intel_test,
            "vah264enc",
            &out(Some(1), 0, b"", "no element \"vah264enc\""),
        )];
        let row = conclude(&intel_test, &attempts, &intel_inv);
        assert_eq!(need_id(&row), Some(NeedId::IntelVaDriver));
        // RPM Fusion's own build present: nothing more to install.
        std::fs::create_dir_all(root.join("usr/lib64/dri-nonfree")).unwrap();
        std::fs::write(root.join("usr/lib64/dri-nonfree/iHD_drv_video.so"), "").unwrap();
        let full_intel = Inventory::read(&root, Memory::default());
        let row = conclude(&intel_test, &attempts, &full_intel);
        assert_eq!(row.need, None);
    }

    #[test]
    fn summary_follows_the_broker_order() {
        let row =
            |api, device: &str, codec, direction, confirmed, element: Option<&str>| VideoResult {
                device: device.to_string(),
                pci_address: None,
                api,
                codec,
                direction,
                element: element.map(str::to_string),
                confirmed,
                failure: None,
                error: None,
                hint: None,
                need: None,
                install: None,
                ms: None,
                bytes: None,
                kept: false,
            };
        let video = vec![
            row(
                Api::Vaapi,
                "/dev/dri/renderD128",
                Codec::H264,
                Direction::Encode,
                true,
                Some("vah264enc"),
            ),
            row(
                Api::Vaapi,
                "/dev/dri/renderD128",
                Codec::Hevc,
                Direction::Encode,
                true,
                Some("vah265enc"),
            ),
            row(
                Api::Nvenc,
                "/dev/dri/renderD129",
                Codec::H264,
                Direction::Encode,
                true,
                Some("nvh264enc"),
            ),
            row(
                Api::Nvenc,
                "/dev/dri/renderD129",
                Codec::H264,
                Direction::Decode,
                true,
                Some("nvh264dec"),
            ),
            row(
                Api::Software,
                "cpu",
                Codec::H264,
                Direction::Encode,
                true,
                Some("x264enc"),
            ),
            row(
                Api::V4l2,
                "/dev/video11",
                Codec::H264,
                Direction::Encode,
                true,
                Some("v4l2h264enc"),
            ),
            row(
                Api::V4l2,
                "/dev/video12",
                Codec::H264,
                Direction::Encode,
                false,
                None,
            ),
        ];
        let encoders = summary(&video);
        let got: Vec<(Api, &str)> = encoders
            .h264_encoders
            .iter()
            .map(|e| (e.api, e.element.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (Api::Nvenc, "nvh264enc"),
                (Api::Vaapi, "vah264enc"),
                (Api::V4l2, "v4l2h264enc"),
                (Api::Software, "x264enc")
            ]
        );
        assert!(summary(&[]).h264_encoders.is_empty());
        let json = serde_json::to_value(summary(&video[4..5])).unwrap();
        assert_eq!(json["h264Encoders"][0]["device"], "cpu");
    }

    #[test]
    fn earlier_rows_of_skipped_devices_are_kept() {
        let row = |api, device: &str, pci: Option<&str>, ms| VideoResult {
            device: device.to_string(),
            pci_address: pci.map(str::to_string),
            api,
            codec: Codec::H264,
            direction: Direction::Encode,
            element: Some("x".into()),
            confirmed: true,
            failure: None,
            error: None,
            hint: None,
            need: None,
            install: None,
            ms: Some(ms),
            bytes: None,
            kept: false,
        };
        let earlier = vec![
            row(Api::Vaapi, "/dev/dri/renderD128", Some("0000:00:02.0"), 1),
            row(Api::V4l2, "/dev/video11", None, 2),
            row(Api::Nvenc, "/dev/dri/renderD129", Some("0000:01:00.0"), 3),
            row(Api::Software, "cpu", None, 4),
        ];
        let mut rows = vec![
            row(Api::Nvenc, "/dev/dri/renderD129", Some("0000:01:00.0"), 30),
            row(Api::Software, "cpu", None, 40),
            // A row of a skipped device (a joined probe) gives way.
            row(Api::Vaapi, "/dev/dri/renderD128", Some("0000:00:02.0"), 10),
        ];
        let skip = ["0000:00:02.0".to_string(), "video11".to_string()];
        keep_earlier(&mut rows, &earlier, &skip);
        let summary: Vec<(Option<u64>, bool)> = rows.iter().map(|r| (r.ms, r.kept)).collect();
        assert_eq!(
            summary,
            vec![
                (Some(30), false),
                (Some(40), false),
                (Some(1), true),
                (Some(2), true)
            ]
        );
        // The CPU is never kept, and an empty list changes nothing.
        let mut same = rows.clone();
        keep_earlier(&mut same, &earlier, &[]);
        assert_eq!(same, rows);
        // The `kept` field is written only when set.
        assert!(serde_json::to_value(&rows[0])
            .unwrap()
            .get("kept")
            .is_none());
        assert_eq!(serde_json::to_value(&rows[2]).unwrap()["kept"], true);
    }
}
