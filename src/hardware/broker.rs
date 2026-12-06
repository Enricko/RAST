//! The hardware broker: picks the device that serves a video-encode lease
//! (see `docs/BROWSER-DESIGN.md` §17.6).
//!
//! Everything here is pure. A caller builds [`DeviceView`]s from the
//! inventory, the probe's confirmed encodes, the GPU sampler's cache, the
//! app's grants, the slot settings and the lease table, and [`choose`] picks
//! from them. Nothing here opens a device or reads a file.

use std::{cmp::Ordering, collections::BTreeMap, time::Duration};

use super::{
    detect::Inventory,
    grants::MAX_SLOTS,
    video::{element_name, Api, Codec, Direction, VideoResult},
};
use crate::monitor::gpu::{candidates, GpuView, State};

/// A GPU whose encoder is this busy (percent) counts as full.
pub const BUSY_PERCENT: f64 = 90.0;
/// The widest and tallest frame a lease can ask for.
pub const MAX_SIDE: u32 = 4096;
/// The smallest frame side.
pub const MIN_SIDE: u32 = 16;
/// The highest frame rate.
pub const MAX_FPS: u32 = 60;
/// A slot is one 1080p60 encode.
const SLOT_PIXELS_PER_SECOND: u64 = 1920 * 1080 * 60;
/// Default slots of a GPU (NVENC and VA-API) and of a V4L2 encoder.
pub const DEFAULT_GPU_SLOTS: u32 = 4;
pub const DEFAULT_V4L2_SLOTS: u32 = 1;

/// What a device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Gpu,
    V4l2,
    Cpu,
}

impl DeviceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Gpu => "gpu",
            DeviceKind::V4l2 => "v4l2",
            DeviceKind::Cpu => "cpu",
        }
    }
}

/// An encode the probe confirmed on a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoder {
    pub api: Api,
    pub codec: Codec,
    pub element: String,
}

/// One device as the broker sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceView {
    /// The administrator's key: a PCI address, `videoN` or `cpu`.
    pub key: String,
    /// The package-facing id: `gpuN`, `videoN` or `cpu`.
    pub id: String,
    pub kind: DeviceKind,
    pub vendor: Option<String>,
    pub label: String,
    /// An administrator allowed the requesting app to use it.
    pub granted: bool,
    /// A GPU with a render node and no driver mismatch; true for the others.
    pub available: bool,
    /// The sampler's state (GPUs only).
    pub state: Option<State>,
    pub encode: Vec<Encoder>,
    /// Slots the device takes (settings applied).
    pub slots: u32,
    /// Slots the leases hold now.
    pub used: u32,
    /// The sampler's encoder load and how old that reading is.
    pub encoder_percent: Option<f64>,
    pub sample_age: Option<Duration>,
}

/// What an app asks for, after the route checked the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// A software encoder is an acceptable answer.
    pub software: bool,
}

/// The device the broker picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub device_key: String,
    pub device_id: String,
    pub api: Api,
    pub codec: Codec,
    pub element: String,
    /// The slots the lease takes.
    pub slots: u32,
}

/// Why no device was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A size or rate outside the limits.
    BadRequest(&'static str),
    /// The app may use no device.
    NotGranted,
    /// None of the app's devices confirmed the codec (the CPU left out when
    /// software is not acceptable).
    NoEncoder,
    /// Every device that can encode it is full.
    Full,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::BadRequest(_) => "bad_request",
            Refusal::NotGranted => "not_granted",
            Refusal::NoEncoder => "no_encoder",
            Refusal::Full => "full",
        }
    }
}

/// The slots a lease costs: ⌈width × height × fps ÷ (1920 × 1080 × 60)⌉, at
/// least 1.
pub fn cost(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = u64::from(width) * u64::from(height) * u64::from(fps);
    let slots = pixels.div_ceil(SLOT_PIXELS_PER_SECOND).max(1);
    u32::try_from(slots).unwrap_or(u32::MAX)
}

/// Checks the size and rate: even sides of 16–4096 and 1–60 fps.
pub fn check_request(request: &Request) -> Result<(), Refusal> {
    for side in [request.width, request.height] {
        if !(MIN_SIDE..=MAX_SIDE).contains(&side) || side % 2 != 0 {
            return Err(Refusal::BadRequest("sizes are even, 16 to 4096"));
        }
    }
    if !(1..=MAX_FPS).contains(&request.fps) {
        return Err(Refusal::BadRequest("fps is 1 to 60"));
    }
    Ok(())
}

/// The slots of a device without a setting: 4 for a GPU, 1 for a V4L2
/// encoder, a quarter of the CPU's cores (at least 1) for software.
pub fn default_slots(kind: DeviceKind, cores: u32) -> u32 {
    match kind {
        DeviceKind::Gpu => DEFAULT_GPU_SLOTS,
        DeviceKind::V4l2 => DEFAULT_V4L2_SLOTS,
        DeviceKind::Cpu => (cores / 4).max(1),
    }
}

/// The slots in force: the administrator's number (0–32) or the default.
pub fn effective_slots(setting: Option<u32>, kind: DeviceKind, cores: u32) -> u32 {
    setting
        .map(|n| n.min(MAX_SLOTS))
        .unwrap_or_else(|| default_slots(kind, cores))
}

/// The broker's order of APIs (§11): NVENC, VA-API, V4L2 memory-to-memory,
/// software.
fn rank(api: Api) -> u8 {
    match api {
        Api::Nvenc => 0,
        Api::Vaapi => 1,
        Api::V4l2 => 2,
        Api::Software => 3,
    }
}

/// True when the sampler says the encoder is busy: a reading at most
/// `max_age` old at [`BUSY_PERCENT`] or more. A missing or older reading
/// counts as 0.
fn busy(device: &DeviceView, max_age: Duration) -> bool {
    live_load(device, max_age) >= BUSY_PERCENT
}

fn live_load(device: &DeviceView, max_age: Duration) -> f64 {
    if device.kind != DeviceKind::Gpu {
        return 0.0;
    }
    match (device.encoder_percent, device.sample_age) {
        (Some(percent), Some(age)) if age <= max_age && percent.is_finite() => percent,
        _ => 0.0,
    }
}

/// Orders `gpu2` before `gpu10`.
fn id_order(a: &str, b: &str) -> Ordering {
    (a.len(), a).cmp(&(b.len(), b))
}

/// Picks the device and encoder for a request among the views.
///
/// 1. Candidates: devices granted to the app that confirmed the codec; a GPU
///    must be available and not `unavailable` in the sampler; software
///    (the CPU) only when the request accepts it.
/// 2. Room: `used + cost <= slots`, and a GPU's encoder reading (at most
///    `max_sample_age` old) below 90 %.
/// 3. Order: API rank, then `used ÷ slots`, then awake or idle before
///    asleep, then the live encoder load, then the id.
pub fn choose(
    request: &Request,
    devices: &[DeviceView],
    max_sample_age: Duration,
) -> Result<Choice, Refusal> {
    check_request(request)?;
    let cost = cost(request.width, request.height, request.fps);
    if !devices.iter().any(|d| d.granted) {
        return Err(Refusal::NotGranted);
    }
    let mut candidates: Vec<(&DeviceView, &Encoder)> = Vec::new();
    for device in devices.iter().filter(|d| d.granted) {
        if !device.available || device.state == Some(State::Unavailable) {
            continue;
        }
        let best = device
            .encode
            .iter()
            .filter(|e| e.codec == request.codec)
            .filter(|e| request.software || e.api != Api::Software)
            .filter(|_| request.software || device.kind != DeviceKind::Cpu)
            .min_by_key(|e| rank(e.api));
        if let Some(encoder) = best {
            candidates.push((device, encoder));
        }
    }
    if candidates.is_empty() {
        return Err(Refusal::NoEncoder);
    }
    candidates.retain(|(device, _)| {
        device.used.saturating_add(cost) <= device.slots && !busy(device, max_sample_age)
    });
    let order = |a: &(&DeviceView, &Encoder), b: &(&DeviceView, &Encoder)| {
        let (da, ea) = a;
        let (db, eb) = b;
        let asleep = |d: &DeviceView| u8::from(d.state == Some(State::Asleep));
        rank(ea.api)
            .cmp(&rank(eb.api))
            // used/slots compared without division; slots are above 0 here.
            .then_with(|| {
                (u64::from(da.used) * u64::from(db.slots))
                    .cmp(&(u64::from(db.used) * u64::from(da.slots)))
            })
            .then_with(|| asleep(da).cmp(&asleep(db)))
            .then_with(|| live_load(da, max_sample_age).total_cmp(&live_load(db, max_sample_age)))
            .then_with(|| id_order(&da.id, &db.id))
    };
    let Some((device, encoder)) = candidates.into_iter().min_by(order) else {
        return Err(Refusal::Full);
    };
    Ok(Choice {
        device_key: device.key.clone(),
        device_id: device.id.clone(),
        api: encoder.api,
        codec: encoder.codec,
        element: encoder.element.clone(),
        slots: cost,
    })
}

/// What [`device_views`] reads beside the inventory.
pub struct ViewInputs<'a> {
    /// The probe's `video[]` rows.
    pub video: &'a [VideoResult],
    /// The GPU sampler's cache.
    pub gpus: &'a [GpuView],
    /// How old the sampler's cache is.
    pub sample_age: Option<Duration>,
    /// Device keys the app may use.
    pub granted: &'a [String],
    /// The slot settings per device key.
    pub slots: &'a BTreeMap<String, u32>,
    /// Slots the leases hold per device key.
    pub used: &'a BTreeMap<String, u32>,
}

/// Builds the views from the inventory: the GPUs Resource Monitor lists
/// (with its `gpuN` ids), V4L2 memory-to-memory nodes that confirmed an
/// encode, and the CPU.
pub fn device_views(inventory: &Inventory, inputs: &ViewInputs<'_>) -> Vec<DeviceView> {
    let cores = inventory.cpu.cores.max(1);
    let encodes = |matches: &dyn Fn(&VideoResult) -> bool| -> Vec<Encoder> {
        let mut found: Vec<Encoder> = inputs
            .video
            .iter()
            .filter(|r| r.confirmed && r.direction == Direction::Encode && matches(r))
            .filter_map(|r| {
                Some(Encoder {
                    api: r.api,
                    codec: r.codec,
                    element: element_name(r.element.as_deref()?).to_string(),
                })
            })
            .collect();
        found.sort_by(|a, b| {
            rank(a.api)
                .cmp(&rank(b.api))
                .then_with(|| a.element.cmp(&b.element))
        });
        found.dedup();
        found
    };
    let finish = |mut view: DeviceView| {
        view.granted = inputs.granted.contains(&view.key);
        view.slots = effective_slots(inputs.slots.get(&view.key).copied(), view.kind, cores);
        view.used = inputs.used.get(&view.key).copied().unwrap_or(0);
        view
    };
    let blank = |key: &str, id: &str, kind, vendor: Option<&str>, label: &str| DeviceView {
        key: key.to_string(),
        id: id.to_string(),
        kind,
        vendor: vendor.map(str::to_string),
        label: label.to_string(),
        granted: false,
        available: true,
        state: None,
        encode: Vec::new(),
        slots: 0,
        used: 0,
        encoder_percent: None,
        sample_age: None,
    };

    let mut views = Vec::new();
    for candidate in candidates(inventory) {
        let address = &candidate.gpu.pci_address;
        let sampled = inputs.gpus.iter().find(|g| &g.pci_address == address);
        let mut view = blank(
            address,
            &candidate.id,
            DeviceKind::Gpu,
            Some(candidate.vendor.as_str()),
            &sampled.map(|g| g.label.clone()).unwrap_or_else(|| {
                candidate
                    .gpu
                    .name
                    .clone()
                    .unwrap_or_else(|| format!("{} GPU", candidate.vendor.as_str()))
            }),
        );
        view.available = candidate.gpu.available
            && candidate.gpu.render_node.is_some()
            && !candidate.gpu.nvidia.as_ref().is_some_and(|n| n.mismatch);
        view.state = sampled.map(|g| g.state);
        view.encoder_percent = sampled.and_then(|g| g.encoder_percent);
        view.sample_age = inputs.sample_age;
        view.encode = encodes(&|r| r.pci_address.as_deref() == Some(address.as_str()));
        views.push(finish(view));
    }
    for node in inventory
        .v4l2
        .iter()
        .filter(|n| !n.camera && n.m2m == Some(true))
    {
        let name = node.node.rsplit('/').next().unwrap_or(&node.node);
        let mut view = blank(name, name, DeviceKind::V4l2, None, "Video encoder");
        view.encode = encodes(&|r| r.api == Api::V4l2 && r.device == node.node);
        views.push(finish(view));
    }
    let mut cpu = blank("cpu", "cpu", DeviceKind::Cpu, None, "CPU");
    cpu.encode = encodes(&|r| r.api == Api::Software && r.device == "cpu");
    views.push(finish(cpu));
    views
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::hardware::{
        inspect::{merge_v4l2, V4l2Answer},
        tests::{case_dir, fixture_root, CASES},
        Memory,
    };

    const AGE: Duration = Duration::from_secs(10);

    fn request(codec: Codec) -> Request {
        Request {
            codec,
            width: 1920,
            height: 1080,
            fps: 60,
            software: true,
        }
    }

    fn encoder(api: Api, codec: Codec, element: &str) -> Encoder {
        Encoder {
            api,
            codec,
            element: element.to_string(),
        }
    }

    fn gpu(n: usize, api: Api, element: &str) -> DeviceView {
        DeviceView {
            key: format!("0000:0{n}:00.0"),
            id: format!("gpu{n}"),
            kind: DeviceKind::Gpu,
            vendor: Some("intel".into()),
            label: "GPU".into(),
            granted: true,
            available: true,
            state: Some(State::Awake),
            encode: vec![encoder(api, Codec::H264, element)],
            slots: 4,
            used: 0,
            encoder_percent: None,
            sample_age: None,
        }
    }

    fn cpu(slots: u32) -> DeviceView {
        DeviceView {
            key: "cpu".into(),
            id: "cpu".into(),
            kind: DeviceKind::Cpu,
            vendor: None,
            label: "CPU".into(),
            granted: true,
            available: true,
            state: None,
            encode: vec![encoder(Api::Software, Codec::H264, "x264enc")],
            slots,
            used: 0,
            encoder_percent: None,
            sample_age: None,
        }
    }

    fn pick(request: &Request, devices: &[DeviceView]) -> Result<Choice, Refusal> {
        choose(request, devices, AGE)
    }

    #[test]
    fn only_confirmed_codecs_are_candidates() {
        let devices = [gpu(0, Api::Vaapi, "vah264enc"), cpu(1)];
        let picked = pick(&request(Codec::H264), &devices).unwrap();
        assert_eq!(picked.device_id, "gpu0");
        assert_eq!(picked.element, "vah264enc");
        assert_eq!(picked.codec, Codec::H264);
        // Nothing confirmed AV1 or HEVC.
        assert_eq!(
            pick(&request(Codec::Av1), &devices),
            Err(Refusal::NoEncoder)
        );
        assert_eq!(
            pick(&request(Codec::Hevc), &devices),
            Err(Refusal::NoEncoder)
        );
        // A device that is not granted is no candidate.
        let mut ungranted = devices.clone();
        ungranted[0].granted = false;
        assert_eq!(
            pick(&request(Codec::H264), &ungranted).unwrap().device_id,
            "cpu"
        );
    }

    #[test]
    fn rank_then_share_of_slots() {
        let mut vaapi = gpu(0, Api::Vaapi, "vah264enc");
        let nvenc = gpu(1, Api::Nvenc, "nvh264enc");
        // NVENC wins over VA-API although it is fuller.
        let mut fuller = nvenc.clone();
        fuller.used = 3;
        assert_eq!(
            pick(&request(Codec::H264), &[vaapi.clone(), fuller.clone()])
                .unwrap()
                .api,
            Api::Nvenc
        );
        // In one rank the lower share of slots wins, whatever the id.
        vaapi.used = 2;
        let mut other = gpu(1, Api::Vaapi, "vah264enc");
        other.used = 1;
        assert_eq!(
            pick(&request(Codec::H264), &[vaapi.clone(), other.clone()])
                .unwrap()
                .device_id,
            "gpu1"
        );
        // Shares compare by used / slots: 2 of 8 is less than 1 of 2.
        vaapi.slots = 8;
        other.slots = 2;
        assert_eq!(
            pick(&request(Codec::H264), &[other, vaapi])
                .unwrap()
                .device_id,
            "gpu0"
        );
        // A V4L2 encoder ranks under VA-API.
        let mut v4l2 = gpu(2, Api::V4l2, "v4l2h264enc");
        v4l2.kind = DeviceKind::V4l2;
        assert_eq!(
            pick(
                &request(Codec::H264),
                &[v4l2, gpu(0, Api::Vaapi, "vah264enc")]
            )
            .unwrap()
            .api,
            Api::Vaapi
        );
    }

    #[test]
    fn two_leases_share_one_device_then_the_next_one_takes_over() {
        let mut first = gpu(0, Api::Vaapi, "vah264enc");
        let second = gpu(1, Api::Vaapi, "vah264enc");
        // Two leases on one device: it takes them while slots remain.
        first.used = 1;
        let both = [first.clone(), second.clone()];
        // The emptier device is picked, so the second lease goes to gpu1.
        assert_eq!(
            pick(&request(Codec::H264), &both).unwrap().device_id,
            "gpu1"
        );
        // A device without room is skipped for the next one.
        first.used = 4;
        let mut second_used = second.clone();
        second_used.used = 3;
        assert_eq!(
            pick(&request(Codec::H264), &[first, second_used])
                .unwrap()
                .device_id,
            "gpu1"
        );
    }

    #[test]
    fn awake_before_asleep_within_a_rank() {
        let mut asleep = gpu(0, Api::Vaapi, "vah264enc");
        asleep.state = Some(State::Asleep);
        let awake = gpu(1, Api::Vaapi, "vah264enc");
        assert_eq!(
            pick(&request(Codec::H264), &[asleep.clone(), awake.clone()])
                .unwrap()
                .device_id,
            "gpu1"
        );
        // Idle counts as awake.
        let mut idle = awake.clone();
        idle.state = Some(State::Idle);
        assert_eq!(
            pick(&request(Codec::H264), &[asleep.clone(), idle])
                .unwrap()
                .device_id,
            "gpu1"
        );
        // The share of slots comes first: a sleeping GPU is woken only when
        // the awake one of that rank is fuller.
        let mut busy_awake = awake;
        busy_awake.used = 1;
        assert_eq!(
            pick(&request(Codec::H264), &[asleep.clone(), busy_awake])
                .unwrap()
                .device_id,
            "gpu0"
        );
        // Rank still comes before sleep.
        let mut nvenc = gpu(2, Api::Nvenc, "nvh264enc");
        nvenc.state = Some(State::Asleep);
        let picked = pick(
            &request(Codec::H264),
            &[gpu(1, Api::Vaapi, "vah264enc"), nvenc],
        );
        assert_eq!(picked.unwrap().api, Api::Nvenc);
        // Equal in everything: the lower load, then the id.
        let mut loaded = gpu(0, Api::Vaapi, "vah264enc");
        loaded.encoder_percent = Some(40.0);
        loaded.sample_age = Some(Duration::from_secs(1));
        let mut light = gpu(1, Api::Vaapi, "vah264enc");
        light.encoder_percent = Some(10.0);
        light.sample_age = Some(Duration::from_secs(1));
        assert_eq!(
            pick(&request(Codec::H264), &[loaded, light])
                .unwrap()
                .device_id,
            "gpu1"
        );
        let ids = [
            gpu(10, Api::Vaapi, "vah264enc"),
            gpu(2, Api::Vaapi, "vah264enc"),
        ];
        assert_eq!(pick(&request(Codec::H264), &ids).unwrap().device_id, "gpu2");
    }

    #[test]
    fn a_busy_encoder_counts_as_full() {
        let mut device = gpu(0, Api::Vaapi, "vah264enc");
        device.encoder_percent = Some(90.0);
        device.sample_age = Some(Duration::from_secs(5));
        let only = [device.clone()];
        assert_eq!(pick(&request(Codec::H264), &only), Err(Refusal::Full));
        // 89.9 % has room.
        device.encoder_percent = Some(89.9);
        assert!(pick(&request(Codec::H264), &[device.clone()]).is_ok());
        // A reading older than the limit counts as 0.
        device.encoder_percent = Some(99.0);
        device.sample_age = Some(AGE + Duration::from_secs(1));
        assert!(pick(&request(Codec::H264), &[device.clone()]).is_ok());
        device.sample_age = None;
        assert!(pick(&request(Codec::H264), &[device.clone()]).is_ok());
        // The fresh reading sends the lease to the next device.
        device.encoder_percent = Some(95.0);
        device.sample_age = Some(Duration::from_secs(1));
        let picked = pick(&request(Codec::H264), &[device, cpu(1)]).unwrap();
        assert_eq!(picked.api, Api::Software);
    }

    #[test]
    fn cost_follows_size_and_fps() {
        assert_eq!(cost(1920, 1080, 60), 1);
        assert_eq!(cost(1280, 720, 30), 1);
        assert_eq!(cost(16, 16, 1), 1);
        assert_eq!(cost(1920, 1080, 61), 2);
        assert_eq!(cost(2560, 1440, 60), 2);
        assert_eq!(cost(3840, 2160, 60), 4);
        assert_eq!(cost(4096, 4096, 60), 9);
        // The choice carries the cost.
        let big = Request {
            width: 3840,
            height: 2160,
            ..request(Codec::H264)
        };
        let mut device = gpu(0, Api::Vaapi, "vah264enc");
        assert_eq!(pick(&big, &[device.clone()]).unwrap().slots, 4);
        device.used = 1;
        assert_eq!(pick(&big, &[device]), Err(Refusal::Full));
    }

    #[test]
    fn requests_are_checked() {
        let device = [gpu(0, Api::Vaapi, "vah264enc")];
        for (w, h, fps) in [
            (1921, 1080, 30),
            (1920, 1081, 30),
            (8, 1080, 30),
            (1920, 8, 30),
            (4098, 1080, 30),
            (1920, 1080, 0),
            (1920, 1080, 61),
        ] {
            let bad = Request {
                width: w,
                height: h,
                fps,
                ..request(Codec::H264)
            };
            assert!(
                matches!(pick(&bad, &device), Err(Refusal::BadRequest(_))),
                "{w}x{h}@{fps}"
            );
        }
        let edge = Request {
            width: 16,
            height: 4096,
            fps: 1,
            ..request(Codec::H264)
        };
        assert!(pick(&edge, &device).is_ok());
    }

    #[test]
    fn full_devices_fall_back_to_software() {
        // The server of §17.6: gpu0 (4 slots) and the CPU (1 slot).
        let mut devices = vec![gpu(0, Api::Vaapi, "vah264enc"), cpu(1)];
        let mut used = Vec::new();
        for lease in 1..=6 {
            match pick(&request(Codec::H264), &devices) {
                Ok(choice) => {
                    let device = devices
                        .iter_mut()
                        .find(|d| d.key == choice.device_key)
                        .unwrap();
                    device.used += choice.slots;
                    used.push((lease, choice.api));
                }
                Err(refusal) => {
                    assert_eq!(lease, 6);
                    assert_eq!(refusal, Refusal::Full);
                }
            }
        }
        assert_eq!(
            used.iter().map(|(_, api)| *api).collect::<Vec<_>>(),
            vec![
                Api::Vaapi,
                Api::Vaapi,
                Api::Vaapi,
                Api::Vaapi,
                Api::Software
            ]
        );
    }

    #[test]
    fn software_only_when_asked_and_granted() {
        let mut devices = vec![cpu(2)];
        let wants = |software| Request {
            software,
            ..request(Codec::H264)
        };
        assert_eq!(pick(&wants(true), &devices).unwrap().api, Api::Software);
        // `software: false` leaves the CPU out.
        assert_eq!(pick(&wants(false), &devices), Err(Refusal::NoEncoder));
        // A full GPU with `software: false` is `full`, not `no_encoder`.
        let mut full = gpu(0, Api::Vaapi, "vah264enc");
        full.used = 4;
        devices.push(full);
        assert_eq!(pick(&wants(false), &devices), Err(Refusal::Full));
        assert_eq!(pick(&wants(true), &devices).unwrap().api, Api::Software);
        // Without a CPU grant the GPU's `full` stays `full` for software too.
        devices[0].granted = false;
        assert_eq!(pick(&wants(true), &devices), Err(Refusal::Full));
        // No grant at all.
        devices[1].granted = false;
        assert_eq!(pick(&wants(true), &devices), Err(Refusal::NotGranted));
        assert_eq!(pick(&wants(true), &[]), Err(Refusal::NotGranted));
    }

    #[test]
    fn unavailable_and_mismatched_gpus_are_skipped() {
        let mut mismatch = gpu(0, Api::Nvenc, "nvh264enc");
        mismatch.available = false;
        let mut lost = gpu(1, Api::Vaapi, "vah264enc");
        lost.state = Some(State::Unavailable);
        let ok = gpu(2, Api::Vaapi, "vah264enc");
        assert_eq!(
            pick(&request(Codec::H264), &[mismatch.clone(), lost.clone(), ok])
                .unwrap()
                .device_id,
            "gpu2"
        );
        // Skipped devices leave `no_encoder`, not `full`.
        assert_eq!(
            pick(&request(Codec::H264), &[mismatch, lost]),
            Err(Refusal::NoEncoder)
        );
        // Waiting (no reading yet) is usable.
        let mut waiting = gpu(0, Api::Vaapi, "vah264enc");
        waiting.state = Some(State::Waiting);
        assert!(pick(&request(Codec::H264), &[waiting]).is_ok());
    }

    #[test]
    fn refusals_say_full_or_no_encoder() {
        assert_eq!(Refusal::Full.code(), "full");
        assert_eq!(Refusal::NoEncoder.code(), "no_encoder");
        assert_eq!(Refusal::NotGranted.code(), "not_granted");
        assert_eq!(Refusal::BadRequest("x").code(), "bad_request");
        let mut full = gpu(0, Api::Vaapi, "vah264enc");
        full.used = 4;
        assert_eq!(
            pick(&request(Codec::H264), &[full.clone()]),
            Err(Refusal::Full)
        );
        // Zero slots lease nothing.
        let mut zero = gpu(0, Api::Vaapi, "vah264enc");
        zero.slots = 0;
        assert_eq!(pick(&request(Codec::H264), &[zero]), Err(Refusal::Full));
        assert_eq!(pick(&request(Codec::Av1), &[full]), Err(Refusal::NoEncoder));
    }

    #[test]
    fn default_slots_per_api_and_cores() {
        assert_eq!(default_slots(DeviceKind::Gpu, 6), 4);
        assert_eq!(default_slots(DeviceKind::V4l2, 6), 1);
        assert_eq!(default_slots(DeviceKind::Cpu, 1), 1);
        assert_eq!(default_slots(DeviceKind::Cpu, 3), 1);
        assert_eq!(default_slots(DeviceKind::Cpu, 6), 1);
        assert_eq!(default_slots(DeviceKind::Cpu, 8), 2);
        assert_eq!(default_slots(DeviceKind::Cpu, 33), 8);
        assert_eq!(effective_slots(None, DeviceKind::Cpu, 16), 4);
        assert_eq!(effective_slots(Some(0), DeviceKind::Gpu, 16), 0);
        assert_eq!(effective_slots(Some(7), DeviceKind::Gpu, 16), 7);
        assert_eq!(effective_slots(Some(99), DeviceKind::Gpu, 16), 32);
    }

    #[test]
    fn lowered_slots_keep_running_leases() {
        // Three leases run; the administrator lowers the slots to 1.
        let mut device = gpu(0, Api::Vaapi, "vah264enc");
        device.used = 3;
        device.slots = 1;
        // The views keep the running use; new leases wait for room.
        assert_eq!(
            pick(&request(Codec::H264), &[device.clone()]),
            Err(Refusal::Full)
        );
        device.used = 0;
        assert!(pick(&request(Codec::H264), &[device]).is_ok());
    }

    /// Reads the probe results a fixture's `probe.json` stands for: each
    /// `units` entry that exited 0 with output is a confirmed encode.
    fn fixture_video(case: &str, inventory: &Inventory) -> Vec<VideoResult> {
        let text = fs::read_to_string(case_dir(case).join("probe.json")).unwrap();
        let probe: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mut rows = Vec::new();
        for test in crate::hardware::video::plan(inventory) {
            if test.direction != Direction::Encode {
                continue;
            }
            for element in &test.elements {
                let name = element_name(element);
                let key = test.key(element);
                let Some(unit) = probe["units"].get(&key) else {
                    continue;
                };
                if unit["exit"].as_i64() != Some(0) || unit["header"].as_bool() != Some(true) {
                    continue;
                }
                rows.push(VideoResult {
                    device: test.device.clone(),
                    pci_address: test.pci_address.clone(),
                    api: test.api,
                    codec: test.codec,
                    direction: test.direction,
                    element: Some(name.to_string()),
                    confirmed: true,
                    failure: None,
                    error: None,
                    hint: None,
                    need: None,
                    install: None,
                    ms: None,
                    bytes: None,
                    kept: false,
                });
                break;
            }
        }
        rows
    }

    /// The fixture's inventory with the V4L2 answer of its `probe.json`.
    fn fixture_inventory(case: &str) -> Inventory {
        let mut inventory = Inventory::read(
            &fixture_root(case),
            Memory {
                total_bytes: 8 << 30,
                swap_total_bytes: 0,
            },
        );
        let text = fs::read_to_string(case_dir(case).join("probe.json")).unwrap();
        let probe: serde_json::Value = serde_json::from_str(&text).unwrap();
        if let Ok(answer) = serde_json::from_value::<V4l2Answer>(probe["v4l2"].clone()) {
            merge_v4l2(&mut inventory.v4l2, &answer.nodes);
        }
        inventory
    }

    fn views_for(case: &str) -> Vec<DeviceView> {
        let inventory = fixture_inventory(case);
        let video = fixture_video(case, &inventory);
        let granted = vec!["cpu".to_string()];
        let slots = BTreeMap::new();
        let used = BTreeMap::new();
        device_views(
            &inventory,
            &ViewInputs {
                video: &video,
                gpus: &[],
                sample_age: None,
                granted: &granted,
                slots: &slots,
                used: &used,
            },
        )
    }

    #[test]
    fn each_fixture_gives_its_devices() {
        for case in CASES {
            let views = views_for(case);
            let ids: Vec<&str> = views.iter().map(|v| v.id.as_str()).collect();
            // The CPU is always there, last, granted and encoding H.264.
            let cpu = views.last().unwrap();
            assert_eq!(cpu.id, "cpu", "{case}");
            assert!(cpu.granted && cpu.slots >= 1, "{case}");
            assert_eq!(
                cpu.encode,
                vec![encoder(Api::Software, Codec::H264, "x264enc")],
                "{case}"
            );
            // GPU ids run gpu0, gpu1, … in order.
            let gpus: Vec<&DeviceView> =
                views.iter().filter(|v| v.kind == DeviceKind::Gpu).collect();
            for (n, g) in gpus.iter().enumerate() {
                assert_eq!(g.id, format!("gpu{n}"), "{case}: {ids:?}");
                assert!(!g.granted, "{case}");
                assert_eq!(g.slots, 4, "{case}");
            }
            match case {
                "no-gpu" => assert_eq!(ids, ["cpu"]),
                "intel-igpu" | "intel-xe" | "amd" => {
                    assert!(!gpus.is_empty(), "{case}");
                    assert!(gpus[0].available, "{case}");
                    assert!(gpus[0].encode.iter().all(|e| e.api == Api::Vaapi), "{case}");
                    assert!(
                        gpus[0].encode.iter().any(|e| e.codec == Codec::H264),
                        "{case}"
                    );
                }
                "nvidia" => {
                    let nvidia: Vec<&&DeviceView> = gpus
                        .iter()
                        .filter(|g| g.vendor.as_deref() == Some("nvidia"))
                        .collect();
                    assert_eq!(nvidia.len(), 1);
                    assert!(nvidia[0].encode.iter().all(|e| e.api == Api::Nvenc));
                }
                "rpi-v4l2" => {
                    let nodes: Vec<&DeviceView> = views
                        .iter()
                        .filter(|v| v.kind == DeviceKind::V4l2)
                        .collect();
                    assert!(!nodes.is_empty());
                    for node in nodes {
                        assert!(node.id.starts_with("video"));
                        assert_eq!(node.key, node.id);
                        assert_eq!(node.slots, 1);
                        assert!(node.encode.iter().all(|e| e.api == Api::V4l2));
                    }
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn fixtures_lease_through_the_broker() {
        // Grants, slot settings and use reach the views by device key.
        let inventory = fixture_inventory("intel-igpu");
        let video = fixture_video("intel-igpu", &inventory);
        let address = inventory.gpus[0].pci_address.clone();
        let granted = vec![address.clone(), "cpu".to_string()];
        let slots = BTreeMap::from([(address.clone(), 1), ("cpu".to_string(), 0)]);
        let used = BTreeMap::from([(address.clone(), 1)]);
        let views = device_views(
            &inventory,
            &ViewInputs {
                video: &video,
                gpus: &[],
                sample_age: None,
                granted: &granted,
                slots: &slots,
                used: &used,
            },
        );
        assert_eq!(
            (views[0].slots, views[0].used, views[0].granted),
            (1, 1, true)
        );
        assert_eq!(views.last().unwrap().slots, 0);
        // The GPU is full and the CPU has no slots.
        assert_eq!(pick(&request(Codec::H264), &views), Err(Refusal::Full));
        let mut free = views.clone();
        free[0].used = 0;
        let picked = pick(&request(Codec::H264), &free).unwrap();
        assert_eq!(picked.device_key, address);
        assert_eq!(picked.api, Api::Vaapi);
    }
}
