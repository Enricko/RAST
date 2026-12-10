# RAST Browser design (internal)

RAST Browser runs Google Chrome or Chromium on the server, one per account,
and streams it into a RAST window as H.264 video; the window sends input
back. This document records phase 0 of the RAST Browser plan: the chosen
pipeline, the spike's measured numbers, the answers to the plan's open
decisions, and what phases 1–5 build on top. Update it when a decision
changes.

Status: phase 0, 2026-12-05. The spike is throwaway code on branch
`spike/browser-stream` (`spike/browser/`, never merged); its `PROTOCOL.md`
is the interface. Cells marked *pending* come from runs still to do.
Section 1 holds the decisions; the rest is the evidence and the contract
for later phases. Phase 1 (hardware detection) is planned in §15, phase 2
(live GPU metrics) in §16, phase 3 (hardware broker, host API 12, Control
Panel → Hardware) in §17. Phases 1 and 2 are built and deployed. Phase 3 is
built on branch `feat/hardware-broker` and reviewed: host API 12 carries
hardware leases and the WebSocket pass-through. Host API 13 carries the
session launcher, with §9's network rules in its first commit (phase 4).
Phase 4 (the RAST Browser MVP: host API 13, the helper's `session` area and
the `rast-browser` package) is planned in §18.

## 1. Decision summary

```
device: RAST window                      server
───────────────────                      ───────────────────────────────────────────────
tabs, address bar ── HTTPS / WSS ──────► rast.service: sign-in, CSRF, access checks
canvas ◄──────── W: H.264 frames ─────── │  /api/<prefix>/ → rast-browser server program
                                         │  (WebSocket pass-through, host API 12)
                                         │      │ sessions, signalling, CDP control
                                         │      ▼ root helper starts three units per session (host API 13)
<video> ◄─────── R: WebRTC (UDP) ─────── stream unit: host netns, leased encoder
input ─── data channel or WebSocket ───► │  XDamage-gated capture → H.264 → W or R
                                         │  XTest keys and mouse
                                         ▼  X socket (peer uid checked)
                                         browser unit: own netns + nftables, no devices
                                            RAST's own program: Xvfb + Chrome/Chromium deb
                                            sandbox on, CDP pipe relayed to the package only
                                         net unit: pasta, the browser unit's only way out
```

| Question | Decision |
| --- | --- |
| Where Chromium comes from | The Chrome or Chromium deb the administrator installs (`google-chrome-stable` or a Chromium deb), found on disk. Control Panel shows its version and warns when it falls behind. RAST ships no Chromium for now; a RAST-shipped runtime is a later, separate decision. The snap is rejected (§10). |
| Virtual display | Xvfb for the MVP with Chrome's software drawing, and the leased GPU used for encoding. In P0, software drawing + NVENC beat ANGLE on Vulkan in Xvfb on both GPUs (scroll p50 34–35 ms over four runs, against 84 ms drawing on the Intel GPU and 97 ms on the NVIDIA card, at about half the browser unit's CPU; §2.4, §12). GPU drawing comes back only with a zero-copy path (cage, dmabuf); cage stays the fallback. |
| Extensions | Off by managed policy. Administrators allow-list extensions per group. |
| Idle | Hidden window: capture and encode stop at once. No viewer for 30 min (administrator: 5 min–24 h): Chromium stops, profile and tabs are kept. |
| Session cap, this server | 4 running sessions, 1 per account, ≤ 10 tabs, 2 GB per browser. Other servers: §11. |
| Transport | Start on W (H.264 over WebSocket, decoded with WebCodecs). Try WebRTC in parallel (host + srflx + optional administrator TURN); switch when ICE connects with lower RTT and loss. This reverses the plan's ladder (§6). |
| Exposure through Cloudflare | A browser stream reachable from the internet sits behind RAST's sign-in (product) or Cloudflare Access (spike). A token in the URL alone is not enough. |
| RAST core scope | Phase 3 adds hardware leases and a WebSocket pass-through for packages (host API 12). Phase 4 adds the session launcher (host API 13), with the network rules of §9 in its first commit. Phases 1–2 probe devices through the root helper (§4, §12). |

| Measure | Plan target | Measured on the test server | Status |
| --- | --- | --- | --- |
| Added input-to-screen, GPU encoder, p95 | ≤ 50 ms, same network | P0 loopback, typing (S2), software drawing: W·NVENC fed the captured frames directly (no CPU colour conversion) p50 38 ms, p95 50 ms; W·VA-API 44 / 54–55 ms; W·NVENC with CPU conversion 56 / 67–68 ms. Earlier, Intel GPU drawing: W·VA-API 63, F·VA-API 71, R·NVENC 85, R·VA-API 103 | Met at the limit on loopback with NVENC fed directly (§2.4, tuning round); P1 decides |
| Added input-to-screen, CPU only, p95 | ≤ 80 ms | P0 loopback, typing, software drawing: W · x264 · 30 fps p50 45 ms, p95 60 ms; W · x264 · 60 fps with real IDRs p50 47 ms, p95 62 ms | Met (client CPU-bound; §2.4) |
| Same network (P1), GPU | ≤ 50 ms p95 | Home Wi-Fi, Tailscale direct, W·NVENC: typing 62 / 171 ms, scroll 46 / 137 ms at 40 fps, video 68 / 153 ms; the server's share in typing 17 ms | Missed at p95: Wi-Fi and the Mac add 46 / 163 ms in typing, with power saving on and the server on Wi-Fi (§2.5). Re-measure wired |
| Through Cloudflare (P3) | ≥ 2× B0's fps at ≤ ½ its bandwidth | W adaptive through the Tunnel: video 59 fps at 6.1 Mbit/s, scroll 48 fps at 6.6 Mbit/s; the old Browser through Cloudflare: ~12 fps at ~12.6 Mbit/s | Met for video; scroll gets 4× the fps at 52 % of the bandwidth |
| Scrolling at 1080p with latency (phase 0 done-when) | shown and measured | P0 loopback, S3: software drawing + W·NVENC p50 34–35 ms, p95 51–86 ms at 52–58 fps, 7.2–8.1 Mbit/s (four runs); GPU drawing + W·NVENC 84 / 101 ms at 44 fps (Intel), 97 / 130 ms at 47 fps (NVIDIA); W·VA-API 130–135 / 152–164 ms at 36–43 fps | Measured (§2.4) |
| 1080p60 encode | GPU 1080p60, CPU 1080p30 | one encode: x264 512 fps, VA-API 311 fps, NVENC 181 fps (synthetic) | Capacity met |
| Parallel 1080p60 encodes ≥ 55 fps | set by encoders and RAM | NVENC 10 of 10, VA-API 6 of 6, x264 6 of 6 tried | Enough for the cap of 4 |
| Bandwidth | 2–10 Mbit/s | H.264 at 6 Mbit/s CBR: scroll 3.9–6.5 Mbit/s, video 4.0–6.3, typing 0.1–2.0 | Met |
| Idle session CPU | near zero | S1 with damage-gated capture: browser unit 1 %, stream unit 1–2 % of a core, 0 fps, 0.0 Mbit/s on every transport. Without gating the stream unit used 4.9 % of a core idle | Met with gating; gating is required (§5) |
| Old Browser (706fbc1), JPEG screencast via Cloudflare | baseline | ~12 fps, ~124 KB per frame, ~12.6 Mbit/s. B0 on loopback: typing 78 / 92 ms, scroll 88 / 118 ms, video 84 / 101 ms, but 47–72 Mbit/s | baseline |

## 2. Results

Raw results: kept on the test server, in the stream unit's results folder
and in the client's JSON files. The matrix script is on the spike branch
(`spike/browser-stream`). The results folder goes away at clean-up (§14).

### 2.1 Test server

| Part | Value |
| --- | --- |
| CPU, RAM | Intel Core i7-9750H, 6 cores / 12 threads; 30 GiB |
| GPU 1 | Intel UHD Graphics 630 (CFL GT2), `/dev/dri/renderD128`, Mesa 26.0.8 |
| GPU 2 | NVIDIA GeForce GTX 1660 Ti Mobile, `/dev/dri/renderD129`, driver 595.99.02; 595.112.07 after the reboot (§2.2) |
| System | Ubuntu 26.04, kernel 7.0, systemd 259 |
| Browser | `google-chrome-stable` 158.0.8127.36 |
| Media | GStreamer 1.28.2 (base, good, bad, ugly, libnice 0.1.23), ffmpeg 8.0.1, Xvfb 21.1.22, cage 0.2.1 |
| Client, P0 | headless Chrome 158 on the same server |
| Client, P1–P3 | MacBook Air, Chrome 158, hardware decoding (`prefer-hardware`). P1: the Mac and the server on the same 5 GHz Wi-Fi (server signal −63 dBm, Wi-Fi power saving on, wired port unplugged), Tailscale direct (LAN round trip 5–60 ms) |

Encoder userspace the spike needed:

- **VA-API (Intel)**: full H.264 encode (`VAEntrypointEncSlice`) needs
  `intel-media-va-driver-non-free` (iHD). `i965-va-driver` also lists
  EncSlice.
- **NVENC**: needs `libnvidia-encode` and `libnvidia-decode` at the exact
  driver version. The spike extracted the 595.99.02 debs from Launchpad into
  a folder and set `LD_LIBRARY_PATH` in the unit. apt's candidate (595.112)
  would have updated the driver as well. During the session, unattended
  upgrades replaced the NVIDIA user-space libraries (595.99.02 → 595.112.07)
  while the 595.99.02 kernel module stayed loaded; see §2.2 and §14. After
  the reboot (module 595.112.07) the spike used the 595.112.07 encode and
  decode libraries, downloaded with apt and unpacked the same way; nothing
  was installed.

### 2.2 GPU drawing

From CDP `SystemInfo.getInfo` in the browser unit.

| Config | Display and flags | `gpu_compositing` / `rasterization` | Renderer | In a hardened unit |
| --- | --- | --- | --- | --- |
| d1 | Xvfb, Chrome defaults | software | llvmpipe | yes |
| d2-intel | Xvfb, ANGLE on Vulkan, Intel ICD | enabled / enabled | ANGLE (Intel, Vulkan 1.4.335, UHD 630, Mesa 26.0.8); Skia Ganesh on Vulkan | yes |
| d2-nvidia | Xvfb, ANGLE on Vulkan, NVIDIA ICD | enabled / enabled (after the reboot) | ANGLE (NVIDIA, Vulkan 1.4.329, GTX 1660 Ti, 595.112.7.0) | yes, after the reboot; sandbox check passes |
| d3 | cage headless, Wayland, Intel | GPU (GL ES 3.2) | Intel | outside the MVP; output fixed at 1280×720 |

Chrome reports `video_encode: disabled_software` in d2-intel: its own
encoder would run on the CPU here, one more reason the stream unit encodes
(§5).

Before the reboot, d2-nvidia fell back to software inside the units:
unattended upgrades replaced the NVIDIA user-space libraries (595.99.02 →
595.112.07) during the session, while the 595.99.02 kernel module stayed
loaded. From then on `nvidia-smi` and NVML refused to start (version
mismatch) and Chrome's Vulkan on the NVIDIA card failed ("Internal Vulkan
error -3"). NVENC kept working through the spike's extracted 595.99.02
encode library. After the reboot the module and the libraries are both
595.112.07: `nvidia-smi` works, Chrome draws on the NVIDIA card inside the
hardened unit, and the sandbox check passes (renderers in their own user,
pid and net namespaces; no sandbox-disabling flags). §2.4 has its numbers.

### 2.3 Encoder bench

1080p60 `testsrc2` inside a unit: synthetic, easy content. CPU seconds
include the test source and the format conversion.

| Encoder | One encode: fps | ms per frame | CPU-s per 10 s | Parallel 1080p60 encodes ≥ 55 fps | Slowest of those |
| --- | --- | --- | --- | --- | --- |
| x264 (ultrafast, zerolatency) | 512 | 1.95 | 6.3 | 6 of 6 tried | 108 fps |
| VA-API (iHD, UHD 630) | 311 | 3.2 | 3.6 | 6 of 6 tried | 74 fps |
| NVENC (GTX 1660 Ti, 595.99.02) | 181 | 5.5 | 1.9 | 10 of 10 tried | 79 fps |

NVENC ran 10 concurrent sessions on driver 595.99.02 without reaching a
session limit. A unit's `TasksMax=256` limits parallel encodes inside one
unit (encoders start many threads); per-session units avoid it.

After the reboot, on driver 595.112.07: one NVENC encode 177 fps (5.6 ms
per frame, 1.9 CPU-s), VA-API 294 fps, x264 502 fps, all within 6 % of the
table.

### 2.4 P0: loopback

Client and server on the test server, so these numbers are the pipeline's
own cost with near-zero network.

**First run** (`20261205-094012-xvfb-va-w-na`): d2-intel, VA-API, 60 fps,
6 Mbit/s CBR, constrained-baseline, W, S2 typing, 200 probes, 99 s.

| Step | p50 ms | p95 ms |
| --- | --- | --- |
| Probe received → key injected (XTest) | 0.6 | 1.0 |
| Injected → first captured frame with the new marker (Chrome paint + capture tick) | 18.8 | 28.1 |
| Captured → encoded (VA-API) | 20.4 | 21.6 |
| Encoded → sent | 1.0 | 1.3 |
| Server total | 39.8 | 50.4 |
| Client: network, decode, display (added − server) | 18.2 | 37.0 |
| **Added input-to-screen** | **54.3** | **85.7** (max 102.5, 0 lost) |

Decode p50 1.6 ms, p95 9.4 ms; RTT p50 0.8 ms; 2.3 Mbit/s.

What the run shows:

- **Capture tick.** ximagesrc grabs on a 60 Hz clock, so a change waits up
  to 16.7 ms for the next grab. A grab triggered by XDamage removes the wait.
- **VA-API's 20 ms.** 20 ms from capture to encoded output, against
  3.2 ms per frame in the bench. The tuning round traced it: the encoder
  takes 4 ms per frame in a live pipeline; the rest is the frame's upload
  and the GPU waking up after idle. Its tuning settings changed little.
- **Idle cost.** ximagesrc grabbed 6181 frames in 103 s (60 fps all the
  time); the valve and queue after capture dropped 3670 of them before the
  encoder. The stream process used 25 CPU-s (~24 % of a core) on a mostly
  idle page.
- **W backpressure.** The window of 2 unacknowledged frames dropped 212 of
  2511 encoded frames even on loopback; acks leave after the frame is drawn,
  and each drop forces a keyframe. §6 moves the gate before the encoder.
- **Measurement caveat.** `t_page` (keydown → next animation frame in the
  page) came out negative (p50 −5.6 ms, range −15.9 to +2.0): the
  `requestAnimationFrame` timestamp is the frame's start and can precede the
  keydown. Added latency subtracts `t_page`, so this run reads ~5 ms high at
  p50. Later runs take `performance.now()` inside the callback.

**Matrix conditions.**

- **Client:** headless Chrome 158 on the same server, with software H.264
  decode. It competes with the two units for CPU (load average 1.5–3.5
  during the runs), so the numbers are pessimistic for latency and for cost.
- **Server:** Xvfb 1920×1080, capture gated on XDamage (`--gate-capture`:
  capture pauses while the screen is static), 6 Mbit/s CBR target, 60 fps
  unless named. Display d2-intel unless named; d1 = software drawing.
- **Scenarios:** S1 static page 60 s. S2 200 typing probes. S3 3×10 s of
  120 px wheel steps every 16 ms, with probes. S4 a 30 s local 1080p60 clip,
  then 30 s of YouTube, with probes during the clip. Each scenario is a
  separate session.
- **One matrix run**, no repeats, plus a re-measure of the NVIDIA rows after
  the reboot (below). NVIDIA utilisation is recorded only in the re-measure:
  before the reboot NVML refused to start (§2.2).

Each cell: **S1** fps · Mbit/s · CPU % of a core, browser unit / stream unit.
**S2, S3, S4** added input-to-screen p50 / p95 ms · fps shown · Mbit/s.

| Config | S1 idle | S2 typing | S3 scroll | S4 video |
| --- | --- | --- | --- | --- |
| W · VA-API | 0.2 · 0.0 · 1 / 1 | 56 / 63 · 17.6 · 2.0 | 135 / 152 · 36 · 4.0 | 119 / 152 · 40 · 4.0 |
| W · NVENC | 0.2 · 0.0 · 1 / 2 | 55 / 68 · 18.4 · 0.3 | **84 / 101** · 44 · 6.5 | **68 / 101** · 50 · 6.3 |
| W · x264 · 60 † | 0.1 · 0.0 · 1 / 1 | n/a, 198 of 200 lost · 0.1 · 0.0 | 84 / 101 · 18 · 1.8 (45 of 64 lost) | 134 / 601 · 1.9 · 0.2 (51 of 59 lost) |
| R · VA-API | 0.1 · 0.0 · 1 / 1 | 89 / 103 · 15.4 · 0.4 | 153 / 185 · 31 · 3.9 | 136 / 185 · 30 · 4.2 (5 lost) |
| R · NVENC | 0.1 · 0.0 · 1 / 1 | 65 / 85 · 19.6 · 0.4 | 118 / 151 · 52 · 6.5 | 102 / 119 · 57 · 6.3 |
| F · VA-API | 0.2 · 0.0 · 1 / 1 | 61 / 71 · 18.3 · 2.0 | 140 / 170 · 37 · 4.0 | 136 / 157 · 40 · 4.1 |
| B0 (JPEG screencast, q 75, 33 ms ack) | 0.0 · 0.0 · 1 / 0 | 78 / 92 · 2.0 · 0.3 | 88 / 118 · 37 · **71.8** | 84 / 101 · 36 · **47.1** |
| d1 · W · NVENC (software drawing) | — | 56 / 68 · 18.9 · 0.3 | **34 / 52** · 52 · 7.7 | **51 / 103** · 55 · 6.2 |
| d1 · R · NVENC (software drawing) | — | 63 / 85 · 20.5 · 0.4 | 85 / 118 · 54 · 7.4 | 85 / 102 · 54 · 6.2 |
| d1 · W · x264 · 30 fps (no GPU) | 0.1 · 0.0 · 1 / 1 | **45 / 60** · 12.3 · 0.1 | 51 / 84 · 29 · 5.4 | 67 / 84 · 31 · 5.6 |
| d1 · W · x264 · 60 fps (no GPU) † | 0.2 · 0.0 · 1 / 1 | n/a, 195 of 200 lost · 0.4 · 0.0 | 35 / 68 · 44 · 5.3 (3 of 63 lost) | 51 / 69 · 11.5 · 1.2 (37 of 60 lost) |

† x264 at 60 fps with gated capture is unreliable: it encodes (about 50 % of
a core) but few frames reach the viewer. Do not read its latency, fps or
bandwidth as the pipeline's cost. The cause is in the findings below.

Server CPU, % of one core, browser unit / stream unit:

| Config | S3 scroll | S4 video |
| --- | --- | --- |
| W · VA-API | 96 / 32 | 141 / 36 |
| W · NVENC | 81 / 38 | 120 / 45 |
| W · x264 · 60 † | 80 / 103 | 123 / 106 |
| R · VA-API | 96 / 34 | 134 / 36 |
| R · NVENC | 80 / 42 | 119 / 47 |
| F · VA-API | 96 / 33 | 138 / 35 |
| B0 | 160 / 10 | 206 / 7 |
| d1 · W · NVENC | 55 / 38 | 102 / 45 |
| d1 · R · NVENC | 64 / 48 | 102 / 45 |
| d1 · W · x264 · 30 fps | 51 / 51 | 97 / 59 |
| d1 · W · x264 · 60 fps † | 53 / 94 | 113 / 113 |

What the matrix shows:

- **Idle.** Every transport shows about 0 fps and 0.0 Mbit/s in S1; both
  units use about 1 % of a core. Without gating, the stream unit spent 4.9 %
  of a core idle, because capture still polled at 60 fps. Gating capture on
  damage is required.
- **Typing.** p95 is 60–68 ms with W or a GPU encoder and 60 ms CPU-only
  (d1 · x264 · 30). The plan's targets are ≤ 50 ms with a GPU encoder
  (missed here; reached in the tuning round below) and ≤ 80 ms CPU-only
  (met). In the first run's server breakdown (VA-API, untuned): inject
  0.6 ms, Chrome paint + capture 19 ms, capture to encoded 20 ms, send 1 ms.
- **x264 at 60 fps with gated capture fails.** A forced IDR after a pause
  arrives late with intra-refresh and the keyint limits, so almost no frames
  reach the viewer (S2 lost 195–198 of 200). x264 at 30 fps works. The
  product must force a real IDR at once on resume. Fixed in the tuning
  round: with `intra-refresh=false` none of 200 were lost.
- **Scrolling at 1080p (phase 0 done-when).** W · NVENC is the best GPU
  row: 84 / 101 ms at 44 fps and 6.5 Mbit/s. W · VA-API reaches 135 / 152 ms
  at 36 fps. p95 is about 100 ms at best.
- **Video.** W · NVENC 68 / 101 ms at 50 fps and 6.3 Mbit/s; R · NVENC
  102 / 119 ms at 57 fps; W · VA-API 119 / 152 ms at 40 fps.
- **NVENC beats VA-API**: scroll p50 84 ms against 135 ms, video 68 ms
  against 119 ms. VA-API shared the Intel GPU that Chrome draws on, and its
  capture-to-encoded step took 53–56 ms while scrolling, against 8 ms for
  NVENC. With the Intel GPU free it took 13–14 ms (re-measure and tuning
  round below). Sharing the drawing GPU is VA-API's main cost here.
- **Software drawing (d1) beat ANGLE on Vulkan on the Intel GPU in Xvfb** on
  these pages: lower latency and about half the browser unit's CPU in S3
  (51–53 % against 80–96 %). The GPU path copies every frame back into Xvfb
  (the re-measure below adds the NVIDIA card). **d1 + NVENC is the best config
  measured** (a later run, S2–S4 only): scroll p50 34 ms, p95 52 ms at 52 fps
  and 7.7 Mbit/s, video 51 / 103 ms at 55 fps, with the browser unit at 55 %
  of a core in S3 against 81 % for GPU drawing with NVENC.
- **H.264 against JPEG.** For the same scroll and video, B0 needed
  47–72 Mbit/s on loopback against 4–6.5 Mbit/s for H.264, about 10 times
  more. B0's latency looks competitive only because loopback has unlimited
  bandwidth; through Cloudflare the old Browser reached ~12 fps.
- **WebRTC on loopback was slower than W** (jitter buffer 8–11 ms plus
  pacing: R · NVENC scroll 118 ms against W · NVENC 84 ms) but reached more
  fps (52 against 44; video 57 against 50). Its value shows on remote, lossy
  paths (P2: §2.5). R's S2 fps and freeze columns reflect the probe
  rate, not quality.
- **Tuning list**, before P1: capture on damage instead of 60 fps polling
  (about 8 ms average wait); the W ack window (2 frames caused 80–700 server
  drops per run; budget by time); a real client device instead of a
  CPU-bound headless client. Done in the tuning round below: VA-API
  settings, x264 keyframes, CPU work in front of the encoder.

**Re-measure after the reboot** (driver 595.112.07, same conditions,
S2–S4; NVIDIA load from `nvidia-smi` every 0.5 s, averaged over the run).
Cells as above: added input-to-screen p50 / p95 ms · fps shown · Mbit/s.

| Config | S2 typing | S3 scroll | S4 video |
| --- | --- | --- | --- |
| d1 · W · NVENC (software drawing, second run) | 55 / 67 · 20.5 · 0.3 | **35 / 69** · 56 · 7.2 | **51 / 68** · 56 · 6.2 |
| d2-nvidia · W · NVENC | 69 / 80 · 23.5 · 0.3 | 97 / 130 · 47 · 6.1 | 86 / 103 · 59 · 6.1 |
| d2-nvidia · R · NVENC | 78 / 101 · 22.4 · 0.4 | 130 / 180 · 51 · 6.1 | 120 / 137 · 60 · 6.2 |
| d2-nvidia · W · VA-API (Intel GPU encodes, Chrome draws on NVIDIA) | 67 / 77 · 26.0 · 2.8 | 130 / 164 · 43 · 6.1 | 120 / 153 · 55 · 6.1 |

Server CPU (% of one core, browser unit / stream unit) · NVIDIA load
(GPU % / encoder %):

| Config | S3 scroll | S4 video |
| --- | --- | --- |
| d1 · W · NVENC | 54 / 34 · 2 / 7 | 99 / 43 · 3 / 9 |
| d2-nvidia · W · NVENC | 104 / 36 · 6 / 8 | 163 / 45 · 7 / 9 |
| d2-nvidia · R · NVENC | 105 / 39 · 6 / 7 | 165 / 43 · 8 / 9 |
| d2-nvidia · W · VA-API | 106 / 37 · 7 / 0 | 175 / 42 · 11 / 0 |

What the re-measure shows:

- **Software drawing stays the best.** d1 · W · NVENC repeated its first
  run at p50: scroll 35 ms (34 before), video 51 ms (51 before). p95 moved
  between runs (scroll 69 against 52, video 68 against 103), so p95 from a
  single run is a rough figure and p50 the stable one.
- **GPU drawing on the NVIDIA card costs the most.** Scroll 97 / 130 ms,
  against 84 / 101 ms drawing on the Intel GPU and 35 / 69 ms in software.
  The browser unit used 104 % of a core in S3 and 163 % in S4, about twice
  software drawing: every frame drawn on the NVIDIA card is copied back over
  PCIe into Xvfb's memory. This settles §1's display choice: software
  drawing for the MVP, GPU drawing only with a zero-copy path.
- **VA-API with a free Intel GPU.** End to end it looked as slow as when
  it shared the GPU (scroll 130 / 164 ms against 135 / 152), but the server's
  per-step times split it differently: its capture-to-encoded step fell
  from 53–56 ms to 14 ms, while key-to-captured grew with NVIDIA drawing
  (121 ms against 65 ms on Intel). So sharing the drawing GPU does slow
  VA-API. It reached the 6 Mbit/s target here (4.0 before).
- **NVIDIA load per session is small.** One 1080p60 session at 6 Mbit/s
  used 3–9 % of the encoder and 1–11 % of the GPU, in line with the bench's
  10 parallel sessions.
- **WebRTC trailed W on loopback again**: scroll 130 against 97 ms with the
  same drawing and encoder.

**Tuning round** (same day, after the re-measure): software drawing (d1),
W, 60 fps, gated capture, S2–S4. The spike's `tune=lat` setting gives x264
real IDRs (`intra-refresh=false`), VA-API `target-usage=7 ref-frames=1`
with a 100 ms CPB, and NVENC the captured BGRx frames directly, converted on
the GPU instead of by `videoconvert` on the CPU. Cells: added p50 / p95 ms
· fps · Mbit/s; last column: CPU % of one core, browser unit / stream unit.

| Config | S2 typing | S3 scroll | S4 video | CPU S3 · S4 |
| --- | --- | --- | --- | --- |
| NVENC, CPU conversion (third run) | 56 / 67 · 19.5 · 0.3 | 34 / 51 · 58 · 7.8 | — | 55 / 38 · — |
| **NVENC fed BGRx** | **38 / 50** · 18.3 · 0.3 | 34 / 86 · 56 · 8.1 | 51 / 102 · 58 · 6.2 | 54 / **13** · 108 / **17** |
| VA-API | 44 / 54 · 18.3 · 2.3 | 51 / 71 · 50 · 6.0 | 67 / 84 · 57 · 6.1 | 67 / 39 · 109 / 42 |
| VA-API tuned | 44 / 55 · 18.7 · 2.2 | 52 / 68 · 51 · 5.9 | 52 / 84 · 56 · 6.1 | 63 / 36 · 113 / 46 |
| x264 · 60, real IDRs | 47 / 62 · 17.4 · 0.3 | 51 / 53 · 51 · 5.7 | 51 / 68 · 60 · 5.7 | 53 / 89 · 104 / 103 |

Typing, server steps (p50 ms, from the server's probes; the spike's
`--trace-resume` logs each stage for the first frames after the gate opens):

| d1 · W · NVENC, S2 | Key → captured | Captured → encoded | Server total | Viewer (same CPU) | Added p50 / p95 |
| --- | --- | --- | --- | --- | --- |
| CPU conversion | 9.7 | 30.5 | 41.8 | 15.1 | 56 / 68 |
| NVENC fed BGRx | 8.8 | 6.5 | 17.1 | 20.6 | 38 / 50 |
| CPU conversion, one core kept busy (diagnostic) | 3.3 | 9.6 | 13.3 | 12.0 | 26 / 33 |

What the tuning round shows:

- **Idle CPU clocks cost the first frame after a pause.** While the screen
  is still, the CPU drops to 800 MHz (`intel_pstate`, `powersave`,
  `balance_performance`). The first frame's 1080p colour conversion then
  took 28 ms on the CPU, against about 4 ms warm; the next frames took 12
  and 8 ms. Every encoder showed it in typing (capture to encoded 20–30 ms
  against 4–14 ms while scrolling). Keeping one core busy brought typing to
  26 / 33 ms, which also sped up the viewer on the same CPU; it is a
  diagnostic, not a product setting.
- **Rule: no CPU work between capture and a GPU encoder.** NVENC takes the
  captured BGRx and converts on the GPU (4 ms per frame); VA-API already
  converts with `vapostproc`. With NVENC fed BGRx, typing reached 38 / 50 ms
  (target ≤ 50 ms, met at the limit on loopback), the server's share fell
  from 42 to 17 ms, and the stream unit's CPU fell by about two thirds
  (scroll 38 → 13 %, video 45 → 17 % of a core). Scroll and video p50 stayed
  at 34 and 51 ms.
- **p95 is noisy for scroll and video.** Four scroll runs of d1 · W · NVENC
  gave p50 34–35 ms every time and p95 51, 52, 69 and 86 ms. The spread
  comes from Chrome's paint (key to captured) and the viewer sharing the
  CPU; P1 measures with a separate client.
- **x264 at 60 fps works with real IDRs**: none of 200 typing probes lost,
  typing 47 / 62 ms (CPU-only target ≤ 80 ms met), scroll 51 / 53 ms, video
  51 / 68 ms, at about one core for the stream unit.
- **VA-API with software drawing** (the Intel GPU free): typing 44 / 54 ms,
  scroll 51 / 68–71 ms, a fair second choice after NVENC. Its settings
  changed little: the encoder takes 4 ms per frame in a live test pipeline,
  and the first frame after idle (20 ms against 13–14 while scrolling) goes
  to the upload and the Intel GPU waking up.
- **Gate order**: opening the valve before capture resumes made no
  measurable difference; the spike keeps it.

### 2.5 Remote paths

GPU = the best P0 GPU config; CPU = d1 · x264. WebCodecs needs a secure
context, so P1 and P2 use Chrome's "Insecure origins treated as secure" flag
for the spike address on the Mac only. P3 runs behind Cloudflare Access.
The TURN rows need a Cloudflare Realtime TURN key; none was made, so they
were not run.

| Path | Transport | RTT ms | GPU: added p50 / p95 ms | GPU: scroll fps, Mbit/s | CPU: added p50 / p95 ms | Notes (ICE pair, edge) |
| --- | --- | --- | --- | --- | --- | --- |
| P1 home Wi-Fi (Tailscale direct) | W | 8–23 | typing 62 / 171, scroll 46 / 137, video 68 / 153 | 40 fps, 6.9 Mbit/s | typing 73 / 171, scroll 92 / 183, video 81 / 452 | 2-frame ack window: 335–1524 frames dropped per run, 0–4 window resets |
| P1 | R | 6–26 | typing 97 / 212, scroll 156 / 253, video 147 / 213 | 42 fps, 7.6 Mbit/s | typing 113 / 215, scroll 105 / 180, video 117 / 196 | UDP host ↔ prflx over Tailscale; NACKs 60–113 per moving run; jitter buffer 40–46 ms (NVENC), 12–22 ms (x264) |
| P1 | B0 | 8–1382 | typing 103 / 227, scroll 1467 / 3274, video 1221 / 2780 | 13 fps, 25.4 Mbit/s | — | JPEG floods the Wi-Fi: 25–29 Mbit/s, round trip up to 1.4 s |
| P2 phone hotspot (Tailscale direct) | W | 112–13 000 | typing 279 / 983, scroll 14 902 / 16 522, video 9227 / 12 078 | 2.6 fps, 0.6 Mbit/s | typing 280 / 645, scroll 1415 / 3214, video 6907 / 8929 | Collapsed: TCP queued seconds of video; 21–123 window resets per run |
| P2 | R | 53–82 | typing 188 / 558, scroll 299 / 650, video 277 / 593 | 21 fps, 6.6 Mbit/s | typing 206 / 396, scroll 273 / 485, video 325 / 1149 | UDP host ↔ prflx over Tailscale; NACKs 332–4045 per run; jitter buffer 114–142 ms while moving |
| P2 | B0 | 111–45 600 | typing 303 / 686; scroll and video: every probe lost | 0.4 fps | — | Collapsed |
| P3 Cloudflare Tunnel + Access | W fixed | 51–55 | typing 71 / 166 (first 94 probes), scroll 107 / 174, video 120 / 158 | 32 fps, 5.8 Mbit/s | — | The Tunnel's QUIC connection timed out at 16:11:02 and cut the typing run's WebSocket |
| P3 | W adaptive | 55–59 | typing 82 / 182, scroll 100 / 124, video 95 / 115 | 48 fps, 6.6 Mbit/s | — | Bitrate held at 6 Mbit/s while moving; no probe lost |
| P3 | F, R (srflx, TURN), B0 | — | — | — | — | Not run: R needs direct UDP (P1, P2 cover it) and TURN a key; F and B0 add nothing W did not show |

**P1, home Wi-Fi.** Second suite run (`web/suite.html`, 15 runs, tuned
encoders, software drawing). GPU = W·NVENC fed BGRx, CPU = x264 at 60 fps.
Per-step p50 / p95 ms from the server's probes:

| Run | Server (key received → frame sent) | Network + Mac (decode, display) | Added |
| --- | --- | --- | --- |
| W·NVENC typing | 17 / 18 | 46 / 163 | 62 / 171 |
| W·NVENC scroll | 27 / 56 | 13 / 94 | 46 / 137 |
| W·NVENC video | 35 / 74 | 26 / 107 | 68 / 153 |
| R·NVENC scroll | 34 / 54 | 122 / 222 | 156 / 253 |
| W·x264 scroll | 44 / 117 | 34 / 137 | 92 / 183 |

What P1 shows:

- **W·NVENC is the best path on this network**: scroll p50 46 ms at 40 fps
  and 6.9 Mbit/s. The server's share is small (17 ms in typing); the rest
  is the network and the Mac.
- **p95 misses the ≤ 50 ms target** because of the Wi-Fi path: network + Mac
  p95 is 94–163 ms. Typing pays more on the network than scrolling (46 ms
  against 13 ms at p50): with damage-gated capture nothing is sent between
  key presses, and Wi-Fi power saving (on for the server; usual on a Mac)
  lets the radios doze, so each key press's frame waits for them to wake.
  Continuous scrolling keeps them awake. To confirm: a wired server, or
  power saving off for one run; a product fix could keep the link warm with
  small messages for a second or two after input.
- **The old JPEG screencast (B0) floods Wi-Fi**: 25–29 Mbit/s, scroll and
  video 1.2–1.5 s behind (p95 2.8–3.3 s), round trip up to 1.4 s. H.264
  used 3.8–7.6 Mbit/s. This is the old Browser's lag, reproduced.
- **WebRTC trails W here**: scroll 156 / 253 ms against 46 / 137. Its jitter
  buffer held 40–46 ms with NVENC (12–22 ms with x264), and NACKs recovered
  60–113 lost packets per moving run with 1–5 freezes. The viewer already
  sets `jitterBufferTarget = 0`; Chrome still sizes the buffer to the
  measured jitter, which Wi-Fi makes large. W stays first; R's value shows
  on lossy remote paths (P2, P3).
- **W's ack window caps the frame rate**: 2 unacknowledged frames at a
  8–23 ms round trip allow ~40 fps and dropped 335–1524 frames per run.
  Budget by time instead (§6).
- **x264 is CPU-bound on the server**: W·x264 scroll 92 / 183 ms at 28 fps.

**P2, phone hotspot.** The Mac on a phone's mobile data; Tailscale went
direct (no relay), `tailscale ping` 43 ms. Same suite and settings as P1:
fixed 6 Mbit/s CBR, no bitrate adaptation in the spike.

- **W collapsed under motion.** Scroll and video fell 9–15 s behind at
  2–4 fps and 0.6 Mbit/s; the viewer's ping over the same WebSocket took
  8–13 s. TCP over the lossy mobile path slowed down, and the server kept
  queueing: its send queue may hold 4 MB, and the 0.5 s ack timeout (added
  after P1) reset the window 21–123 times per run, treating queued frames
  as lost and sending more. On TCP a late ack means congestion, not loss.
- **WebRTC degraded but kept going**: scroll 299 / 650 ms at 21 fps and
  6.6 Mbit/s, video 277 / 593 ms, typing 188 / 558 ms. NACKs recovered
  332–4045 lost packets per run; the jitter buffer grew to 114–142 ms.
  So the path carried ~6 Mbit/s over UDP while TCP managed 0.6.
- **The JPEG screencast collapsed**: every scroll and video probe lost.
- **Requirements from P2:** bitrate adaptation on both transports (R:
  transport-wide congestion control feeding the encoder's bitrate; W: step
  down on rising ack delay or send-queue growth); a send queue of a frame or
  two, not 4 MB; the ack timeout only when nothing is left in the send
  queue; a lower start bitrate on unknown paths. With these, R should be
  the default on mobile networks once ICE connects; W remains the first
  frame and the fallback.

**Adaptive bitrate, first cut (spike `a7e65be`, `abr=1`).** W holds frames
*before* the encoder while the window is full (frames in flight, bytes in
flight ≤ 150 ms of the measured delivery rate, send queue ≤ ~80 ms), so no
encoded frame is dropped and no keyframe follows; the encoder's bitrate
moves AIMD from the ack delay. R moves it from RTCP loss. Measured through
a local proxy that limits the WebSocket, headless client, W·NVENC:

| Link | Scenario | Fixed 6 Mbit/s: p50 / p95 ms, fps | Adaptive: p50 / p95 ms, fps |
| --- | --- | --- | --- |
| 2 Mbit/s, 25 ms each way | scroll | 511 / 593, 7 fps | 244 / 310, 13 fps |
| 20 Mbit/s, 10 ms each way | scroll | 80 / 131, 27 fps | 62 / 79, 42 fps |
| 20 Mbit/s, 10 ms each way | typing | 67 / 78 | 63 / 76 |

Findings on the way:

- Dropping encoded frames at a full window turns the stream into
  keyframes: at 2 Mbit/s, 230 of 1919 frames went out, averaging 31 KB.
  Holding before the encoder keeps P-frames.
- Bitrate alone reaches a floor: a scrolling 1080p frame stays ~15 KB at
  NVENC's highest QP, so on a 2 Mbit/s link the frame rate has to drop
  (13–15 fps); the byte cap sets the delay.
- While typing, the delivery estimate is small (little to send), so holds
  alone are no sign of congestion; the controller also needs a rising
  ack delay.
- NVENC and x264 take bitrate changes while playing (checked with a
  noise source).
- webrtcbin's `remote-inbound-rtp` reports `round-trip-time = 0` on
  loopback; R adapts on loss only until that is checked on a real path.
- The ack-window reset now needs 3 s and an empty send queue, for fixed
  bitrate as well.

**P2b, phone hotspot again** (15:03–15:18 UTC, suite `set=abr`: fixed and
adaptive back to back, NVENC, Tailscale direct). The fixed runs already
carry the 3 s ack-reset rule. p50 / p95 ms:

| Config | Typing | Scroll | Video |
| --- | --- | --- | --- |
| W fixed 6 Mbit/s | 181 / 531 | 713 / 1126, 5 fps | 861 / 1432, 3 fps |
| W adaptive | 151 / 364 | 321 / 532, 9 fps | 151 / 292, 23 fps |
| R fixed 6 Mbit/s | 158 / 268 | 223 / 369, 28 fps | 196 / 276, 36 fps |
| R adaptive | 173 / 364 | 198 / 384, 26 fps | 195 / 344, 38 fps |

- **W no longer collapses.** P2's 9–15 s became 0.7–0.9 s with the reset
  rule alone, and 0.15–0.32 s with adaptive bitrate (the network may also
  have differed between the two hotspot sessions).
- **WebRTC is still the better path on mobile data**: scroll ~200 ms at
  26–28 fps. Over the same Tailscale path, UDP carried 6–7 Mbit/s with NACK
  recovery (678–1025 NACKs per moving run), while TCP delivered at most
  ~2 Mbit/s (W's delivery estimate 0.5–2.0 Mbit/s): loss limits TCP.
  So: R is the default on mobile once ICE connects, W the first frame and
  the fallback, as §6 says.
- **R adaptive ≈ R fixed** here: the path carried 6 Mbit/s, and R adapts on
  loss only. webrtcbin's `remote-inbound-rtp` reported `round-trip-time = 0`
  on the real path too, so R has no delay signal. Phase 4 needs real
  congestion control for R: TWCC with a delay-based estimator
  (`rtpgccbwe` from gst-plugins-rs; this test server's GStreamer lacks it).
- **W's controller is too eager on a jittery path**: it fell to the
  500 kbit/s floor in every W run (129 steps down while typing), so text
  is soft after a while. Ack delay on mobile varies by tens of ms without
  a queue; the thresholds need to follow the measured jitter, and the
  floor should depend on the content.
- The server/client split is missing for W adaptive runs: frames held
  before the encoder shift the spike's per-frame timestamps. The
  end-to-end numbers come from the client and are unaffected.

**P3, through the Cloudflare Tunnel with Access** (16:10–16:17 UTC,
a spike hostname, suite `set=w`; the stream unit could reach only
loopback). The Tunnel adds ~35–45 ms of round trip against P1, and W
holds up: adaptive scroll 100 / 124 ms at 48 fps, video 95 / 115 ms at
59 fps, typing 82 / 182 ms. Adaptive beat fixed here too (scroll 48 against
32 fps, tighter p95), and kept 6 Mbit/s since the path had room.

- **The Tunnel can drop a WebSocket.** cloudflared's QUIC connection to
  the edge timed out ("no recent network activity", the server is on
  Wi-Fi) and took the session's WebSocket with it; the last 106 typing
  probes were lost. cloudflared reconnected; the spike viewer does not.
  The window must reconnect within about a second and resume with a
  keyframe while the browser session lives on (§6).
- The server/client split is missing for adaptive runs, as in P2b.

**First suite run, three bugs found and fixed** (spike `2167604`; its numbers
are left out):

- **NVENC's SPS lacks `bitstream_restriction`.** Chrome's hardware decoder on
  macOS then holds up to `max_dpb_frames` (4 at 1080p level 4.2) before the
  first output, about 67 ms at 60 fps; with the 2-frame ack window W
  deadlocked and showed nothing. x264 writes `max_num_reorder_frames=0`.
  The stream unit now adds the restriction to every SPS that lacks it.
  P0's headless client decoded in software and never showed this.
- **W had no ack timeout**: a client that stops acknowledging stalled the
  stream for good. Now a frame unacknowledged for 0.5 s counts as lost; the
  window resets and a keyframe follows.
- **R had no loss recovery**: no NACK/RTX and no PLI handling, so on Wi-Fi
  scroll and video lost 43–51 of 60 probes at 3–7 fps. Now `do-nack` and
  `rtcp-fb nack, nack pli, ccm fir`, and keyframe requests reach the encoder.

## 3. Method

- **Probe.** Every 400–600 ms (random) the client sends `{seq, t_send}`;
  the stream unit injects a real keypress with XTest into a focused field of
  `marker.html`. The page counts keys and shows the counter (mod 256) as
  8 black or white 24 px blocks at screen 0,0.
- **Screen time.** WebRTC: `requestVideoFrameCallback`, read the strip, take
  `expectedDisplayTime`. W, F, B0: read the strip from the decoded frame,
  take the animation frame after drawing.
- **Added latency** = screen time − `t_send` − `t_page`. p50, p95, max; a
  probe unseen after 2 s is lost.
- **Server breakdown** (monotonic clock in the stream unit): received →
  injected → first raw frame showing the new counter (8 pixels read before
  the encoder) → encoded → sent. RTT from a 1 Hz ping on the same channel.
- **fps and quality:** frames shown per second, frame interval p95,
  WebRTC `inbound-rtp` stats (framesDropped, freezes, jitter buffer, NACK,
  PLI), decode time.
- **Cost:** `CPUUsageNSec`, `MemoryCurrent` and `IPEgressBytes` deltas per
  unit; `nvidia-smi` encoder and GPU load; i915 PMU busy counters.
- **Scenarios:** S1 idle static page 60 s; S2 200 typing probes; S3 wheel
  120 px every 16 ms, 3×10 s on a long article; S4 local 1080p60 clip, then
  YouTube 1080p, 30 s each, muted.
- **Paths:** P0 loopback (headless client Chrome on the server, automated);
  P1 the Mac on the same LAN; P2 the Mac remote through Tailscale; P3 the Mac
  remote through Cloudflare Tunnel.

## 4. Processes and units

`rast.service` keeps its hardening (`deploy/rast.service`): it hides
`/dev/dri` (`PrivateDevices`), blocks setuid and user namespaces
(`NoNewPrivileges`, `RestrictNamespaces`), allows only `AF_INET`,
`AF_INET6` and `AF_UNIX` (so libnice finds zero interfaces) and caps
RAST and its packages at `MemoryMax=1G`. A package's server program runs
inside it. So Chromium, capture, encode and WebRTC run in per-session units
that RAST's root helper starts, as the reverted Browser (706fbc1) did. The
package proxy (`src/apphost/proxy.rs`) also drops `Upgrade` and
`Connection` today, so packages need a WebSocket path.

| Unit | Runs | User | Network | Devices | Limits |
| --- | --- | --- | --- | --- | --- |
| `rast.service` (unchanged) | RAST; proxies `/api/<prefix>/` to the package and passes its WebSockets through | `rast` | host | none | shared 1 G |
| package server program | `rast-browser`: window API, sessions, signalling, CDP control, downloads and uploads through the host API | package user | host, through `rast.service` | none | inside `rast.service` |
| net unit, per session | pasta, the uplink of the browser unit's netns | the slot's net user `rast-ses-<app>-n<n>`, ambient `CAP_SYS_ADMIN` and `CAP_NET_ADMIN`; pasta keeps `CAP_SYS_ADMIN` while it runs | joins the session's netns; host-side sockets denied the same ranges | `/dev/net/tun` | `MemoryMax=256M`, `TasksMax=16`, `CPUWeight=50` |
| browser unit, per session | RAST's own program `rast session browser`: Xvfb + Chrome (sandbox on) + CDP pipe relay | its own user | own netns, deny list, own resolver | none (`PrivateDevices`; GPU drawing is later) | `MemoryHigh=1.5G`, `MemoryMax=2G`, `TasksMax=1024`, `CPUWeight=50` |
| stream unit, per session | the package's stream program: capture, encode, XTest input, WebRTC; audio in phase 4 | a second user | host netns (reaches LAN and Tailscale clients); loopback, link-local, multicast and the host's own addresses denied (§9) | the leased encoder | `MemoryHigh=1.5G`, `MemoryMax=2G`, `TasksMax=512`, `CPUWeight=100` |

Between the units, all in a runtime folder only the session's users reach:

- **X display:** Xvfb's socket file, bound at `/tmp/.X11-unix` in both
  units; no TCP. The stream unit checks the X server's peer uid
  (`SO_PEERCRED`) after connecting.
- **CDP:** Chrome speaks CDP over `--remote-debugging-pipe` only. RAST's
  browser program relays it to `cdp/cdp.sock`, a Unix socket that only the
  package server's uid reaches (folder group and `SO_PEERCRED`). The stream
  unit has no CDP.
- **Frames for W:** the stream unit hands H.264 access units to the package
  server over a Unix socket; the package server writes them to the
  WebSocket.
- **Audio (phase 4):** a per-session PulseAudio (or PipeWire) null sink
  whose socket lives in the same folder.

**Host API 12** (phase 3) adds the plan's hardware leases (`video-encode`;
`render` is reserved until GPU drawing returns) and the WebSocket
pass-through. **Host API 13** (phase 4) adds the session launcher, whose
first commit also carries the network rules of this section (the browser
unit's own netns, the nftables deny list and the own resolver), so Chromium
starts only inside them. The launcher:

- **Session launcher** (host API 13). A permission the administrator grants per package
  (shown with what it allows: units, the host network for the stream unit,
  devices); packages without it start no sessions. RAST's root helper
  starts a session's three units (net, browser, stream) from templates in
  RAST, never from properties the package passes. The browser unit runs
  RAST's own program; the package names only its stream program, in the
  signed manifest (§18.2, §18.16 #6); RAST computes
  the user, netns and deny list, profile folder, limits and devices from the
  account, the group's settings and the session's leases. One session per
  account; leases end with the session; revoking the app's grant stops its
  sessions. Session start and stop go to the activity log.
- **Lease kinds:** `video-encode` (host API 12) and `render` (Chrome's GPU
  drawing, later). The browser unit gets the render node, the stream unit the
  encoder; the launcher reads the leased node from RAST's own lease table by
  lease id.
- **WebSocket pass-through** (host API 12, built in phase 3) for the paths a
  manifest lists in `app.server.webSockets` below `apiPrefix`, checked like
  `src/api/terminal.rs`: same-origin `Origin`, the CSRF token in the first
  message, session and access re-checked every minute, socket closed when
  either is gone.

The profile lives in `<RAST_APP_DATA>/accounts/<id>/profile` (0700). The
launcher binds it into the browser unit and gives it to the browser user;
the package server never reads it.

## 5. Media

| Stage | MVP choice | Notes |
| --- | --- | --- |
| Display | Xvfb, 24-bit, 1920×1080 | Following the window's size and pixel ratio is an open item (§14). |
| Chrome drawing | Software: Chrome's defaults in Xvfb (d1); the MVP leases the GPU for encoding only | ANGLE on Vulkan (`--use-angle=vulkan --enable-features=Vulkan,DefaultANGLEVulkan,VulkanFromANGLE --ignore-gpu-blocklist`, `VK_DRIVER_FILES` = the render lease's ICD) works on both GPUs inside a unit, but in Xvfb it cost more latency and CPU than software drawing (§2.4). It returns with a zero-copy path (cage, dmabuf). |
| Capture | XShm grab triggered by XDamage, only the damaged rectangles into a kept frame; nothing grabbed while nothing changes; the first frame after a pause goes out at once | The spike grabbed full frames at 60 fps and closed a valve after capture: §2.4 shows the cost. |
| Encoder | Per lease: NVENC, then VA-API, then x264. No CPU colour conversion in front of a GPU encoder: NVENC takes the captured BGRx, VA-API converts with `vapostproc` (§2.4, tuning round) | H.264 Annex-B, zero B-frames, CBR with ~100 ms VBV, IDR on request (PLI), SPS/PPS repeated; profile (constrained-baseline or high) pending. |
| x264 | `tune=zerolatency speed-preset=ultrafast intra-refresh=false bframes=0 vbv-buf-capacity=100` | Real IDRs, so a forced keyframe after a pause arrives at once; with intra refresh, x264 at 60 fps lost most frames after pauses (§2.4). |
| VA-API | `vapostproc ! vah264enc rate-control=cbr b-frames=0` | `target-usage=7 ref-frames=1` changed little; the first frame after idle takes ~20 ms (upload, GPU waking). Slower when it shares the GPU with drawing (§2.4). |
| NVENC | `nvh264enc preset=p1 tune=ultra-low-latency zerolatency=true rc-mode=cbr bframes=0 gop-size=-1`, fed BGRx from capture | No `videoconvert`: typing 38 / 50 ms instead of 56 / 68, and a third of the stream unit's CPU (§2.4). Its SPS lacks `bitstream_restriction`: the stream unit adds `max_num_reorder_frames=0`, or hardware decoders (macOS) hold ~4 frames (§2.5). |
| Bitrate | Start 6 Mbit/s at 1080p | W steps down on rising ack delay; R follows WebRTC congestion control. |
| Cursor | Drawn by the window from XFixes cursor shapes | The video carries no pointer, so the pointer itself never lags. |
| Audio | Phase 4: null sink → Opus 48 kHz → R audio track, or W binary messages | Unmeasured in phase 0. |

Rejected: **Chrome as its own encoder** (tab capture or `getDisplayMedia`
with its own WebRTC). Chrome on Linux encodes with VA-API behind flags or in
software, never NVENC, so the broker is bypassed; the capturer and WebRTC
peer would live in the process that renders hostile pages, inside the netns
that refuses LAN and Tailscale clients; tab capture misses popups, `<select>`
lists and permission prompts.

**cage** (wlroots, headless) gives zero-copy dmabuf and damage-aware
screencopy and draws on Intel (GL ES 3.2), but its headless output is fixed
at 1280×720. It stays the fallback if Xvfb's copies cost too much.

## 6. Transport

| Step | What happens |
| --- | --- |
| 1. Connect | The window opens a WebSocket under `/api/<prefix>/` (host API 12 pass-through). It carries signalling, control and, at first, video (W). |
| 2. W | One H.264 access unit per binary message: `u8 type` (1 H.264, 2 JPEG), `u8 flags` (bit 0 keyframe), `u32 frame_seq`, `f64 server_ms`, data. WebCodecs `VideoDecoder` with `optimizeForLatency`, hardware preferred, software as fallback; the newest decoded frame is drawn at each animation frame. |
| 3. WebRTC in parallel | The stream unit offers WebRTC: H.264 (`rtph264pay aggregate-mode=zero-latency`), data channel `input` (ordered), ICE over UDP only (host + srflx, plus a relay when the administrator set up TURN). Receiver `jitterBufferTarget = 0`. |
| 4. Switch | When ICE connects, compare RTT (ping on each path) and loss for ~2 s; move video and input to WebRTC if it is better. The WebSocket stays for signalling and control; video moves back to W if WebRTC stalls. WebRTC lives only while the session's checked WebSocket is open: when RAST closes that socket (sign-out, expiry, grant revoked) the peer connection ends at once, and after a drop it waits at most the reconnect grace. ICE credentials and the DTLS fingerprint are new on every connect and travel only over that WebSocket. The stream unit has no TCP listener and sends UDP only to the signalled peer and the STUN/TURN servers. |

Rules:

- **Backpressure before the encoder.** Dropped P-frames force a keyframe
  (§2.4: 212 drops on loopback). The stream unit pauses capture while more
  than ~50 ms of frames are unacknowledged, and the window acks when a frame
  is decoded, not drawn.
- **Ack timeout.** A frame unacknowledged for 0.5 s counts as lost only
  when the send queue is empty (the client holds it); the window resets and
  a keyframe follows, so a stuck client never stalls the stream. While bytes
  are still queued, a late ack means congestion: drop frames and lower the
  bitrate instead (P2: resetting on queued frames built 8–13 s of delay).
  Budget the window by time: 2 frames capped W at ~40 fps on Wi-Fi (§2.5).
- **Bitrate adaptation on both transports.** W steps down on rising ack
  delay or send-queue growth, with a send queue of one or two frames; R
  feeds transport-wide congestion control (TWCC) into the encoder's bitrate.
  Start lower on unknown paths. P2 ran a fixed 6 Mbit/s and W collapsed.
- **WebRTC loss recovery** is required: NACK/RTX (`do-nack`), `rtcp-fb`
  `nack`, `nack pli`, `ccm fir`, and PLI/FIR reach the encoder as a
  keyframe request. Without it Wi-Fi loss froze R at 3–7 fps (§2.5).
- **Reconnect and resume.** A transport can drop under a live session
  (P3: the Tunnel's QUIC connection timed out). The window reconnects at
  once with the session id, the stream unit resumes with a keyframe, and
  Chrome keeps running; input typed during the gap is dropped, not
  replayed. A reconnect is a new WebSocket and passes every check of the
  WebSocket pass-through again (§4): RAST sign-in, same-origin `Origin`, a
  fresh CSRF token and the app's grant. The session id is a hint, never a
  credential, and never appears in a URL. The package server attaches the
  socket only when the account in `X-Rast-User` owns that session; for any
  other account, administrators included, it closes the socket.
- **Through Cloudflare** the WebSocket is TCP: loss stalls it
  (head-of-line). The stream unit steps the bitrate down when ack delay rises.
- **TURN** is opt-in per install: Cloudflare Realtime TURN (both ends dial
  out, so it works behind the Tunnel) or coturn on a public IP. The package
  server mints credentials valid ≤ 10 min per session, only over the
  session's checked WebSocket, with an opaque per-session username. The
  long-term secret (the Cloudflare key or coturn's `static-auth-secret`)
  stays in a 0600 file that only the package server reads. That secret,
  the minted credentials and ICE candidates stay out of every log. coturn
  runs with `no-loopback-peers`, `no-multicast-peers` and a `denied-peer-ip`
  for every range in §9, so it reaches neither RAST nor other local ports.
- **Network facts on the test server:** outbound UDP is allowed (ufw output
  ACCEPT + conntrack), so srflx works without router changes wherever the
  client's NAT allows it; the Tunnel carries HTTP and WebSockets only;
  Tailscale gives the maintainer's devices a direct UDP path.
- **F** (video as a streamed `fetch` body, input POSTed) works through
  today's package proxy. It stays a measured fallback (P3) in case the
  pass-through slips.

## 7. Input, clipboard, IME

| Input | Path |
| --- | --- |
| Mouse, buttons, wheel | XTest in the stream unit; window coordinates scaled to the screen; moves coalesced per frame |
| Keys | DOM `code` → X keycode table (US layout in Xvfb); keys that produce text the table lacks go as text |
| Text and IME | CDP `Input.insertText`; composition through `Input.imeSetComposition` |
| Mac | Cmd shortcuts map to Ctrl (copy, paste, select all, find, tabs); full list in phase 4 |
| Focus | X input focus stays on Chrome's window (no window manager runs) |
| Touch (phone layout) | taps → clicks, drags → wheel |
| Clipboard, device → page | On the paste shortcut the window reads the device clipboard; the stream unit owns the X `CLIPBOARD` selection with that text, then sends Ctrl+V |
| Clipboard, page → device | The stream unit watches `CLIPBOARD` owner changes (XFixes), reads the text and sends it; the window writes it on the person's next gesture. Text only in the MVP |

## 8. Control over CDP

Chrome runs in kiosk mode; the RAST window draws the tabs and address bar.

| Feature | CDP |
| --- | --- |
| Tabs | `Target.createTarget`, `closeTarget`, `activateTarget`; popups and new windows (`targetCreated` with an `openerId`) become tabs; ≤ 10 tabs |
| Navigation | `Page.navigate`, `Page.reload`, `Page.stopLoading`, `Page.getNavigationHistory` + `navigateToHistoryEntry`; titles from the history (in 706fbc1 `targetInfoChanged` missed them) |
| Downloads | `Browser.setDownloadBehavior` (`default`, events on): Chrome saves into the per-session folder (`DownloadDirectory`) with `DownloadRestrictions` and Safe Browsing applied (`allowAndName` would skip both, checked on Chrome 158); on `Browser.downloadProgress` completed, the package server takes the file named by `filePath`, only right in that folder, copies it into Home → Downloads through the host API (quota, File Station events) with 706fbc1's checks (`O_NOFOLLOW`, one link, owned by the session's user), then deletes it |
| Uploads | `Page.setInterceptFileChooserDialog` → `fileChooserOpened` → the window's File Station picker → bytes from the host API into a read-only per-session folder → `DOM.setFileInputFiles` |
| Page dialogs | `Page.javascriptDialogOpening` → a dialog inside the window → `Page.handleJavaScriptDialog` |
| Permissions | Camera, microphone, location and notifications start denied (`Browser.setPermission`); a prompt in the window grants per site (after the MVP) |
| Clear browsing data | `Network.clearBrowserCookies` and `Storage.clearDataForOrigin`, or the helper removes a stopped profile |
| Tabs after an idle stop | Policy `RestoreOnStartup: 1` |
| Sign-ins | Chrome's own user agent and no `--enable-automation`, so Google sign-in sees an ordinary browser (check pending) |

## 9. Security

Phase 5 requirements. The spike follows most of them already
(`spike/browser/units.sh`, reviewed twice).

| Rule | Why |
| --- | --- |
| Chrome keeps its sandbox; `--no-sandbox`, `--disable-*sandbox`, `--no-zygote` and `--single-process` never appear | Under `NoNewPrivileges` the sandbox uses user namespaces through Ubuntu's `chrome` AppArmor profile. Spike renderers: `NoNewPrivs 1`, `Seccomp 2`, own user, pid and net namespaces. |
| Each browser unit has its own netns. nftables there refuses `127.0.0.0/8`, `::1`, `0.0.0.0/8`, `10/8`, `100.64/10`, `172.16/12`, `192.168/16`, `169.254/16` (cloud metadata), multicast, `255.255.255.255`, `fc00::/7`, `fe80::/10`, and every address of the host, computed at start; an odd or empty address list fails the start. The unit's `IPAddressDeny` repeats the list. Administrators may allow private ranges per group (default off) | A browser reaches whatever the server reaches. |
| The browser netns has its own resolver: public resolvers, or the administrator's, allowed by address and port 53 only; never the host's stub | `IPAddressAllow` works per address, not per port: the spike's `127.0.0.53` exception reached every service bound to `0.0.0.0` or `[::]` (the review reached several local services). The reverted Browser's `IPAddressAllow=127.0.0.1/32` for its proxy opened that whole address the same way. |
| The browser unit sees an allow-listed `/run` (an empty tmpfs plus the session folder) | World-writable host sockets (display, VPN, database, print, container and system daemons) are reachable from a unit otherwise. The spike hides them with `InaccessiblePaths`. |
| Abstract Unix sockets stay out of reach | They are shared per network namespace: the browser's own netns hides the host's. The stream unit stays in the host netns, so it checks the X server's peer uid; the spike also refuses to start when the X display's abstract name is taken and checks its owner after start. |
| Browser unit, stream unit and package server run as three different users, each with its own state and home | Same-uid units can tamper with each other. The stream process sets `PR_SET_DUMPABLE 0`; GStreamer loads plugins from the system folder only (`GST_PLUGIN_SYSTEM_PATH_1_0`, empty `GST_PLUGIN_PATH_1_0`) with its registry in the unit's own state. |
| Secrets stay out of argv: URL tokens, cookies, the X cookie and TURN credentials go through 0600 files, stdin or the environment; units set `ProtectProc=invisible` | `/proc/<pid>/cmdline` is world-readable without `hidepid`. |
| Per-session managed policy, bound read-only over `/etc/opt/chrome/policies/managed` (Chromium: `/etc/chromium/policies/managed`) with `TemporaryFileSystem=/etc/opt` | Blocks `file://*`, `chrome://*`, `devtools://*`, `chrome-untrusted://*`, `view-source:*`; `ExtensionInstallBlocklist: ["*"]` plus the group's allow-list; downloads only into the session folder; Chrome sign-in and sync off. |
| `DevicePolicy=closed`; only the leased nodes (render node; NVIDIA adds `nvidia0`, `nvidiactl`, `nvidia-uvm`, and `nvidia-modeset` for drawing) | Devices follow the broker's grants. |
| Empty capability bounding set, `ProtectKernel*`, `ProtectControlGroups`, `LockPersonality`, `RestrictRealtime`, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK` | `MemoryDenyWriteExecute`, `RestrictNamespaces`, `PrivateUsers` and `ProtectClock` stay off: they break Chrome's JIT or sandbox, or `/dev/dri`. |
| `MemoryMax`, `MemoryHigh`, `TasksMax`, `CPUWeight` per unit (§11) | Each session stays within its share of the server. |
| The stream unit drops remote ICE candidates on loopback, link-local, multicast or the host's own addresses, and denies them by `IPAddressDeny` too | libnice sends STUN checks to any address a client lists. |
| Every route and the WebSocket pass RAST's sign-in, CSRF and access checks (§4). Exposed through Cloudflare: RAST's sign-in, or Cloudflare Access for the spike | A query token alone is not enough on a public hostname. |
| The activity log records session start and stop, downloads, clearing, grants and leases. No log holds visited URLs, titles or searches: the activity log, the package server's log and the units' journal alike (Chrome's and GStreamer's stderr are discarded or filtered). Navigation travels in WebSocket bodies, never in a request path or query | Same as RAST Web. Request paths and queries end up in proxy and access logs. |

## 10. Chromium source and updates

| Source | Updates | Fit (own user, sandbox, `/dev/dri`) | Verdict |
| --- | --- | --- | --- |
| `google-chrome-stable` deb | Google's signed apt repo; security fixes the same day through unattended-upgrades | setuid sandbox + AppArmor user-namespace profile; works unprivileged on the test server | **Use** (has H.264, AAC, Widevine) |
| Chromium deb (distro or a PPA) | the packager's | fine; check its AppArmor profile (§14) | **Use** when the administrator prefers it; may lack proprietary codecs |
| Chromium snap | snapd swaps the binary under running sessions | snap-confine wants a real user with a home; profiles outside snap paths blocked; no `DynamicUser` | Rejected |
| Chrome for Testing, Chromium snapshots | manual downloads | user namespaces only | Rejected (testing builds) |
| RAST-signed runtime in App Center | RAST republishes every stable and security release | needs its own AppArmor profile or a root-installed setuid helper | Later, separate decision |

- RAST finds the binary on disk (`/opt/google/chrome/chrome`, the Chromium
  deb's path) and reads its version. Control Panel shows it and warns when
  it is older than the current stable release.
- An apt upgrade while sessions run: new sessions start the new version;
  running ones show "Restart to update" in the window and restart at their
  next idle stop.
- The app is named RAST Browser. RAST redistributes no Chrome; the window's
  About says which browser it runs.

## 11. Resource policy

| Setting | Test server | Other servers |
| --- | --- | --- |
| Running sessions | 4 | min(administrator cap, ⌊(MemAvailable − 4 GiB) / 2 GiB⌋, encoder slots + ⌊cores / 4⌋) |
| Sessions per account | 1 | 1 |
| Tabs per session | 10 | 10 |
| Browser unit | `MemoryHigh=1.5G`, `MemoryMax=2G`, `TasksMax=1024`, `CPUWeight=50` | same |
| Stream unit | `TasksMax=512`, `MemoryMax=2G` in the spike; never hit. The bench unit with 22 parallel encodes peaked at 1.3 GB | same |
| Hidden window | capture and encode stop at once | same |
| No viewer | Chromium stops after 30 min; profile and tabs kept | 5 min–24 h, set by the administrator |
| Encoder slots per device | from the broker's probe or an administrator setting | 10 NVENC sessions ran here without reaching a session limit, so the broker takes the limit from a probe or a setting, not from a table of cards |
| CPU-only servers | — | 1–3 sessions; x264 1080p60 took ~0.6 of a core on synthetic content. On real pages at 30 fps (d1 · x264 · 30): stream unit 51 % (scroll) and 59 % (video) of a core, browser unit 51 % and 97 %. 60 fps is unreliable until the IDR item is fixed (§14) |
| Encoder placement | — | NVENC, then VA-API, then x264. With software drawing the encoder has its GPU to itself; if GPU drawing returns, the encoder goes on a different GPU (VA-API's capture-to-encoded step: 53–56 ms sharing the drawing GPU, 14 ms alone; §2.4) |

## 12. Changes to the plan

| Plan | Now | Why |
| --- | --- | --- |
| The app "ships Chromium" | It uses the Chrome or Chromium deb the administrator installs | Same-day security updates from the vendor; Chromium builds exceed RAST's CI runners; the snap does not fit |
| Phase 4 fallback order: WebRTC UDP → TURN → WebSocket | W first, WebRTC as an upgrade | Most installs sit behind Cloudflare Tunnel, which carries no UDP; W gives the first frame at once |
| Phase 3: hardware leases | Host API 12: leases (`video-encode`; `render` reserved) + WebSocket pass-through (phase 3). Host API 13: the session launcher, with §9's netns, nftables deny list and resolver in its first commit (phase 4) | `rast.service`'s hardening forces per-session units; the proxy drops WebSocket upgrades; the launcher ships only together with the rules that keep Chromium off the server's own network (§17.1, §17.16 #1) |
| Phases 1–2: test encodes and NVML inside RAST | Through the root helper in a transient unit | `rast.service` has `PrivateDevices`; phase 1 keeps it and adds one fixed helper request (§15) |
| Phase 1: confirm codecs by a test encode | Also name the missing userspace (iHD non-free or i965; `libnvidia-encode` at the driver's exact version), install nothing | apt's NVIDIA candidate would update the driver |
| Phase 4: GStreamer + webrtcbin with the leased encoder | In a stream unit separate from Chromium, with damage-gated capture and backpressure before the encoder | §2.4, §9 |
| Phase 5: netns + nftables | Plus its own resolver, the host's addresses denied (fail closed), allow-listed `/run`, three users | Spike security review (§9) |
| Performance targets | Kept; P1 decides | P0 loopback, typing p95: 50 ms with NVENC fed BGRx (target ≤ 50 ms, met at the limit), 54–55 ms with VA-API, 60–62 ms CPU-only (target ≤ 80 ms, met); scroll p95 51–86 ms across runs. §2.4 |
| Capture | Gated on XDamage; required, not optional | Without gating the stream unit spent 4.9 % of a core idle; with it, 1 % (§2.4) |
| Xvfb + GPU drawing (decision in §1) | Xvfb + software drawing, the GPU leased for encoding; GPU drawing returns only with zero-copy (cage, dmabuf) | Software drawing beat ANGLE on Vulkan in Xvfb on both GPUs: lower latency and about half the browser unit's CPU. The GPU path copies every frame back into Xvfb, from the NVIDIA card over PCIe (§2.4) |
| Encoder choice | The broker prefers NVENC, then VA-API, then x264, and a GPU encoder never gets a CPU colour conversion in front of it | NVENC beat VA-API; VA-API slows down when it shares the drawing GPU; a CPU conversion cost ~25 ms on the first frame after idle (§2.4) |
| Hardware module (phase 1) | Detects a driver and library version mismatch and reports the device as unavailable until reboot; the broker skips it | Unattended upgrades left the NVIDIA kernel module and libraries at different versions (§2.2) |
| Open decisions | Answered in §1 | Maintainer, 2026-12-05 |

<!-- RESULTS: revise the "Performance targets" row once the tuned P0 runs and P1 are measured. -->

## 13. Parity checklist (RAST Web → RAST Browser)

Phase 5 ticks these before `rast-web` is marked deprecated.

- [ ] Start page with a search box and per-account shortcuts (RAST Web's `sites.json` moved across); Home (Alt+Home); "Use this page as start page"
- [ ] Address bar takes an address or a search (Bing; DuckDuckGo, Brave Search, Wikipedia); Back, Forward, Reload, Stop; Ctrl+L, Alt+←/→, Ctrl+R
- [ ] Links, forms, text selection, copy and paste both ways; middle click or Ctrl+click opens a new tab; link context menu (open, copy)
- [ ] Scrolling by wheel, touch and keyboard; phone layout; light and dark themes
- [ ] Downloads to Home → Downloads within the quota; uploads from RAST files
- [ ] Sign-ins kept per account; Clear browsing data (cookies, site storage, shortcuts)
- [ ] Public addresses only, also after redirects and for every DNS answer
- [ ] Activity log: session start and stop, downloads, clearing; never visited pages
- [ ] Reload offer after an update; reconnect after a network loss
- [ ] RAST AI's browser tool works without `rast-web`
- [ ] Beyond parity: video with sound, WebSockets, YouTube, Gmail and Google sign-in, targets met through Cloudflare Tunnel

## 14. Open items

| Item | Known | Next step | Phase |
| --- | --- | --- | --- |
| NVIDIA drawing inside a unit | Done: after the reboot (module and libraries both 595.112.07) Chrome draws on the NVIDIA card inside the hardened unit and the sandbox check passes; it costs more than software drawing (§2.2, §2.4). Before the reboot, unattended upgrades had left the module at 595.99.02 and the libraries at 595.112.07 | Phase 1: the hardware module detects a version mismatch and reports the device as unavailable until reboot; the broker skips it | 1 (probe) |
| NVIDIA utilisation | Done: one 1080p60 session at 6 Mbit/s used 3–9 % of the encoder and 1–11 % of the GPU (§2.4) | Resource Monitor shows it | 2 |
| Capture gating | The spike's earlier valve sat after capture: ~24 % of a core over a mostly idle typing run, 4.9 % in an idle S1. With `--gate-capture` S1 shows about 1 % per unit and 0 fps (§2.4) | Build gating into the product: grab only on XDamage, only damaged rectangles | 4 |
| x264 keyframe on resume | Done: with `intra-refresh=false`, x264 · 60 lost none of 200 typing probes (typing 47 / 62 ms, scroll 51 / 53, video 51 / 68; §2.4) | Use real IDRs in the product | 4 |
| Drawing and encoding on one GPU | Software drawing (d1) beat ANGLE on Vulkan on both GPUs in Xvfb. VA-API's capture-to-encoded step took 53–56 ms sharing the drawing GPU and 14 ms with the GPU free (§2.4) | MVP: software drawing + NVENC fed BGRx. Compare zero-copy (cage, dmabuf) for GPU drawing later; then the encoder goes on another GPU | 4 |
| Client device | Done: P1 from the maintainer's Mac with hardware decoding (§2.5). It found the NVENC SPS and ack-timeout bugs | P2 (away from home) and P3 (Cloudflare) | 0 |
| VA-API first frame after idle | Done for phase 0: the encoder takes 4 ms per frame live; the first frame after idle takes ~20 ms (upload, GPU waking), 13–14 ms while scrolling; tuning settings changed little (§2.4) | Try uploading through DMA-BUF instead of a CPU copy | 4 |
| CPU clocks after idle | At 800 MHz after a pause, Chrome's paint took 9 ms against 3 ms with a core kept busy (typing 38 / 50 ms against 26 / 33 with the viewer on the same CPU) | Measure on P1 first; if it matters, a per-session power hint while the window has focus is an administrator setting, never a default | 4 |
| Wi-Fi power saving and idle typing | P1 typing: network + Mac 46 / 163 ms against 13 / 94 ms while scrolling; the server's Wi-Fi has power saving on, its wired port is unplugged | Re-measure typing wired or with power saving off; try keeping the link warm for 1–2 s after input | 0 (rerun), 4 |
| WebRTC jitter buffer | P1: 40–46 ms with NVENC, 12–22 ms with x264, with `jitterBufferTarget = 0` already set; Chrome follows the Wi-Fi jitter | Compare on a wired client and on P2; consider `playoutDelayHint` and smaller NVENC frame bursts (VBV) | 0 (rerun), 4 |
| Transport drops | P3: the Tunnel's QUIC connection timed out and cut a live WebSocket; 106 of 200 probes lost | Reconnect and resume (§6) in the window; test by restarting cloudflared mid-session | 4 |
| Bitrate adaptation | P2: with a fixed 6 Mbit/s, W fell 9–15 s behind. First cut `abr=1` (spike `a7e65be`) re-run on the hotspot (P2b): W scroll 321 / 532 ms, video 151 / 292 ms; R unchanged (§2.5) | W: thresholds that follow the measured jitter (P2b fell to the 500 kbit/s floor). R: TWCC + a delay-based estimator (`rtpgccbwe`), since webrtcbin reports no round trip | 4 |
| W backpressure | 212 of 2511 frames dropped on loopback in the first run; the matrix shows 80–700 server drops per W run with the 2-frame ack window | Gate before the encoder, ack on decode, budget by time | 4 |
| Latency measurement | `t_page` reads up to 16 ms negative | `performance.now()` in the animation-frame callback | 0 (rerun) |
| Screen size | Fixed 1920×1080 | Resize Xvfb (RandR) to the window and its pixel ratio | 4 |
| Session launcher details | — | A stable uid per account (so the profile keeps its owner), the netns uplink (pasta, or veth + nftables on the host), socket ownership between units. pasta runs with `--no-map-gw` (by default it maps the gateway address to the host's loopback, around the deny list), and the netns also denies its gateway address | 3 |
| Chromium deb sandbox | Chrome uses the `chrome` AppArmor profile | Confirm a Chromium deb's profile allows user namespaces, or that its setuid sandbox is present | 4 |
| Uploads under policy | Done (task 23, Chrome 158): `Page.setInterceptFileChooserDialog` fires with `AllowFileSelectionDialogs: false`, in the page and in frames of other sites (auto-attached); it needs `Page.enable` on each session, and holds across cross-site navigations | The policy is off; the package intercepts every chooser | 4 |
| Chrome updated under a running session | — | Confirm new tabs keep working after an apt upgrade; otherwise restart at once with tabs restored | 4 |
| Google sign-in, Gmail, YouTube with sound | pending | Optional check in phase 0; phase 4's done-when | 0, 4 |
| P1–P3 runs | Done 2026-12-05 from the maintainer's Mac: P1 home Wi-Fi, P2 and P2b phone hotspot, P3 Cloudflare Tunnel + Access (§2.5). TURN rows not run (no key) | TURN over UDP and TLS 443 once a key exists | 4 |
| Audio | Unmeasured | Null sink → Opus; measure lip sync and added latency | 4 |
| Spike clean-up | Units, state folders and the extracted NVENC libraries remain. The spike hostname's Tunnel ingress was removed after P3 (2026-12-05); its DNS route and Cloudflare Access application remain | Remove after the runs, with the maintainer's OK | 0 |

## 15. Phase 1 plan: hardware detection

Status: built on branch `feat/hardware-detection`; tasks 1–11 done. Phase 1 adds no host API and no UI. It gives administrators an
API that lists the CPU, memory, GPUs, accelerators, V4L2 devices and disks,
and the video codecs each device confirmed with a one-second test encode.

### 15.1 Decisions

| Question | Decision |
| --- | --- |
| What runs inside `rast.service` | Everything read from `/sys` and `/proc`. Checked in the running service's mount namespace as `rast`: `/sys/bus/pci/devices`, `/sys/class/drm`, `/sys/class/accel`, `/sys/block`, `/sys/module/nvidia/version`, `/proc/cpuinfo`, `/proc/driver/nvidia/…` and the library links under `/usr/lib` are all readable. |
| What needs the root helper | `/dev`. Inside `rast.service` it holds only pseudo devices (`PrivateDevices`): no `/dev/dri`, `/dev/nvidia*`, `/dev/video*` or `/dev/accel`. Test encodes, NVML and V4L2 capability queries go through the root helper (`rast-terminal.service`), each in its own transient unit. `rast.service`'s hardening stays as it is. |
| The helper request | One new op with no parameters: `{"op":"hardware","action":{"do":"probe"}}`. The helper finds the devices itself (§15.4). |
| Encoder tool | GStreamer (`gst-launch-1.0`): the stack the stream unit uses in phase 4, so a confirmed codec means the element RAST Browser will use produced a stream. ffmpeg is not used. Without `gst-launch-1.0` the probe reports "unconfirmed: no encoder tool installed". |
| NVML | `dlopen("libnvidia-ml.so.1")` through `libc`, which RAST already uses, in RAST's own binary run as `rast hardware nvml` inside a unit (§15.6). No new crate. |
| Cache | The helper's answer is kept in memory and in the `settings` table (key `hardware.probe`) with a fingerprint of drivers and userspace. No schema change, so no database dump is needed. |
| When it runs | The inventory is read at once in the background. Test encodes run 20 s after start, only when the fingerprint changed, and on every Rescan. Startup never waits. |
| API | `GET /api/hardware` (administrators) and `POST /api/hardware/rescan` (administrators, CSRF). The Rescan button comes with phase 3's Control Panel page. |

### 15.2 Module layout

| File | Does | Runs in |
| --- | --- | --- |
| `src/hardware/mod.rs` | `Hardware`, held in `AppState`: cache, scan, Rescan, merge, report JSON, `hardware.changed` events, `spawn()` | `rast.service` |
| `src/hardware/detect.rs` | `Inventory::read(root, memory)`: CPU, accelerators, V4L2 nodes, NVIDIA versions, userspace files, kernel release, fingerprint; calls `gpu` and `disks` | `rast.service` and the helper |
| `src/hardware/gpu.rs` | PCI display controllers with their card and render nodes, driver and names | both |
| `src/hardware/disks.rs` | Whole disks: NVMe, SSD or HDD | `rast.service` |
| `src/hardware/video.rs` | The test plan (pure), unit argv, output check, failure classes, hints, summary | both |
| `src/hardware/probe.rs` | The helper's side: device node checks, the `Runner` (systemd-run), budget, answer | the helper; `rast hardware probe` |
| `src/hardware/inspect.rs` | NVML (`dlopen`) and V4L2 ioctls | only inside units |
| `src/api/hardware.rs` | The two routes | `rast.service` |

The plan named four files. `probe.rs` and `inspect.rs` keep root-only code
and device-opening code in files of their own.

Every reader takes a root path: `/` in production,
`tests/fixtures/hardware/<case>/root` in tests. Memory is the one input
without a root path: sysinfo reads `/proc/meminfo` itself, so tests pass
the numbers in.

Hidden CLI (`rast hardware …`), dispatched before the configuration is
loaded, like `rast package`:

| Command | Who | Does |
| --- | --- | --- |
| `rast hardware inventory` | anyone | Prints the in-process inventory as JSON |
| `rast hardware probe` | root | Runs the helper's probe from a shell and prints the merged report: the live check without restarting the helper |
| `rast hardware nvml` | inside a unit | Prints NVML's answer (§15.6) |
| `rast hardware v4l2 videoN…` | inside a unit | Prints the nodes' capabilities and formats (§15.6) |

### 15.3 What is read

| Data | Read from, under the root | Notes |
| --- | --- | --- |
| CPU | `proc/cpuinfo` (≤ 4 MiB) | x86: `model name`, `vendor_id`; threads = `processor` entries, cores = distinct (`physical id`, `core id`), sockets = distinct `physical id`; flags `avx2`, `avx512f` (→ `avx512`), `aes`. ARM: `Features` (`aes`); cores = threads = processors; model from a small `CPU part` table (0xd03 Cortex-A53, 0xd05 A55, 0xd08 A72, 0xd0b A76, 0xd0c Neoverse-N1), else "ARM 0x41:0xd08". `Serial` lines are never read out. |
| Memory | sysinfo: total and swap total | Usage stays in Resource Monitor |
| GPUs | `sys/bus/pci/devices/*` with `class` 0x03xxxx: `vendor`, `device`, `subsystem_vendor`, `subsystem_device`, `boot_vga`, the `driver` link's last part, folder names in `drm/` (`card<N>`, `renderD<N>`, each with `dev` = "226:N") | The card and render node come from the device's own `drm/` folder, never from numbering. On this server `card0` is the NVIDIA card and `card1` the Intel GPU, while `renderD128` is Intel and `renderD129` NVIDIA. `/dev/dri/by-path` also keeps a stale `simple-framebuffer` link to `card0` from boot. A display controller without a render node (a server's BMC VGA) is listed as `available: false`, "display only". |
| GPU names | `usr/share/misc/pci.ids` or `usr/share/hwdata/pci.ids`; for NVIDIA `proc/driver/nvidia/gpus/<addr>/information` (`Model`) | For display only. A name never decides a codec. |
| NVIDIA | `sys/module/nvidia/version`; `proc/driver/nvidia/gpus/<addr>/information` (`Device Minor` → `/dev/nvidia<N>`); the links `libnvidia-ml.so.1`, `libnvidia-encode.so.1`, `libnvcuvid.so.1`, `libcuda.so.1` in `usr/lib/x86_64-linux-gnu`, `usr/lib/aarch64-linux-gnu`, `usr/lib64`, `usr/lib` (version = the link target's suffix) | Mismatch: the module's version differs from a present library's. The GPU is then `available: false`; NVENC and NVML do not run; `problem` names both versions and says to restart the server (phase 0: 595.99.02 loaded, 595.112.07 installed). The `GPU UUID` line is never read out. |
| Accelerators | `sys/class/accel/accel*`: `dev`, the `device` link → PCI address → vendor, device, driver | Listed, not tested |
| V4L2 nodes | `sys/class/video4linux/video*`: `name`, `dev`, the `device/driver` link | Nodes driven by `uvcvideo` (cameras) are listed and never opened |
| Disks | `sys/block/*`: `size` × 512, `removable`, `queue/rotational`, `device/model` (MMC: `device/name`); the `sys/block/<name>` link text | `nvme*` → `nvme`; otherwise rotational 0 → `ssd`, 1 → `hdd`. Skipped: `loop`, `ram`, `zram`, `dm-`, `md`, `sr`, `fd`, `nbd`, `zd`, `mtdblock`, size 0. Transport from the link text: `/usb` usb, `/ata` sata, `/nvme` nvme, `/mmc` mmc, `/virtio` virtio, else other. USB bridges often report a wrong `rotational`; the kind follows the kernel. Serial numbers are never read. |
| Userspace | `usr/bin/gst-launch-1.0`; `libgst{va,nvcodec,video4linux2,x264,openh264,libav,videoparsersbad}.so` in `usr/lib/<multiarch>/gstreamer-1.0` or `usr/lib64/gstreamer-1.0`; VA drivers `usr/lib/<multiarch>/dri/*_drv_video.so` | For hints and the fingerprint (name, size, mtime) |
| Kernel | `proc/sys/kernel/osrelease` | For the fingerprint |

The sysfs readers open only the attribute files named here, never
`config`, `rom`, `resource*`, `reset`, `remove` or `rescan`. Each read is
capped at 64 KiB, except `proc/cpuinfo`.

### 15.4 The helper request

One JSON line each way, like every helper op:

```
→ {"op":"hardware","action":{"do":"probe"}}
← {"ok":true,"format":1,"state":"done","startedAt":…,"finishedAt":…,"tools":{…},"nvml":…,"v4l2":[…],"video":[…],"units":17,"skipped":0}
← {"ok":false,"code":"unsupported","message":"hardware probes come from the root helper"}
```

- `Request::Hardware { action: HardwareAction }` in `src/terminal/mod.rs`,
  with `HardwareAction::Probe` and no fields. Both enums keep
  `deny_unknown_fields`: a request naming a path, device, element or
  command is malformed.
- Versioning works like Server folders' `files`: the root helper's
  `status` gains `"hardware": 1` (`HARDWARE_VERSION`). RAST asks `status`
  first. A helper without `hardware` gives probe state `helper-old`
  ("restart rast-terminal.service to confirm video codecs; open root shells
  end"). An absent helper gives `helper-off` ("turn on the root helper:
  `sudo rast terminal enable`").
- `Launcher::hardware()` refuses by default (`unsupported`). Only
  `HostLauncher` serves it, so the Docker worker's sandbox helper refuses.
- The helper runs one probe at a time. A request that arrives during a
  probe gets that probe's answer when it ends.
- The helper reads `/sys` itself with the same readers (root `/`), checks
  each `/dev` node (§15.5) and builds the plan from fixed templates.
  Nothing from the request reaches an argv.
- `TerminalClient::hardware_probe()` waits up to `BUDGET + 20 s` = 140 s
  for one answer line of at most 1 MiB.
- `rast terminal status` adds "confirms video codecs", or "video codec
  checks after `sudo systemctl restart rast-terminal`".

### 15.5 Test encodes

**APIs.** The kernel driver picks which API to try; only the test decides
a codec.

| API | Tried on | Nodes bound into the unit | Elements, in order; the next is tried only when GStreamer lacks the element |
| --- | --- | --- | --- |
| VA-API | every render node whose driver is not `nvidia` | `/dev/dri/renderDN` | H.264 `vah264enc`, `vah264lpenc`; HEVC `vah265enc`, `vah265lpenc`; AV1 `vaav1enc`, `vaav1lpenc`; decode H.264 `vah264dec` |
| NVENC, NVDEC | GPUs with driver `nvidia`, unless the versions mismatch | the render node, `/dev/nvidiactl`, `/dev/nvidia<minor>`, `/dev/nvidia-uvm` | `nvh264enc`, `nvcudah264enc`; `nvh265enc`, `nvcudah265enc`; `nvav1enc`, `nvcudaav1enc`; decode `nvh264dec` |
| V4L2 M2M | nodes whose `VIDIOC_QUERYCAP` device caps include `VIDEO_M2M` or `VIDEO_M2M_MPLANE` | `/dev/videoN` | `v4l2h264enc` or `v4l2h265enc` when the node offers `H264` or `HEVC` on its capture queue; `v4l2h264dec` when it takes `H264` on its output queue |
| Software | always | none | H.264 `x264enc tune=zerolatency speed-preset=ultrafast`, `openh264enc`; decode H.264 `avdec_h264`, `openh264dec` |

Codecs tested: H.264, HEVC and AV1 encode, and H.264 decode, per device.
Software: H.264 only (the CPU path). The V4L2 format lists are the driver's
claims and only choose which tests run; the tests confirm.

A unit sees only its own node, so GStreamer registers that node's elements
under their plain names (`vah264enc`, `v4l2h264enc`), whatever the node's
number.

**Pipelines**, as argv tokens without a shell:

| Kind | `gst-launch-1.0` arguments |
| --- | --- |
| Encode | `-q videotestsrc num-buffers=30 pattern=smpte ! video/x-raw,width=1280,height=720,framerate=30/1 ! videoconvert ! {enc} ! {parse} ! {caps} ! fdsink fd=1`, with `h264parse` + `video/x-h264,stream-format=byte-stream`, `h265parse` + `video/x-h265,stream-format=byte-stream`, or `av1parse` + `video/x-av1,stream-format=obu-stream` |
| Decode | `-q videotestsrc num-buffers=30 ! video/x-raw,width=1280,height=720,framerate=30/1 ! videoconvert ! {software H.264 encoder} ! h264parse ! {dec} ! fakesink` |
| Version | `--version` (the first unit of a probe; its second line gives the GStreamer version) |

30 frames at 30 fps are one second of video.

**Confirmed** means, for an encode: exit 0, at least 1 KiB on stdout, and a
sequence header in the first 64 KiB (H.264 NAL type 7, HEVC NAL type 33,
AV1 OBU type 1). For a decode: exit 0. Stdout is read to its end and
counted; the first 64 KiB are kept. Of stderr the last 64 KiB are kept,
and its last line, without control characters and cut to 240 characters,
becomes `error`.

**Failure classes:** `missing-element` (stderr says `no element "X"`),
`failed` (another non-zero exit), `no-output` (exit 0 without a sequence
header), `timeout`, `no-device` (node missing, or not the expected
character device), `driver-mismatch` (not run), `skipped` (budget spent).

**The unit.** One per test, started by the helper with `systemd-run` by its
absolute path:

```
/usr/bin/systemd-run --quiet --wait --pipe --collect
  --unit=rast-hwprobe-<scan>-<nn> --description="RAST hardware test"
  -p DynamicUser=yes -p PrivateNetwork=yes -p IPAddressDeny=any -p RestrictAddressFamilies=AF_UNIX
  -p PrivateDevices=yes -p BindPaths=<node> -p "DeviceAllow=<node> rw" (per node)
  -p SupplementaryGroups=render (DRM) or video (V4L2)
  -p CapabilityBoundingSet= -p ProtectHome=yes -p ProtectKernelTunables=yes -p ProtectKernelModules=yes
  -p ProtectKernelLogs=yes -p ProtectControlGroups=yes -p ProtectClock=yes -p ProtectHostname=yes
  -p ProtectProc=invisible -p RestrictNamespaces=yes -p RestrictRealtime=yes -p LockPersonality=yes
  -p SystemCallArchitectures=native -p LimitCORE=0 -p UMask=0077
  -p MemoryMax=512M -p TasksMax=128 -p CPUWeight=20 -p RuntimeMaxSec=15 -p TimeoutStopSec=2
  --setenv=GST_REGISTRY=/tmp/gst-registry.bin --setenv=GST_PLUGIN_PATH_1_0= --setenv=GST_PLUGIN_PATH=
  --setenv=HOME=/tmp --setenv=XDG_CACHE_HOME=/tmp --setenv=LANG=C.UTF-8
  -- /usr/bin/gst-launch-1.0 …
```

- `DynamicUser` gives a fresh user, a private `/tmp` and a read-only
  system. GStreamer builds its registry fresh in that `/tmp` for each
  test, so a registry cached while a library was missing never hides an
  element (the phase 0 lesson), and it sees only the bound node.
- `LD_LIBRARY_PATH` is set only for NVENC units, only to RAST's checked
  folder (§17.18.7). Phase 0's extracted-library workaround is not repeated:
  a missing or mismatched library is reported, with a hint.
- `MemoryDenyWriteExecute` stays off: GStreamer's ORC and CUDA generate
  code.
- Checked on this server on 2026-12-05 with these properties: `/dev` in the
  unit holds only the bound `renderD128`; VA-API H.264 gave 833 799 bytes in
  0.64 s, HEVC 1 824 966 bytes in 0.73 s, VA-API decode 0.61 s, x264
  321 561 bytes in 0.67 s, openh264 decode 0.59 s, `--version` 0.47 s. A
  missing element fails in about 0.45 s (2.1 s for NVIDIA, which starts
  CUDA). `nvidia-smi` answered in a unit with only `nvidiactl` and
  `nvidia0` bound.

**Device nodes.** Names must match `renderD[0-9]{3}`, `video[0-9]{1,3}` or
`nvidia[0-9]{1,2}`. Each `/dev` path is checked with `lstat`, so links are
refused: a character device with major 226 (DRM), 81 (V4L2) or 195
(NVIDIA; `nvidia-uvm` may have any major). Render and video nodes must also
have the `rdev` their sysfs `dev` names. Otherwise the test is `no-device`.

**Limits.** One probe at a time. At most 48 test units per probe. The whole
probe gets 120 s (`BUDGET`); what is left after that is `skipped`. A unit
gets 15 s (`RuntimeMaxSec`); the helper waits 20 s for `systemd-run`, then
stops the unit with `systemctl stop`. Tests run one after another, in the
plan's order: VA-API, NVENC, V4L2 M2M, software.

**Hints.** RAST computes them from the userspace files it reads, and
installs nothing. Package names are Debian and Ubuntu ones; the hint says
so.

| Failure | Hint |
| --- | --- |
| No `gst-launch-1.0` | Probe state `no-tool`: "unconfirmed: no encoder tool installed (`gstreamer1.0-tools`)" |
| VA-API element missing, no `libgstva.so` | `gstreamer1.0-plugins-bad` |
| VA-API element missing, driver `i915` or `xe`, no `iHD_drv_video.so` | `intel-media-va-driver-non-free` (iHD); `i965-va-driver` for older GPUs |
| VA-API element missing, driver `amdgpu` or `radeon`, no `radeonsi_drv_video.so` | `mesa-va-drivers` |
| NVENC element missing, no `libgstnvcodec.so` | `gstreamer1.0-plugins-bad` |
| NVENC element missing, no `libnvidia-encode.so.1` | `libnvidia-encode-<major>` at the loaded driver's version; apt may update the driver as well, and then the server needs a restart |
| NVDEC element missing, no `libnvcuvid.so.1` | `libnvidia-decode-<major>` at the loaded driver's version |
| Version mismatch | Restart the server: driver `<module>` is loaded, its libraries are `<libraries>` |
| V4L2 element missing, no `libgstvideo4linux2.so` | `gstreamer1.0-plugins-good` |
| Software encode: neither `x264enc` nor `openh264enc` | `gstreamer1.0-plugins-ugly` |
| Software decode: neither `avdec_h264` nor `openh264dec` | `gstreamer1.0-libav` |
| `h265parse` or `av1parse` missing | `gstreamer1.0-plugins-bad` |

A missing element whose plugin and driver files are present gets no hint:
the driver offers no such encoder on that device.

### 15.6 NVML and V4L2 in units

Up to two more units per probe run RAST's own binary: the helper's own
file (`/proc/self/exe`; after a deploy replaced it in place, the file now
at that path), checked on every probe to be root-owned and not writable by
group or others, with every parent folder the same. They
have the test unit's properties, with `RuntimeMaxSec=10`, `MemoryMax=256M`
and `TasksMax=32`. Each prints one JSON object.

| Command | Bound nodes | Prints |
| --- | --- | --- |
| `rast hardware nvml` | `nvidiactl`, and `nvidia<minor>` of each NVIDIA GPU | `{format, driverVersion, nvmlVersion, cudaVersion, gpus:[{pciAddress, name, memoryTotalBytes, encoderSessions, encoderCapacity:{h264, hevc, av1}}], error}` |
| `rast hardware v4l2 videoN…` | the named nodes (not `uvcvideo`) | `{format, nodes:[{node, card, driver, m2m, encodes:["H264", …], decodes:["H264", …]}]}` |

**NVML.** `dlopen("libnvidia-ml.so.1", RTLD_NOW | RTLD_LOCAL)` and `dlsym`
of `nvmlInit_v2`, `nvmlShutdown`, `nvmlErrorString`,
`nvmlSystemGetDriverVersion`, `nvmlSystemGetNVMLVersion`,
`nvmlSystemGetCudaDriverVersion_v2`, `nvmlDeviceGetCount_v2`,
`nvmlDeviceGetHandleByIndex_v2`, `nvmlDeviceGetPciInfo_v3`,
`nvmlDeviceGetName`, `nvmlDeviceGetMemoryInfo`,
`nvmlDeviceGetEncoderCapacity` and `nvmlDeviceGetEncoderStats` (all
exported by 595.112.07 here). A missing symbol leaves its field null. A
missing library gives `error: "libnvidia-ml.so.1 is not installed"`;
`nvmlInit_v2` returning 18 gives "driver/library version mismatch". Bus ids
such as `00000000:01:00.0` become `0000:01:00.0`. The UUID is not read.

Why not `nvml-wrapper`: it also loads the library at runtime (through
`libloading`), but it brings `nvml-wrapper-sys`, `libloading`,
`wrapcenum-derive` (with `darling` and `syn`) and `static_assertions`, and a
regenerated license inventory, for 13 calls on plain types. A binding of
about 150 lines over `libc` covers them. Either way the code lives in the
one `rast` binary and runs only in the unit. Choosing `nvml-wrapper` later
means running `scripts/generate-third-party-licenses.sh` (CI runs it with
`--check`).

**V4L2.** `open(O_RDWR | O_NONBLOCK | O_CLOEXEC)`, then `VIDIOC_QUERYCAP`
(`0x80685600`, 104 bytes; use `device_caps` when `V4L2_CAP_DEVICE_CAPS` is
set). M2M means `0x8000` (`VIDEO_M2M`) or `0x4000` (`VIDEO_M2M_MPLANE`).
`VIDIOC_ENUM_FMT` (`0xc0405602`, 64 bytes) runs over the capture and output
queues (types 9 and 10 for multi-planar nodes, else 1 and 2), index 0–63.
Fourccs are reported as text; `H264` and `HEVC` choose tests.

### 15.7 Cache, start and Rescan

- `AppState.hardware: Arc<Hardware>` holds the last report, whether a scan
  runs, and the last error. Only `AppState::new` builds an `AppState`, so
  one field is added there.
- **A scan:** (1) read the inventory in `spawn_blocking` (milliseconds);
  (2) compute the fingerprint: SHA-256 (`sha2`) over `PROBE_FORMAT`, the
  kernel release, each GPU's address, ids, driver and render node, the V4L2
  nodes and drivers, the NVIDIA versions, and each userspace file's name,
  size and mtime; (3) unless forced, reuse a stored `hardware.probe` with
  the same fingerprint (`fromCache: true`); (4) otherwise ask the helper
  (`status`, then `probe`) and store `{fingerprint, probe}`; (5) merge, add
  hints and the summary, and publish `hardware.changed`
  (`EventScope::Admin`, `{scanning}`) when the scan starts and ends.
- **Start:** `rast::hardware::spawn(state)` in `serve()`, beside
  `rast::security::spawn`. It is not called from `AppState::new`, so tests
  that build a state start no probe. It reads the inventory at once and
  runs an unforced scan 20 s later.
- **GET** never waits for a scan. Before the first inventory read ends, it
  reads the inventory itself.
- **Rescan** is a forced scan. One scan runs at a time: a Rescan during a
  scan answers with the running scan's state.
- Deploys with the same drivers reuse the stored probe. A driver update, a
  new kernel or a new GStreamer plugin changes the fingerprint and brings a
  new probe at the next start. `PROBE_FORMAT` is raised when the probe's
  logic changes.
- **Summary:** `h264Encoders` lists the confirmed H.264 encoders in the
  broker's order (NVENC, VA-API, V4L2 M2M, software; §11). A server
  without a GPU shows software only.
- `hardware.changed` reaches open pages through `EventStream`'s attach on
  subscribe; it joins `KNOWN_EVENTS` (`frontend/src/core/sse.ts`) with the
  phase 3 page.

### 15.8 API

| Method | Path | Who | Answer |
| --- | --- | --- | --- |
| GET | `/api/hardware` | administrators (`AdminUser`) | The report below. Always 200; never waits for a scan. |
| POST | `/api/hardware/rescan` | administrators, CSRF (the middleware) | Starts a forced scan unless one runs, then answers the report with `scanning: true`. Audited as `hardware.rescan`. |

`hardware` joins `HOST_API_SEGMENTS` in `src/packages/manifest.rs`, so no
app package can take `/api/hardware` as its `apiPrefix`. `app_for_path`
stays unchanged: the routes check the role themselves, like
`/api/security`.

Probe states: `waiting` (before the first scan), `done`, `helper-off`,
`helper-old`, `no-tool`, `failed`. Messages say what to do.

Example from this server, assembled from the readings and test encodes of
2026-12-05 (NVML's capacity values are illustrative):

```json
{
  "scannedAt": 1796471980000,
  "scanning": false,
  "cpu": {
    "model": "Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz",
    "vendor": "GenuineIntel",
    "architecture": "x86_64",
    "sockets": 1,
    "cores": 6,
    "threads": 12,
    "flags": { "avx2": true, "avx512": false, "aes": true }
  },
  "memory": { "totalBytes": 32953618432, "swapTotalBytes": 4294963200 },
  "gpus": [
    {
      "pciAddress": "0000:00:02.0", "class": "0x030000",
      "vendorId": "8086", "deviceId": "3e9b", "subsystem": "1043:1871",
      "vendor": "Intel", "name": "CoffeeLake-H GT2 [UHD Graphics 630]",
      "driver": "i915", "bootVga": true,
      "card": "card1", "renderNode": "/dev/dri/renderD128",
      "available": true, "problem": null, "nvidia": null
    },
    {
      "pciAddress": "0000:01:00.0", "class": "0x030000",
      "vendorId": "10de", "deviceId": "2191", "subsystem": "1043:110f",
      "vendor": "NVIDIA", "name": "NVIDIA GeForce GTX 1660 Ti",
      "driver": "nvidia", "bootVga": false,
      "card": "card0", "renderNode": "/dev/dri/renderD129",
      "available": true, "problem": null,
      "nvidia": {
        "kernelModule": "595.112.07",
        "libraries": { "nvidia-ml": "595.112.07", "cuda": "595.112.07", "nvidia-encode": null, "nvcuvid": null },
        "mismatch": false,
        "deviceMinor": 0,
        "nvml": {
          "name": "NVIDIA GeForce GTX 1660 Ti", "driverVersion": "595.112.07", "cudaVersion": "13.2",
          "memoryTotalBytes": 6442450944, "encoderSessions": 0,
          "encoderCapacity": { "h264": 100, "hevc": 100, "av1": null }, "error": null
        }
      }
    }
  ],
  "accelerators": [],
  "v4l2": [],
  "disks": [
    { "name": "nvme0n1", "kind": "nvme", "transport": "nvme", "model": "WDC PC SN520 SDAPNUW-256G-1002", "sizeBytes": 256060514304, "removable": false },
    { "name": "sda", "kind": "hdd", "transport": "sata", "model": "ST1000LX015-1U71", "sizeBytes": 1000204886016, "removable": false }
  ],
  "video": [
    { "device": "/dev/dri/renderD128", "pciAddress": "0000:00:02.0", "api": "vaapi", "codec": "h264", "direction": "encode", "element": "vah264enc", "confirmed": true, "failure": null, "error": null, "hint": null, "ms": 636, "bytes": 833799 },
    { "device": "/dev/dri/renderD128", "pciAddress": "0000:00:02.0", "api": "vaapi", "codec": "hevc", "direction": "encode", "element": "vah265enc", "confirmed": true, "failure": null, "error": null, "hint": null, "ms": 726, "bytes": 1824966 },
    { "device": "/dev/dri/renderD128", "pciAddress": "0000:00:02.0", "api": "vaapi", "codec": "av1", "direction": "encode", "element": null, "confirmed": false, "failure": "missing-element", "error": "GStreamer has no vaav1enc or vaav1lpenc for this device", "hint": null, "ms": 940, "bytes": null },
    { "device": "/dev/dri/renderD128", "pciAddress": "0000:00:02.0", "api": "vaapi", "codec": "h264", "direction": "decode", "element": "vah264dec", "confirmed": true, "failure": null, "error": null, "hint": null, "ms": 606, "bytes": null },
    { "device": "/dev/dri/renderD129", "pciAddress": "0000:01:00.0", "api": "nvenc", "codec": "h264", "direction": "encode", "element": null, "confirmed": false, "failure": "missing-element", "error": "GStreamer has no nvh264enc or nvcudah264enc", "hint": "Install libnvidia-encode-595 at 595.112.07, the loaded driver's version (Debian/Ubuntu name). apt may update the driver as well; then restart the server.", "ms": 4200, "bytes": null },
    { "device": "/dev/dri/renderD129", "pciAddress": "0000:01:00.0", "api": "nvenc", "codec": "hevc", "direction": "encode", "element": null, "confirmed": false, "failure": "missing-element", "error": "GStreamer has no nvh265enc or nvcudah265enc", "hint": "Install libnvidia-encode-595 at 595.112.07, …", "ms": 4200, "bytes": null },
    { "device": "/dev/dri/renderD129", "pciAddress": "0000:01:00.0", "api": "nvenc", "codec": "av1", "direction": "encode", "element": null, "confirmed": false, "failure": "missing-element", "error": "GStreamer has no nvav1enc or nvcudaav1enc", "hint": "Install libnvidia-encode-595 at 595.112.07, …", "ms": 4200, "bytes": null },
    { "device": "/dev/dri/renderD129", "pciAddress": "0000:01:00.0", "api": "nvenc", "codec": "h264", "direction": "decode", "element": null, "confirmed": false, "failure": "missing-element", "error": "GStreamer has no nvh264dec", "hint": "Install libnvidia-decode-595 at 595.112.07, the loaded driver's version (Debian/Ubuntu name).", "ms": 2100, "bytes": null },
    { "device": "cpu", "pciAddress": null, "api": "software", "codec": "h264", "direction": "encode", "element": "x264enc", "confirmed": true, "failure": null, "error": null, "hint": null, "ms": 668, "bytes": 321561 },
    { "device": "cpu", "pciAddress": null, "api": "software", "codec": "h264", "direction": "decode", "element": "openh264dec", "confirmed": true, "failure": null, "error": null, "hint": null, "ms": 1040, "bytes": null }
  ],
  "summary": {
    "h264Encoders": [
      { "api": "vaapi", "device": "/dev/dri/renderD128", "element": "vah264enc" },
      { "api": "software", "device": "cpu", "element": "x264enc" }
    ]
  },
  "probe": {
    "state": "done", "message": null, "fromCache": false,
    "startedAt": 1796471980000, "finishedAt": 1796472002000,
    "tools": { "gstreamer": "1.28.2" },
    "tests": 10, "confirmed": 5, "units": 17, "skipped": 0
  }
}
```

`v4l2` entries: `{node, name, driver, m2m, encodes, decodes}`; `m2m` and
the format lists are null until the helper has looked. `accelerators`
entries: `{node, pciAddress, vendorId, deviceId, vendor, driver}`.

### 15.9 Fixtures

`tests/fixtures/hardware/<case>/root/` is a fake `/`;
`tests/fixtures/hardware/<case>/probe.json` holds the unit outcomes a fake
`Runner` returns for that machine. Unit tests in `src/hardware` find them
through `env!("CARGO_MANIFEST_DIR")`.

Links are real relative symlinks committed to git; CI runs on Linux only,
and names with `:` are fine there. Every link resolves inside the fixture,
except `driver` links and NVIDIA library links, which the readers only read
as text. Device nodes cannot live in git: `dev/…` entries are empty regular
files, accepted only by `DevCheck::Fixture`, which exists only under
`#[cfg(test)]`. Production uses `DevCheck::Real` (§15.5).

**Common files**

| Path under `root/` | Content |
| --- | --- |
| `proc/cpuinfo` | Trimmed: x86 keeps `processor`, `vendor_id`, `model name`, `physical id`, `core id`, `cpu cores`, `siblings` and a short `flags` line with the tested flags; ARM keeps `processor`, `Features`, `CPU implementer`, `CPU part` and the board's `Model` line. No `Serial`. |
| `proc/sys/kernel/osrelease` | A kernel release |
| `sys/devices/…/<addr>/` | `class`, `vendor`, `device`, `subsystem_vendor`, `subsystem_device`, `boot_vga` (display controllers), `driver` → `…/bus/pci/drivers/<name>`, `drm/card<N>/dev`, `drm/renderD<N>/dev` |
| `sys/bus/pci/devices/<addr>` | Link to that folder |
| `sys/class/accel/accel<N>/` | `dev`; `device` → the PCI folder |
| `sys/class/video4linux/video<N>/` | `name`, `dev`; `device` → a parent folder whose `driver` link names the driver |
| `sys/devices/…/block/<disk>/` | `size`, `removable`, `queue/rotational`, `device/model` (a plain folder is fine); `sys/block/<disk>` → link to it |
| `usr/bin/gst-launch-1.0`, `usr/lib/<multiarch>/gstreamer-1.0/libgst*.so`, `usr/lib/<multiarch>/dri/*_drv_video.so` | Empty files |
| `usr/share/misc/pci.ids` | A few lines: the case's vendors and devices |
| `dev/…` | Empty files standing in for the nodes |

`probe.json`: `{"version": "1.28.2" or null, "nvml": {…}, "v4l2": {…},
"units": {"<api> <device> <element>": {"exit", "bytes", "header", "ms",
"stderr"}}}`. Any unit not listed answers exit 1 with `no element "<element>"`
in about 450 ms.

**Cases**

| Case | Machine | Devices and files beyond the common ones | Expected |
| --- | --- | --- | --- |
| `no-gpu` | Rack server: Xeon E-2236 (6 cores, 12 threads; `aes avx avx2`), ASPEED BMC VGA, SATA disks | PCI `0000:03:00.0` class 0x030000, 1a03:2000, driver `ast`, `drm/card0` only (no render node); PCI `0000:00:17.0` class 0x010601 (AHCI, not a GPU); disks `sda` (hdd, via `ata1`), `sdb` (hdd), `sdc` (ssd), `loop0`, `md0`; plugins `x264`, `openh264`; `dev/dri/card0` | GPU listed, "display only"; plan = software encode and decode only; `h264Encoders` = software; `loop0` and `md0` skipped |
| `intel-igpu` | Laptop: Core Ultra 7 155H (16 cores, 22 threads; no AVX-512), Arc iGPU, NPU | PCI `0000:00:02.0` 8086:7d55 `i915`, `card0` + `renderD128`; PCI `0000:00:0b.0` class 0x120000, 8086:7d1d `intel_vpu`, `sys/class/accel/accel0`; `nvme0n1`; plugins `va`, `x264`, `openh264`, `videoparsersbad`; `dri/iHD_drv_video.so`; `dev/dri/{card0,renderD128}`, `dev/accel/accel0`; outcomes: VA H.264, HEVC, AV1 encode and H.264 decode pass | Accelerator `accel0` listed; plan = VA-API ×4 + software; `h264Encoders` = VA-API, software |
| `amd` | Desktop: Ryzen 9 7950X (16 cores, 32 threads; `avx512f`), Radeon RX 7600, Raphael iGPU | PCI `0000:03:00.0` 1002:7480 `amdgpu`, `card0` + `renderD128`, `boot_vga` 1; PCI `0000:03:00.1` class 0x040300 (HDMI audio, not a GPU); PCI `0000:12:00.0` 1002:164e `amdgpu`, `card1` + `renderD129`; `nvme0n1`; `sda` a USB SSD (link through `usb2`, rotational 0); `dri/radeonsi_drv_video.so`; outcomes: AV1 encode passes on `renderD128` only | Two VA-API device groups; `avx512` true; `sda` = ssd over usb |
| `nvidia` | This server: i7-9750H, UHD 630 + GTX 1660 Ti Mobile | PCI `0000:00:02.0` 8086:3e9b `i915`, `card1` + `renderD128`, `boot_vga` 1; PCI `0000:01:00.0` 10de:2191 `nvidia`, `card0` + `renderD129`; `sys/module/nvidia/version` 595.112.07; `proc/driver/nvidia/gpus/0000:01:00.0/information` (`Model`, `Device Minor: 0`); links `libnvidia-ml.so.1` and `libcuda.so.1` → `….595.112.07`, no `libnvidia-encode.so.1` or `libnvcuvid.so.1`; plugins `va`, `nvcodec`, `x264`, `openh264`, `video4linux2`, `videoparsersbad`; `dri/{iHD,i965}_drv_video.so`; disks `nvme0n1`, `sda` (hdd via `ata1`), `dm-0`, `loop0`; `dev/dri/{card0,card1,renderD128,renderD129}`, `dev/{nvidia0,nvidiactl,nvidia-uvm}`; outcomes as measured (§15.8) | Cards and render nodes pair by PCI address; VA-API not tried on `renderD129`; NVENC binds `renderD129`, `nvidiactl`, `nvidia0`, `nvidia-uvm`; NVENC hints name `libnvidia-encode-595` at 595.112.07. In a temporary copy with the module at 595.99.02: GPU unavailable, NVENC and NVML not run. In a copy with `libnvidia-encode.so.1` added: no encode hint |
| `rpi-v4l2` | Raspberry Pi 4 Model B, 64-bit (4 × Cortex-A72, no `aes`) | PCI `0000:01:00.0` class 0x0c0330, 1106:3483 `xhci_hcd` (USB, not a GPU); `sys/class/video4linux/video{10,11,12,18,31}` named `bcm2835-codec-{decode,encode,isp,image_fx,encode_image}`, driver `bcm2835-codec`; `video0` a USB camera, driver `uvcvideo`; `mmcblk0`; plugins `video4linux2`, `x264`, `openh264` under `usr/lib/aarch64-linux-gnu`; `dev/video{0,10,11,12,18,31}`; `probe.json` `v4l2`: all five codec nodes M2M, `video11` encodes `H264`, `video10` decodes `H264`; outcomes: `v4l2h264enc` on `video11` and `v4l2h264dec` on `video10` pass | `gpus` empty; `video0` never inspected; plan = V4L2 H.264 encode on `/dev/video11`, decode on `/dev/video10`, software; `h264Encoders` = V4L2 M2M, software; `mmcblk0` = ssd over mmc |

### 15.10 Tasks

Every task is for the implementer; phase 1 has no UI, so there is no
ui-builder task. Each task ends with `cargo fmt --all -- --check`,
`cargo clippy --locked --all-targets -- -D warnings` and its tests, run as
`lufria` with `TMPDIR=/home/lufria/.cache/rast-tmp`.

| # | Task | Files | Done when | After |
| --- | --- | --- | --- | --- |
| 1 | Fixtures for the five cases | `tests/fixtures/hardware/**`; `src/lib.rs` (`pub mod hardware`) and `src/hardware/mod.rs` holding only this test | `hardware::tests::fixtures_have_the_files_the_readers_need` passes (it also checks that the links are symlinks) | — |
| 2 | Types, CPU, memory input | `src/hardware/{mod,detect}.rs` | `hardware::detect::tests::cpu_from_each_fixture` | 1 |
| 3 | GPUs, names, NVIDIA versions and mismatch | `src/hardware/{gpu,detect}.rs` | `hardware::gpu::tests::{display_controllers_from_each_fixture, cards_and_render_nodes_pair_by_pci_address, names_from_pci_ids_when_present}`, `hardware::detect::tests::nvidia_versions_and_mismatch` | 2 |
| 4 | Accelerators, V4L2 nodes, disks | `src/hardware/{detect,disks}.rs` | `hardware::detect::tests::{accelerators_from_sysfs, v4l2_nodes_mark_cameras}`, `hardware::disks::tests::kinds_and_transports_from_each_fixture` | 2 |
| 5 | Inventory, userspace, fingerprint; `rast hardware inventory` | `src/hardware/detect.rs`, `src/main.rs` | `hardware::detect::tests::{inventory_reads_every_fixture, fingerprint_follows_drivers_and_userspace}`; on this server the command shows `card1`/`renderD128` for 0000:00:02.0 and `card0`/`renderD129` for 0000:01:00.0 | 3, 4 |
| 6 | Test plan, unit argv, output check, failures, hints, summary | `src/hardware/video.rs` | `hardware::video::tests::{plan_for_each_fixture, unit_argv_is_fixed, output_check_finds_sequence_headers, failures_are_classified, hints_name_the_missing_userspace, summary_follows_the_broker_order}` | 5 |
| 7 | NVML and V4L2 in units; `rast hardware nvml`, `rast hardware v4l2` | `src/hardware/inspect.rs`, `src/main.rs` | `hardware::inspect::tests::{missing_nvml_reads_as_not_installed, bus_ids_are_normalised, v4l2_ioctl_numbers_and_fourccs}`; the ignored `nvml_on_this_server` passes by hand | 2 |
| 8 | The probe; `rast hardware probe` | `src/hardware/probe.rs`, `src/main.rs` | `hardware::probe::tests::{fake_probe_for_each_fixture, budget_skips_the_rest, device_nodes_must_be_character_devices, one_probe_at_a_time}`; the ignored `live_probe_on_this_server` passes as root | 6, 7 |
| 9 | Helper op, status version, client, status line | `src/terminal/{mod,helper,unit}.rs` | `terminal::tests::requests_are_strict` (new good and bad cases), `terminal::helper::tests::{hardware_probe_over_the_socket, sandbox_helpers_refuse_hardware}`, the `terminal::unit` status-line test | 8 |
| 10 | `Hardware` service: cache, start, scan, Rescan, events | `src/hardware/mod.rs`, `src/state.rs`, `src/main.rs` | `hardware::tests::{helper_off_reports_the_inventory, old_helper_asks_for_a_restart, probe_is_cached_by_fingerprint, rescan_ignores_the_cache, one_scan_at_a_time}` against a fake helper on a temporary socket | 9 |
| 11 | API routes, reserved segment, audit | `src/api/{hardware,mod}.rs`, `src/packages/manifest.rs` | `tests/api_e2e.rs::hardware_is_for_administrators_and_rescan_needs_csrf` (sets `RAST_TERMINAL_SOCKET` to the same absent path as the terminal test); the manifest test refuses `/api/hardware` | 10 |
| 12 | Docs | `docs/API.md`, `docs/TERMINAL.md`, `docs/ARCHITECTURE.md` (code map), `CHANGELOG.md` (`[Unreleased]` → Added), this section's status | Coordinator review | 11 |
| 13 | Live check on this server | — (coordinator) | §15.11 matches. `sudo /usr/local/bin/rast hardware probe` after a deploy; `GET /api/hardware` only after the helper restart, with the maintainer's OK | 12 |

The code differs from the plan in three places, and the code is the
reference. `HardwareAction::Probe {}` keeps the wire form `{"do":"probe"}`.
A helper failure reports as `failed` and is not cached; only `done` and
`no-tool` probes are stored. Rescan answers right after queueing the scan,
with `scanning: true`.

### 15.11 Live check on this server

| Device | API | Test | Expected |
| --- | --- | --- | --- |
| `renderD128`, 0000:00:02.0, UHD 630, `card1` | VA-API | H.264 encode | confirmed, `vah264enc` |
| | | HEVC encode | confirmed, `vah265enc` |
| | | AV1 encode | `missing-element`, no hint (Gen 9 has no AV1 encoder) |
| | | H.264 decode | confirmed, `vah264dec` |
| `renderD129`, 0000:01:00.0, GTX 1660 Ti, `card0` | NVENC | H.264, HEVC, AV1 encode | `missing-element`; hint `libnvidia-encode-595` at 595.112.07 (it is not installed system-wide) |
| | NVDEC | H.264 decode | `missing-element`; hint `libnvidia-decode-595` |
| | NVML | — | name, driver 595.112.07, CUDA 13.2, 6 GiB, 0 encoder sessions; `mismatch: false` |
| cpu | software | H.264 encode, decode | confirmed, `x264enc` and `openh264dec` (`avdec_h264` is absent) |

Also: no accelerators, no V4L2 nodes; disks `nvme0n1` (nvme, 256 GB) and
`sda` (hdd over sata, 1 TB), with `dm-0` and the loops skipped;
`h264Encoders` = VA-API, software; about 22 s and 17 units; no
`rast-hwprobe-*` unit left afterwards (`systemctl list-units
'rast-hwprobe-*'`).

### 15.12 Security notes for the reviewer

- `rast.service` is unchanged: `PrivateDevices`, `NoNewPrivileges`,
  `RestrictNamespaces`, `MemoryMax=1G` and the address families stay. It
  gains reads of `/sys` and `/proc` files it could already read.
- The helper already runs any command as root for `rast.service` (`run`),
  so the new op does not widen what a compromised `rast.service` can do.
  It exists so probe work is never a shell string, takes no input, and
  runs with less privilege than `run`.
- The root helper opens no device and loads no vendor library. GStreamer,
  NVML and the V4L2 ioctls run in transient units: `DynamicUser`, no
  network (`PrivateNetwork`, `IPAddressDeny=any`, `AF_UNIX` only),
  `PrivateDevices` with only the bound nodes, an empty capability set, a
  read-only system, no home, no core dumps, memory, task and time limits,
  `--collect`.
- Device paths come from the helper's own sysfs read, match fixed name
  patterns, and must be character devices with the expected major and
  `rdev` (`lstat`, no links). `DevCheck::Fixture`, the only check that
  accepts regular files, exists only in test builds.
- Pipelines and unit properties come from fixed templates; element names
  come from fixed lists. `systemd-run` and `gst-launch-1.0` are called by
  absolute path, without a shell. `LD_LIBRARY_PATH` is set only for NVENC
  units, only to RAST's checked folder (§17.18.7); GStreamer
  loads system plugins only (`GST_PLUGIN_PATH*` empty) with a fresh
  registry per unit.
- Bounds: one probe at a time, ≤ 48 units, 120 s per probe, 15 s per unit;
  stdout counted with 64 KiB kept, stderr 64 KiB kept, `error` ≤ 240
  characters.
- `GET` is for administrators; `POST` needs an administrator and the CSRF
  token (the protected router's middleware), is audited
  (`hardware.rescan`), and starts at most one scan. Events are
  administrator-scoped.
- The report holds no serial numbers, GPU UUIDs, MAC addresses or URLs.
  The sysfs readers never touch `config`, `rom`, `resource*`, `reset`,
  `remove` or `rescan`. Logs record counts and durations only.
- `HOST_API_SEGMENTS` gains `hardware`: a stricter manifest check. No
  catalog package uses that prefix.
- No new crate, port, file or schema. The cache is one `settings` row.

### 15.13 Open questions

| # | Question | Plan's default |
| --- | --- | --- |
| 1 | The Rescan button: with phase 3's Control Panel → Hardware page, or a small page earlier? | Phase 3 (ui-builder then; calm tiles, details on their own page) |
| 2 | Production's helper must restart (open root shells end) before `GET /api/hardware` shows codecs; until then `helper-old`. | Ask the maintainer; the live check uses `sudo rast hardware probe` |
| 3 | NVENC here stays unconfirmed without `libnvidia-encode-595` at 595.112.07. apt's candidate may move the driver too (§2.1). Install it, with a restart, or leave it reported? | Leave it reported |
| 4 | GStreamer only; ffmpeg is neither used nor reported. | Yes |
| 5 | Platform GPUs (the Pi's `v3d`, Arm Mali, Jetson) are left out of `gpus[]`, which lists PCI display controllers as the plan says. List them with `bus: "platform"`? | Leave out in phase 1 |
| 6 | Memory comes from sysinfo, the one input without a root path, or from `<root>/proc/meminfo`? | sysinfo, as the plan says |
| 7 | Codecs: H.264, HEVC, AV1 encode and H.264 decode. Add VP9, or HEVC/AV1 decode? | No |
| 8 | Pi: whether `v4l2h264enc` needs `/dev/dma_heap/*` inside a unit is unverified (no Pi here). A Pi 5 has no H.264 encoder and reports the CPU path. | Verify on a Pi before release notes say "Raspberry Pi" |
| 9 | Phase 3: a Rescan while sessions hold encoder leases would disturb them. | The broker skips leased devices or waits; decided in phase 3 |

## 16. Phase 2 plan: live GPU metrics

Status: built 2026-12-06 on branch `feat/gpu-metrics` (from main a0f3fe9),
tasks 1-13: readers, PMU and NVML (b7b8d26), the metrics unit, helper op,
sampler, snapshot and history (acb0b14), the GPU panel (d2bbb17) and the docs
(task 13, uncommitted when written). Rollout and the live check (task 14,
§16.14, §16.15) are still open, and AMD and Intel xe are verified on
fixtures only. The text below is the plan; "Differences from the plan" at the
end of this section lists where the code differs. Phase 2 gives Resource Monitor a GPU panel: per GPU
its load, video engine load, video memory, temperature, power and clock,
updated with every `monitor` sample, and `metric=gpu` in the history
endpoint. Servers without a GPU show no panel. Phase 2 adds no host API, no
schema, no `rast.toml` key and no crate.

### 16.1 Decisions

| Question | Decision |
| --- | --- |
| Where privileged reads run | One long-lived transient unit, `rast-gpu-metrics.service`, that the root helper starts from a fixed template (option a). NVML needs `/dev/nvidia*`; the i915/xe PMU needs `CAP_PERFMON` (`perf_event_paranoid` is 4 here). `rast.service` keeps `PrivateDevices` and its empty capability set (option c rejected: it weakens a check). The root helper loads no vendor library and opens no device (option b rejected). |
| What RAST reads itself | Every `/sys` and `/proc` value that needs no privilege and wakes no GPU: each GPU's runtime power state, AMD's load, VRAM, hwmon temperature and power, Intel's clock, NVIDIA's RTD3 mode. A server with AMD GPUs only never needs the unit or the helper. |
| How samples reach RAST | The unit writes `sample.json` atomically into its own `RuntimeDirectory` (0700, its dynamic user). Each tick RAST asks the helper `{"op":"hardware","action":{"do":"metrics","intervalSecs":5}}`; the helper starts or adopts the unit, reads and validates the file, and answers with it. Nothing of the unit is reachable by the `rast` user, and the unit never gets the `rast` group. |
| Cost per tick | One helper round trip and one file read of at most 64 KiB, the same class as App Center's 5 s `status` poll; `systemctl` runs only when the sample is missing, old or from another device set. |
| Interval | `monitor_interval_secs` (default 5 s) for RAST's GPU task, and for the unit as `intervalSecs` (clamped to 1–60). PMU loads average the whole interval; NVML and AMD give the driver's own short window. A value in a snapshot is at most two intervals old. |
| Sleeping GPUs | Never woken. `power/runtime_status` is read first; `suspended` gives `asleep` and nothing else is read. Measured here (§16.4): NVML's init, handle lookup and shutdown each wake the GTX 1660 Ti from D3cold, and one query every 5 s keeps it awake, while it sleeps about 16 s after the last call. So a GPU that reads idle twice rests unread for 30 s. |
| NVML | Bound in RAST's own binary over `libc` (`dlopen`, as §15.6), loaded only in the unit, lazily, when an NVIDIA GPU is already awake. Kept open until the unit stops (holding it open lets fine-grained RTD3 sleep; shutting it down wakes the GPU). Handles by PCI bus id, cached. Nine more functions (§16.3). `nvml-wrapper` stays out for the reasons in §15.6. |
| Intel engine load | Counting events on the `i915`, `i915_<addr>` or `xe_<addr>` PMU through `perf_event_open`, opened at unit start with `CAP_PERFMON`; the unit then drops every capability before it loads NVML or writes a sample. `intel_gpu_top -J` is not used: not installed here, needs the same privilege, and adds a parser for another program's output. Intel's clock comes from sysfs. |
| Cache | RAST's GPU task fills a cache and the history; `Monitor::sample()` copies the cache and does no I/O. |
| History | A ring of 720 points per GPU (1 h at 5 s) beside `SampleHistory`, in memory as today. `metric=gpu` answers every GPU, or one with `device=gpuN`. |
| Exposure | Every account with Resource Monitor access sees the values. Administrators also see the PCI address, the model and what the helper needs; other accounts see labels such as "NVIDIA GPU" (§16.9). |
| UI | A GPU section in Resource Monitor: one calm card per GPU, hidden when there is none. No desktop widget in phase 2. |
| Which GPUs | PCI display controllers driven by `nvidia`, `amdgpu`, `i915` or `xe`. Display-only controllers (BMC VGA), `nouveau`, `radeon` and virtual GPUs (`virtio_gpu`, `qxl`, `bochs`) are left out. |
| Helper version | `HARDWARE_VERSION` 1 → 2. The probe needs ≥ 1 and metrics ≥ 2, so a phase-1 helper keeps confirming codecs. NVIDIA and Intel load start after `rast-terminal.service` restarts (open root shells end). |

### 16.2 Module layout

| File | Does | Runs in |
| --- | --- | --- |
| `src/hardware/readings.rs` | `GpuReading`; the readers that need no privilege, under a root path: runtime PM, NVIDIA's RTD3 mode, AMD, Intel clock (i915, xe), hwmon temperature and power | `rast.service`, the unit |
| `src/hardware/watch.rs` | The sleep policy of §16.4 as a pure state machine | `rast.service` (AMD), the unit (NVIDIA) |
| `src/hardware/pmu.rs` | PMU discovery and event parsing under a root path; counters through `perf_event_open` behind a `Pmu` trait; busy % from deltas | the unit |
| `src/hardware/nvml.rs` | The `Library` wrapper and `symbol!` macro moved out of `inspect.rs` (whose report keeps using them); the metrics session behind an `NvmlApi` trait | the unit (and the probe's `nvml` unit) |
| `src/hardware/metrics_unit.rs` | `rast hardware metrics --interval N`: the unit's loop, the capability drop, the sample file | the unit |
| `src/hardware/metrics.rs` | `MetricsSample` (the file's and the answer's shape, with its bounds); the helper's side: device set, unit argv, start or adopt, relay | the helper |
| `src/monitor/gpu.rs` | `GpuSampler`: task, helper state, merge, ids and labels, cache, history, the snapshot's and history's JSON | `rast.service` |
| `src/monitor/mod.rs`, `src/api/monitor.rs`, `src/api/events.rs` | `gpus` and the `gpu` component in the snapshot; `MonitorView` redaction; `metric=gpu` | `rast.service` |
| `frontend/src/apps/monitor/gpu.ts` | Pure view helpers: card text, series per GPU, history parsing | browser |
| `frontend/src/apps/monitor/index.ts`, `frontend/src/styles/apps.css`, `frontend/src/core/icons.ts`, `frontend/src/core/types.ts` | The GPU section | browser |

As in phase 1, every reader takes a root path: `/` in production, a fixture
in tests. `rast hardware metrics` is dispatched before the configuration is
loaded, like the other `rast hardware` commands, and refuses to run unless
`/proc/self/cgroup` is exactly `0::/system.slice/rast-gpu-metrics.service`
(`in_metrics_unit()`, like `in_probe_unit()`).

### 16.3 What is read

The power state comes first, for every GPU, in RAST and in the unit:
`sys/bus/pci/devices/<addr>/power/runtime_status` (`active`, `suspended`,
…) and `power/control` (`auto` means runtime PM is on). For NVIDIA also
`proc/driver/nvidia/gpus/<addr>/power`, line `Runtime D3 status`
(`Enabled (fine-grained)` here). None of these wakes the GPU (checked).

Sysfs paths below are relative to the GPU's PCI folder,
`sys/bus/pci/devices/<addr>/`, the folder phase 1 reads.

| Value | NVIDIA (`nvidia`), in the unit | AMD (`amdgpu`), in RAST | Intel (`i915`, `xe`) |
| --- | --- | --- | --- |
| Load | `nvmlDeviceGetUtilizationRates` `.gpu` | `gpu_busy_percent` | Unit, PMU: the busiest render or compute engine (i915 `rcs<N>-busy`, `ccs<N>-busy` as Δns/Δt; xe `engine-active-ticks`/`engine-total-ticks` for classes render 0 and compute 4) |
| Encoder | `nvmlDeviceGetEncoderUtilization`; the decoder (`nvmlDeviceGetDecoderUtilization`) goes to `decoderPercent` | `vcn_busy_percent` where the kernel has that file (not verified on hardware), else null | Unit, PMU: the busiest video engine (i915 `vcs<N>-busy`; xe class video-decode 2), which encode and decode share |
| Engines | — | — | `render`, `video`, `videoEnhance` (`vecs<N>`, xe class 3), `copy` (`bcs<N>`, xe class 1) |
| VRAM used, total | `nvmlDeviceGetMemoryInfo_v2` (its `used` leaves out reserved memory, as nvidia-smi shows), else `nvmlDeviceGetMemoryInfo` | `mem_info_vram_used`, `mem_info_vram_total` | Integrated (at `0000:00:02.0`): none, `memoryShared: true`. Discrete: null in phase 2 |
| Temperature | `nvmlDeviceGetTemperature(…, NVML_TEMPERATURE_GPU)`, else `nvmlDeviceGetTemperatureV` | hwmon `temp<N>_input` labelled `edge`, else `temp1_input` (m°C) | Integrated GPUs have no temperature sensor: null. The CPU package's temperature is not shown as the GPU's. Discrete Arc: hwmon `temp<N>_input` labelled `pkg` where the kernel offers it |
| Power | `nvmlDeviceGetPowerUsage` (mW) | hwmon `power1_input`, else `power1_average` (µW) | Discrete: hwmon Δ`energy1_input`/Δt (µJ). Integrated: null |
| Clock | `nvmlDeviceGetClockInfo(…, NVML_CLOCK_GRAPHICS)` | hwmon `freq1_input` (Hz) | In RAST: i915 `drm/card<N>/gt_act_freq_mhz`, xe `tile0/gt0/freq0/act_freq` |
| Encoder sessions | `nvmlDeviceGetEncoderStats` (bound in phase 1) | — | — |

- hwmon is the device's own `hwmon/hwmon*/` folder, never
  `/sys/class/hwmon` by number. Files are capped at 64 KiB and parsed
  as integers; percentages are clamped to 0–100.
- Intel's `rc6_residency_ms` in sysfs is not read: by the driver's source,
  i915 takes a runtime-PM reference to read it, which would keep a
  headless iGPU awake. `gt_act_freq_mhz` and the PMU take none (also by
  the source; unverified here, where the iGPU never suspends).
- **NVML functions** added, all exported by 595.112.07 here:
  `nvmlDeviceGetHandleByPciBusId_v2`, `nvmlDeviceGetUtilizationRates`,
  `nvmlDeviceGetEncoderUtilization`, `nvmlDeviceGetDecoderUtilization`,
  `nvmlDeviceGetMemoryInfo_v2`, `nvmlDeviceGetTemperature`,
  `nvmlDeviceGetTemperatureV`, `nvmlDeviceGetPowerUsage`,
  `nvmlDeviceGetClockInfo`. Reused: `nvmlInit_v2`, `nvmlErrorString`,
  `nvmlDeviceGetMemoryInfo`, `nvmlDeviceGetEncoderStats`. Versioned
  structs carry `sizeof | version << 24` (`NVML_STRUCT_VERSION`):
  `nvmlMemory_v2_t` {version, total, reserved, free, used} is 40 bytes,
  version 2; `nvmlTemperature_v1_t` {version, sensorType, temperature} is
  12 bytes, version 1. A test pins both sizes.
- **When the driver lacks one:** a missing symbol leaves its field null. A
  call answering `NVML_ERROR_NOT_SUPPORTED` (3) leaves its field null
  without an error (laptop parts often lack power readings; this one has
  them). `NVML_ERROR_GPU_IS_LOST` (15) makes the GPU `unavailable` ("the
  GPU fell off the bus"). Any other code leaves the field null and sets
  the GPU's `error` to the first such message. A missing library or a
  version mismatch (18) gives every NVIDIA GPU `unavailable` with phase 1's
  wording.
- **PMU discovery** under `sys/bus/event_source/devices/`: `i915` is the
  integrated i915 GPU; other i915 GPUs are `i915_<addr>` and xe GPUs
  `xe_<addr>`, with `:` replaced by `_` (`i915_0000_03_00.0`). Read
  `type` (u32), `cpumask` (the first CPU), `format/*` (`<term>` →
  `config:<lo>-<hi>`) and `events/*` (comma-separated `<term>=<value>`).
  The config is built from the format's bit ranges, as `perf` does. i915
  writes `config=0x2000` (here: `rcs0-busy` 0x0, `vcs0-busy` 0x2000,
  `vecs0-busy` 0x3000, format `i915_eventid` = `config:0-20`). xe takes
  `event`, `gt`, `engine_class` and `engine_instance` terms; the unit tries
  gt 0 and instances 0–7 per class, and keeps those the kernel opens.
- **Counters:** `perf_event_attr` of 64 bytes (`PERF_ATTR_SIZE_VER0`):
  `type`, `config`, no sampling, `read_format` 0; `pid` −1, `cpu` = the
  first of `cpumask`, `PERF_FLAG_FD_CLOEXEC`; one 8-byte `read` per
  counter; at most 32 counters per GPU. Through `libc::syscall`, no crate.
  Busy % = Δcounter (ns) ÷ Δmonotonic time; a counter that goes backwards
  reads 0 for that interval.
- **Checked on this server**, 2026-12-06: `perf stat -a` counted
  `i915/rcs0-busy/`, `vcs0-busy`, `vecs0-busy` and `rc6-residency` as root
  (idle: 0 ns busy, 100 % in RC6), and in a unit with `DynamicUser`,
  `NoNewPrivileges`, only `CAP_PERFMON`, `SystemCallFilter=@system-service
  perf_event_open`, `MemoryDenyWriteExecute`, `PrivateDevices` and
  `PrivateNetwork`. The same unit without the capability was refused.
  `nvidia-smi` in a unit with §16.5's sandbox (`DynamicUser`, only the two
  nodes, no capabilities, no network, `@system-service`,
  `MemoryDenyWriteExecute`, `MemoryMax=96M`, `TasksMax=16`) read 0 % GPU, 0 % encoder,
  0 % decoder, 1 / 6144 MiB, 47 °C, 17.37 W and 1455 MHz. No unit was left
  over, and the NVIDIA GPU went back to `suspended` each time.

### 16.4 Keeping GPUs asleep

This server's NVIDIA GPU sits in D3cold (`runtime_status` `suspended`,
`DynamicPowerManagement: 2`, `Runtime D3 status: Enabled (fine-grained)`)
whenever nothing uses it. Measured on 2026-12-06 with a script holding
NVML:

| Step | `runtime_status` |
| --- | --- |
| `nvmlInit_v2` while asleep | `active` after 1.6 s: woken |
| NVML held open, no calls, 30 s | `suspended` again |
| `nvmlDeviceGetHandleByPciBusId_v2` | `active`: woken |
| `nvmlDeviceGetUtilizationRates` every 5 s for 40 s | `active` throughout (0 % load) |
| No calls for 30 s, NVML still open | `suspended` |
| `nvmlShutdown` | `active`: woken; `suspended` about 22 s later |
| After one `nvidia-smi` | `suspended` again after about 16 s |
| Reading `runtime_status` and `/proc/driver/nvidia/gpus/<addr>/{power,information}` | stays `suspended` |

A naive 5 s poll would therefore keep the card awake around the clock (it
draws about 17 W awake and idle). By the driver's source, AMD's sysfs
reads take a runtime-PM reference the same way, with a 5 s autosuspend
delay (no AMD GPU here to measure). `watch.rs`
applies one policy to every GPU whose reads can wake it: NVIDIA through
NVML, AMD through sysfs. Intel's PMU counters and `gt_act_freq_mhz` take no
reference, so Intel GPUs are read every tick.

| State | Each tick | Next |
| --- | --- | --- |
| `reading` | read | two idle reads in a row (load ≤ 2 % and video engine ≤ 2 %) → `resting`; a busy read resets the count |
| `resting` | not read; shown as `idle` | `suspended` → `asleep`; still `active` after 30 s → `held`, read at once |
| `held` | read (someone else keeps it awake: a display, a CUDA program, an encode) | after 5 min in `held`, two idle reads → `resting` again |
| `asleep` | not read | `active` again (woken by someone else) → `reading`, read at once |

- From any state, `suspended` → `asleep`.
- Without runtime PM (`power/control` `on`, or NVIDIA's `Runtime D3
  status: Disabled`) the policy is off: read every tick.
- 30 s is about twice this card's idle delay and six times amdgpu's.
- **NVML session:** opened the first time the policy wants to read an
  NVIDIA GPU that is `active`, so opening never wakes it; handles are
  looked up then and cached. It stays open until the unit stops. With
  coarse-grained RTD3 (`Enabled (coarse-grained)`) an open client may keep
  the GPU awake, so the unit then shuts NVML down once every NVIDIA GPU is
  `resting` or `asleep`, and opens it again only when one is `active`
  (unverified: this server is fine-grained).
- **Trade-off:** an idle GPU shows "Idle" while it rests, and load that
  starts during a rest shows up to 30 s late, unless the GPU slept and was
  woken (then at the next tick). A read that races a suspend wakes the GPU
  once; two idle reads later it rests again.

### 16.5 The metrics unit

One unit at a time, `rast-gpu-metrics.service`, started by the helper with
`systemd-run` by its absolute path. It runs RAST's own binary: the helper's
`/proc/self/exe` (the file now at that path after an in-place deploy),
checked as in §15.6 (root-owned, not writable by group or others, every
parent folder likewise).

```
/usr/bin/systemd-run --quiet --unit=rast-gpu-metrics --description="RAST GPU metrics"
  --service-type=exec --expand-environment=no
  -p <each property below>
  --setenv=LANG=C.UTF-8
  -- <rast> hardware metrics --interval=<n>
```

| Property | Value | Why |
| --- | --- | --- |
| `User`, `Group` | `rast-gpu-metrics` | A fixed system user the helper creates (or adopts) with the code that makes `rast-app-<id>` users (`useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment "RAST GPU metrics"`). Adopted only when it is what the helper would have made: that comment, exactly the `nologin` shell, its own primary group and no other, a system uid that is not 0 and not RAST's. `DynamicUser` is not used (§16.18) |
| `RemoveIPC`, `RestrictSUIDSGID` | `yes` | What `DynamicUser` implied, kept explicit |
| `BindsTo`, `After` | the helper's peer unit (`rast.service`) | Stops with RAST. RAST's first request after it starts again starts the unit from the new binary |
| `Restart`, `RestartSec`, `RestartSteps`, `RestartMaxDelaySec`, `StartLimitIntervalSec` | `on-failure`, `5s`, `6`, `300s`, `0` | A crash restarts with backoff up to 5 min |
| `RuntimeDirectory`, `RuntimeDirectoryMode` | `rast-gpu-metrics`, `0700` | `/run/rast-gpu-metrics/sample.json` (0600): owned by the unit's user, readable by it and root only; removed when the unit stops |
| `PrivateNetwork`, `IPAddressDeny`, `RestrictAddressFamilies` | `yes`, `any`, `AF_UNIX` | No network (as the probe's units) |
| `PrivateDevices`, `BindPaths`, `DeviceAllow` | `yes`; `/dev/nvidiactl` and `/dev/nvidia<minor>` of each usable NVIDIA GPU, `rw` | NVML only. No `/dev/dri`, no `nvidia-uvm`, no `nvidia-modeset`. Each node passes `DevCheck::Real` (§15.5: character device, major 195, no link) |
| `CapabilityBoundingSet`, `AmbientCapabilities` | Both empty; both `CAP_PERFMON` only when an Intel PMU is used and `perf_event_paranoid` > 0 | The unit opens its counters, then clears its permitted, effective, inheritable and ambient sets (`capset`, `PR_CAP_AMBIENT_CLEAR_ALL`) and checks `CapEff`, `CapPrm`, `CapInh` and `CapAmb` are 0 before it loads NVML or writes a sample. `capset` and the ambient clear change only the calling thread, so the drop runs only while `/proc/self/task` holds exactly one entry (before and after it) and reads the caps back from `/proc/self/task/<tid>/status`; with a second thread it refuses and the unit exits 1. `main()` handles `hardware metrics` before it builds the tokio runtime or sets up logging, so no thread exists until the drop is done. Open counters keep working; new ones are refused |
| `NoNewPrivileges` | `yes` | |
| `ProtectSystem`, `ProtectHome`, `PrivateTmp` | `strict`, `yes`, `yes` | Read-only system |
| `InaccessiblePaths` | `-<data_dir> -<storage_dir> -/etc/rast -/run/rast -/run/rast-terminal -/run/rast-apps -/run/docker.sock -/var/run/docker.sock` | RAST's data, people's files, settings, the helper and Docker, out of sight (paths from the helper's own settings, as for app units) |
| `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname` | `yes` | `/sys` and `/proc/sys` become read-only, which is enough |
| `ProtectProc` | `invisible` | `ProcSubset=pid` stays off: NVML reads `/proc/driver/nvidia` |
| `RestrictNamespaces`, `RestrictRealtime`, `LockPersonality`, `MemoryDenyWriteExecute` | `yes` | NVML runs with all four (checked) |
| `SystemCallArchitectures`, `SystemCallFilter`, `SystemCallErrorNumber` | `native`; `@system-service`, plus `perf_event_open` only with a PMU; `EPERM` | `perf_event_open` is otherwise only in `@debug`. `capset` and `prctl` are in `@system-service` |
| `LimitCORE`, `UMask` | `0`, `0077` | `sample.json` is 0600 |
| `MemoryHigh`, `MemoryMax`, `TasksMax`, `CPUWeight` | `64M`, `96M`, `16`, `20` | `nvidia-smi` ran within `96M` and 16 tasks; the live check records the unit's RSS |
| `StandardOutput`, `StandardError`, `SyslogIdentifier`, `LogRateLimitIntervalSec`, `LogRateLimitBurst` | `null`, `journal`, `rast-gpu-metrics`, `60s`, `10` | Errors are logged once per change, never per tick; no values in the journal |

The unit's loop:

1. Read its GPUs from sysfs (`gpu::read("/")`): NVIDIA GPUs whose node is
   present in the unit, Intel GPUs with a PMU.
2. Open the PMU counters, then drop every capability.
3. Every interval, on the monotonic clock: Intel counters → percents;
   NVIDIA GPUs through the policy, then NVML.
4. Write `sample.json.tmp` (0600) and rename it over `sample.json`.

- A counter that fails to read (`ENODEV`, the device was unbound) ends the
  unit with exit 75; systemd restarts it and the counters open again.
- The unit samples the GPUs it found at start. When the helper's device
  set changes (§16.6), the helper restarts it.

### 16.6 The helper request

```
→ {"op":"hardware","action":{"do":"metrics","intervalSecs":5}}
← {"ok":true,"format":1,"unit":"running","restarts":0,"message":null,"sample":{…}}
← {"ok":true,"format":1,"unit":"not-needed","restarts":0,"message":null,"sample":null}
← {"ok":true,"format":1,"unit":"failed","restarts":6,"message":"<last journal line>","sample":null}
← {"ok":false,"code":"unsupported","message":"GPU metrics come from the root helper"}
```

- `HardwareAction::Metrics { interval_secs: MetricsInterval }` (wire name
  `intervalSecs`): a checked integer 1–60, so a bad value does not parse.
  `deny_unknown_fields` stays: a request naming a device, path, unit, PMU
  or command is malformed.
- `HARDWARE_VERSION` = 2, with `HARDWARE_PROBE_SINCE` = 1 and
  `HARDWARE_METRICS_SINCE` = 2. RAST's probe asks for ≥ 1, as before, so a
  phase-1 helper still confirms codecs; the GPU sampler asks for ≥ 2.
- `rast terminal status` adds "reads GPU load", or "GPU load after `sudo
  systemctl restart rast-terminal.service`".
- `Launcher::gpu_metrics()` refuses by default (`unsupported`); only
  `HostLauncher` serves it, so the Docker worker's sandbox helper refuses.
- `TerminalClient::gpu_metrics(interval)` waits 10 s for one answer line of
  at most 128 KiB. The probe keeps its 140 s.
- `unit` is one of `not-needed`, `starting`, `running`, `stale` (the sample
  is older than three intervals), `restarting` (systemd's backoff),
  `failed` (with the last journal line).

The helper's work per request:

1. **Device set:** the NVIDIA nodes and Intel PMUs from its own sysfs read
   (phase 1's readers, root `/`), kept for 60 s. Empty → `not-needed`, and
   a running unit is stopped.
2. **Read the sample:** open `/run/rast-gpu-metrics` with `O_DIRECTORY |
   O_NOFOLLOW`, then `sample.json` below it with `O_NOFOLLOW | O_NONBLOCK`;
   the folder and the file must belong to the uid of the adopted
   `rast-gpu-metrics` user (no such user: nothing to read; any other owner:
   refused); `fstat` must show a regular file; read at most 64 KiB. Parse it into
   `MetricsSample` (unknown fields refused; the bounds of §16.8; PCI
   addresses must be GPUs in the helper's own list) and serialize that
   struct again for the answer. The file's text never appears in a message
   or a log.
3. **Fresh** (`ts` within three intervals), the same device set and the
   same interval → `running` with the sample, without `systemctl`.
4. **Otherwise** `systemctl show rast-gpu-metrics.service -p
   ActiveState,SubState,NRestarts,ExecMainStatus`. Not loaded, inactive
   or failed → `reset-failed`, then start, at most one start per 30 s.
   Active with another device set or interval, or no new sample for 60 s →
   stop, then start. `activating`/`auto-restart` → `restarting`. Journal
   lines through `journalctl -u rast-gpu-metrics -n 3 -o cat --no-pager`,
   cleaned like App Center's (no control characters, ≤ 240 characters).
5. One metrics request at a time (a mutex); it never waits for a running
   probe.

After a helper restart, a running unit with a fresh sample of the same
devices and interval is adopted, not restarted.

### 16.7 RAST's GPU sampler

- `Monitor` holds `gpu: Arc<GpuSampler>`. `rast::monitor::gpu::spawn(state)`
  starts its task in `serve()`, beside `rast::hardware::spawn`. Tests that
  build an `AppState` start no task; their snapshots carry `gpus: []`.
- **Each tick** (`monitor_interval_secs`):
  1. Take the inventory from `state.hardware` (new
     `Hardware::inventory()`, which reads it when missing) and pick the
     panel's GPUs (§16.1).
  2. Read sysfs in `spawn_blocking`, AMD through the policy. A read that
     has not returned after 2 s makes its GPU `unavailable` ("the driver
     did not answer"); that GPU is skipped until the stuck read returns,
     so a hung driver never holds two threads.
  3. When the panel has a usable NVIDIA GPU or an Intel GPU with a PMU,
     ask the helper: `status` at most every 30 s (for `hardware`), then
     `metrics`.
  4. Merge by PCI address: the unit's values win for NVML and PMU fields,
     sysfs fills the rest. Store the result and push one history point
     per GPU.
- **Without the unit**, `needs` says why: `helper` ("turn on the root
  helper: `sudo rast terminal enable`"), `helper-restart` ("restart
  rast-terminal.service to read NVIDIA and Intel load; open root shells
  end"), or `unit` (the helper's message, e.g. the unit failed). AMD keeps
  every value, Intel keeps its clock, NVIDIA keeps `asleep`/`awake` and its
  VRAM total.
- **Ids** are `gpu0`, `gpu1`, … in PCI address order.
- **Labels** are the inventory's model, shortened: the text in brackets of
  a `pci.ids` name, its first alternative before `/`, the vendor's name
  dropped, at most 40 characters, else "<Vendor> GPU".
  "CoffeeLake-H GT2 [UHD Graphics 630]" → "UHD Graphics 630";
  "NVIDIA GeForce GTX 1660 Ti" → "GeForce GTX 1660 Ti";
  "Navi 33 [Radeon RX 7600/7600 XT/…]" → "Radeon RX 7600".
- **VRAM total of a sleeping NVIDIA GPU:** its last reading in this run,
  else the probe's NVML `memoryTotalBytes` (new
  `Hardware::nvml_memory_total(pci)`).
- **`components`** gains `{"id":"gpu","name":"GPU metrics",…}` when the
  panel has GPUs: `ok` with "2 GPUs", or `warning` with the `needs`
  message. Without GPUs it is left out.
- **History:** `GpuHistory` keeps a `VecDeque<GpuPoint>` of 720
  (`HISTORY_CAPACITY`) per id, for at most 16 GPUs. `GpuPoint {ts, state,
  load, encoder, memory_used, temperature, power}` with `Option`s, about
  64 bytes: 92 KB for two GPUs. A GPU that leaves the inventory loses its
  ring.

### 16.8 Data shapes and API

**Sample** (`sample.json`, and `sample` in the helper's answer). Values are
illustrative:

```json
{
  "format": 1,
  "ts": 1796529600000,
  "intervalSecs": 5,
  "devices": { "nvidia": ["/dev/nvidiactl", "/dev/nvidia0"], "pmus": ["i915"] },
  "gpus": [
    {
      "pciAddress": "0000:00:02.0", "source": "pmu", "state": "awake",
      "loadPercent": 4.1, "encoderPercent": 0.0, "decoderPercent": null,
      "engines": { "render": 4.1, "video": 0.0, "videoEnhance": 0.0, "copy": 0.0 },
      "memoryUsedBytes": null, "memoryTotalBytes": null,
      "temperatureC": null, "powerWatts": null, "clockMhz": null, "error": null
    },
    {
      "pciAddress": "0000:01:00.0", "source": "nvml", "state": "asleep",
      "loadPercent": null, "encoderPercent": null, "decoderPercent": null, "engines": null,
      "memoryUsedBytes": null, "memoryTotalBytes": null,
      "temperatureC": null, "powerWatts": null, "clockMhz": null, "error": null
    }
  ]
}
```

Bounds, checked by the helper and again by RAST on the same struct: at
most 16 GPUs and 8 device paths; `state` is `awake`, `idle`, `asleep` or
`unavailable`; `source` is `nvml` or `pmu`; percentages finite and 0–100;
temperature −40–150 °C; power 0–2000 W; bytes ≤ 2^50; clock ≤ 10 000 MHz;
`error` ≤ 240 characters without control characters. Anything else refuses
the whole sample ("the GPU metrics unit wrote an unreadable sample").

**Snapshot** (`GET /api/monitor/snapshot`, the `monitor` event), as an
administrator sees it on this server after the helper restart, with the
NVIDIA GPU asleep:

```json
"gpus": [
  {
    "id": "gpu0", "pciAddress": "0000:00:02.0", "vendor": "intel", "label": "UHD Graphics 630",
    "state": "awake", "source": "pmu",
    "loadPercent": 4.1, "encoderPercent": 0.0, "decoderPercent": null,
    "engines": { "render": 4.1, "video": 0.0, "videoEnhance": 0.0, "copy": 0.0 },
    "memoryUsedBytes": null, "memoryTotalBytes": null, "memoryShared": true,
    "temperatureC": null, "powerWatts": null, "clockMhz": 350,
    "needs": null, "message": null
  },
  {
    "id": "gpu1", "pciAddress": "0000:01:00.0", "vendor": "nvidia", "label": "GeForce GTX 1660 Ti",
    "state": "asleep", "source": null,
    "loadPercent": null, "encoderPercent": null, "decoderPercent": null, "engines": null,
    "memoryUsedBytes": null, "memoryTotalBytes": 6442450944, "memoryShared": false,
    "temperatureC": null, "powerWatts": null, "clockMhz": null,
    "needs": null, "message": null
  }
],
"components": [ …, { "id": "gpu", "name": "GPU metrics", "status": "ok", "detail": "2 GPUs" } ]
```

The same NVIDIA GPU during an encode: `"state": "awake", "source": "nvml",
"loadPercent": 9, "encoderPercent": 6, "decoderPercent": 0,
"memoryUsedBytes": 220200960, "temperatureC": 52, "powerWatts": 21.4,
"clockMhz": 1455`. With the phase-1 helper still running, the Intel GPU
reads `"source": "sysfs", "loadPercent": null, "clockMhz": 350, "needs":
"helper-restart", "message": "restart rast-terminal.service to read NVIDIA
and Intel load; open root shells end"`.

- `vendor`: `nvidia`, `amd`, `intel`. `source`: `nvml`, `pmu`, `sysfs` or
  null.
- `state`: `awake`; `idle` (resting, §16.4); `asleep`; `unavailable`
  (version mismatch, lost GPU, stuck driver; `message` says which);
  `waiting` (no reading yet).
- `gpus` is always an array; old snapshots without it read as empty.

**History:**

```
GET /api/monitor/history?metric=gpu&points=60
{"metric":"gpu","intervalSecs":5,"retention":720,"available":true,
 "devices":[{"id":"gpu0","vendor":"intel","label":"UHD Graphics 630",
   "points":[{"ts":1796529600000,"value":4.1,"state":"awake","loadPercent":4.1,"encoderPercent":0.0,
              "memoryUsedBytes":null,"temperatureC":null,"powerWatts":null}, …]},
  {"id":"gpu1","vendor":"nvidia","label":"GeForce GTX 1660 Ti","points":[…]}]}

GET /api/monitor/history?metric=gpu&device=gpu1&points=60
{"metric":"gpu","device":"gpu1","intervalSecs":5,"retention":720,"available":true,
 "vendor":"nvidia","label":"GeForce GTX 1660 Ti",
 "points":[{"ts":1796529600000,"value":0,"state":"asleep","loadPercent":null, …}]}
```

- `value` is `loadPercent`, or 0 while idle, asleep or unknown, so charts
  get a number.
- No GPUs: 200 with `"available": false, "devices": []`.
- `device` must match `gpu[0-9]{1,2}`, and only with `metric=gpu`;
  otherwise 400. A well-formed id without a GPU: 200 with `"available":
  false, "points": []`.
- `parse_metric` accepts `gpu` (and `gpus`); its 400 message lists it.
  `endpoint_list` and `docs/API.md` show the new form.
- Access is unchanged: every account with Resource Monitor access
  (`app_for_path` maps `/api/monitor/*` to `monitor`).

### 16.9 Exposure

Today `redact_for(containers, snapshot)` empties `containers` for accounts
that may not use Applications and keeps host metrics and disks for
everyone. Phase 2 changes it to `redact_for(&MonitorView { admin,
containers }, snapshot)`:

| Field | Administrators | Other accounts with Resource Monitor access |
| --- | --- | --- |
| Values: state, load, encoder, decoder, engines, VRAM, temperature, power, clock | yes | yes |
| `id`, `vendor`, `memoryShared`, `source` | yes | yes |
| `label` | the model | "NVIDIA GPU", "Intel GPU", "AMD GPU"; numbered when a vendor repeats ("NVIDIA GPU 2") |
| `pciAddress` | yes | removed |
| `needs`, `message` | yes | null |
| `components[gpu].detail` | the text | `available`, `partial` or `unavailable`, like `docker` |

It applies at the places that redact today: the REST snapshot, the SSE
hello sample and each `monitor` event per connection. The history
endpoint applies the same label rule. No driver version, UUID or serial
reaches the monitor for anyone; `/api/hardware` stays the administrators'
place for those.

### 16.10 UI

Calm and NAS-style, in the Resource Monitor's existing card look:

- **Section:** "GPUs" with a short muted line ("Load, video engine and
  memory"), between Host resources and Disks. Missing or empty `gpus`
  hides the whole section: no heading, no empty-state text.
- **One card per GPU** (`stat-card`):
  - title: a new `gpu` icon and the label;
  - value: the load ("4 %"), or "Idle", "Asleep", "—";
  - one sub line with the parts that are known, joined by " · ":
    "Encoder 6 %", "1.2 of 6 GiB" or "Shared memory", "52 °C", "21 W".
    Asleep: "Sleeping · 6 GiB". Unavailable: the message for
    administrators, "No reading" for others. With `needs`
    (administrators): "Load needs a helper restart", with the message as
    the tooltip;
  - a VRAM bar when used and total are known (as the Memory card, red
    above 90 %);
  - a load sparkline of 60 points (5 min at 5 s), seeded from `metric=gpu`
    history; idle and asleep plot 0.
- **Ask AI** gets one line per GPU.
- **Left out of phase 2:** a details page, the engine breakdown, a desktop
  widget.
- **Events:** values ride on the existing `monitor` event, so
  `tests/event_kinds.rs` and `KNOWN_EVENTS` stay unchanged.

### 16.11 Fixtures

Phase 1's `tests/fixtures/hardware/<case>/root` trees gain files, and one
case is new. Phase-1 tests keep passing.

| Case | Added |
| --- | --- |
| `nvidia` | `power/runtime_status` `suspended` and `power/control` `auto` for 0000:01:00.0, `active` for 0000:00:02.0; `proc/driver/nvidia/gpus/0000:01:00.0/power` (fine-grained); `drm/card1/gt_act_freq_mhz` 350 in 0000:00:02.0's folder; `sys/bus/event_source/devices/i915/` with `type` 20, `cpumask` 0, `format/i915_eventid` `config:0-20`, `events/{rcs0,vcs0,vecs0,bcs0}-busy` with this server's values |
| `amd` | 0000:03:00.0: `gpu_busy_percent` 37, `mem_info_vram_used`/`_total`, `vcn_busy_percent` 12, `hwmon/hwmon2/` with `name` amdgpu, `temp1_input` 54000 + `temp1_label` edge, `temp2_*` junction, `power1_input` 48000000, `freq1_input` 2400000000; `power/{runtime_status,control}` `active`/`auto`. 0000:12:00.0 (iGPU): `gpu_busy_percent` 3, a 512 MiB VRAM carve-out, hwmon with `power1_average` only, no `vcn_busy_percent` |
| `intel-igpu` | `drm/card0/gt_act_freq_mhz` in 0000:00:02.0's folder; the `i915` PMU with `rcs0`, `ccs0`, `vcs0`, `vcs1`, `vecs0`, `bcs0` busy events |
| `intel-xe` (new) | Arc B580 (8086:e20b, driver `xe`) at 0000:03:00.0 with `card0` + `renderD128`; `tile0/gt0/freq0/act_freq` in its PCI folder; `hwmon/hwmon3/` with `energy1_input` and a `pkg` temperature; `sys/bus/event_source/devices/xe_0000_03_00.0/` with `type`, `cpumask`, `format/{event,gt,engine_class,engine_instance}` and `events/{engine-active-ticks,engine-total-ticks}`, bit ranges copied from the kernel's `xe_pmu.c` when the fixture is built |
| `no-gpu`, `rpi-v4l2` | Unchanged: they prove the empty list |

Behind traits, for tests:

- `FakePmu` (`Pmu::open(type, config, cpu)`) answers scripted counter
  sequences, and refuses absent xe instances.
- `FakeNvml` (`NvmlApi`: init, handle by bus id, each query, shutdown)
  answers per PCI address from a script. It covers missing symbols,
  codes 3, 15 and 18, and records every call, so tests can prove a
  sleeping GPU is never asked.

### 16.12 Tests

| Area | Tests |
| --- | --- |
| Readers | `hardware::readings::tests::{amd_values_from_the_fixture, amd_igpu_reads_power_average_without_vcn, intel_clock_from_i915_and_xe, hwmon_is_the_devices_own, power_from_energy_deltas, nvidia_rtd3_mode_from_proc, sleeping_devices_are_not_read, missing_files_leave_fields_null, values_are_clamped}` |
| Policy | `hardware::watch::tests::{asleep_is_never_read, two_idle_reads_start_a_rest, a_rest_ends_when_the_gpu_sleeps, awake_after_a_rest_means_held, held_gpus_rest_again_after_five_minutes, busy_reads_reset_the_idle_count, without_runtime_pm_every_tick_reads}` |
| PMU | `hardware::pmu::tests::{events_build_configs_from_format_bits, i915_and_xe_pmus_map_to_their_gpus, busy_percent_from_counter_deltas, xe_busy_from_active_and_total_ticks, missing_instances_are_skipped, a_counter_going_backwards_reads_zero, perf_attr_is_ver0}`; ignored `i915_pmu_on_this_server` (root) |
| NVML | `hardware::nvml::tests::{fake_nvml_fills_every_field, missing_symbols_leave_fields_null, not_supported_is_quiet, a_lost_gpu_is_unavailable, memory_v2_before_v1, struct_versions_and_sizes, the_session_opens_only_for_an_awake_gpu, coarse_rtd3_closes_the_session_while_all_rest}`; `hardware::inspect::tests` unchanged on the moved wrapper; ignored `nvml_metrics_on_this_server` (root; wakes the GPU once) |
| Unit program | `hardware::metrics_unit::tests::{the_sample_is_written_atomically, capabilities_are_dropped_before_nvml_loads, only_inside_the_metrics_unit, a_lost_counter_exits_for_a_restart}` |
| Helper side | `hardware::metrics::tests::{unit_argv_is_fixed, perfmon_only_with_an_intel_pmu_and_paranoid_above_zero, nvidia_nodes_must_be_character_devices, device_set_for_each_fixture, the_sample_must_be_a_regular_file, hostile_samples_are_refused, a_fresh_sample_needs_no_systemctl, restarts_when_devices_or_interval_change, starts_at_most_every_30_seconds, not_needed_stops_the_unit, adopts_a_running_unit_after_a_helper_restart}` against a fake `Host` that records argv, as in `terminal::apps` |
| Helper op | `terminal::tests::requests_are_strict` (good `metrics`; refused: `intervalSecs` 0, 61, `"5"` or missing; extra `device`, `path`, `unit`, `pmu`, `command`); `terminal::helper::tests::{gpu_metrics_over_the_socket, sandbox_helpers_refuse_gpu_metrics, a_probe_does_not_block_metrics}`; `terminal::unit::tests::the_status_line_says_whether_the_helper_reads_gpu_load`; `hardware::tests::a_phase_one_helper_still_probes` |
| Sampler | `monitor::gpu::tests::{no_gpu_fixtures_give_an_empty_list, display_only_and_virtual_gpus_are_left_out, labels_are_short_model_names, helper_off_keeps_sysfs_values, an_old_helper_asks_for_a_restart, unit_values_win_by_pci_address, stale_unit_answers_are_dropped, a_stuck_read_marks_one_gpu_unavailable, a_sleeping_nvidia_gpu_keeps_its_vram_total, history_is_bounded_per_gpu, gone_gpus_lose_their_history}`, on fixtures with a fake helper on a temporary socket |
| Snapshot, redaction | `monitor::tests::{the_snapshot_carries_gpus_from_the_cache, the_gpu_component_only_with_gpus, redact_for_hides_gpu_identity_from_non_admins}`; `redact_for_hides_container_inventory_for_restricted_accounts` on the new signature |
| API | `api::monitor::tests::metric_parsing_is_strict` (`gpu` accepted; the `device` rule); `snapshot_history_and_containers_respond` (`gpu` now answers 200); `api::monitor::tests::gpu_history_for_every_gpu_and_one`; `tests/api_e2e.rs::{monitor_gpu_history_is_for_monitor_users, sse_monitor_gpu_identity_follows_the_role}` |
| Frontend | `frontend/tests/monitor-gpu.test.ts`: card text for awake (all parts, some parts), idle, asleep, unavailable and `needs`; the panel hidden for `undefined` and `[]`; series per id seeded from history and pruned when a GPU leaves; parsing of `devices` |
| Live (ignored) | `monitor::gpu::tests::live_gpu_readings_on_this_server` (as `lufria`: Intel clock; NVIDIA `asleep`, still `suspended` afterwards); `hardware::metrics::tests::live_metrics_unit_on_this_server` (root: §16.15's unit checks, then stop: no unit and no `/run/rast-gpu-metrics` left) |

### 16.13 Tasks

Each Rust task ends with `cargo fmt --all -- --check`, `cargo clippy
--locked --all-targets -- -D warnings` and its tests; each frontend task
with `npm run typecheck` and `npm test` in `frontend/`. Run them as `lufria`
with `TMPDIR=/home/lufria/.cache/rast-tmp`.

| # | Task | Owner | Files | Done when | After |
| --- | --- | --- | --- | --- | --- |
| 1 | Fixtures | implementer | `tests/fixtures/hardware/**` | `hardware::tests::fixtures_have_the_files_the_readers_need` covers the new files and `intel-xe`; every phase-1 test passes | — |
| 2 | Readers that need no privilege | implementer | `src/hardware/readings.rs`, `src/hardware/mod.rs` | the readers' tests (§16.12) | 1 |
| 3 | Sleep policy | implementer | `src/hardware/watch.rs` | the policy's tests | — |
| 4 | PMU | implementer | `src/hardware/pmu.rs` | the PMU tests; `i915_pmu_on_this_server` passes as root | 1 |
| 5 | NVML metrics | implementer | `src/hardware/nvml.rs`, `src/hardware/inspect.rs` | the NVML tests; `inspect` tests unchanged; `nvml_metrics_on_this_server` passes as root | 3 |
| 6 | The unit's program and `rast hardware metrics` | implementer | `src/hardware/metrics_unit.rs`, `src/hardware/metrics.rs` (types and bounds), `src/main.rs` | the unit program's tests; outside the unit the command prints that it runs only inside RAST's GPU metrics unit | 2, 4, 5 |
| 7 | The helper's side | implementer | `src/hardware/metrics.rs` | the helper side's tests | 6 |
| 8 | Helper op, versions, client, status line | implementer | `src/terminal/{mod,helper,unit}.rs`, `src/hardware/mod.rs` | the helper op's tests and `a_phase_one_helper_still_probes` | 7 |
| 9 | GPU sampler | implementer | `src/monitor/gpu.rs`, `src/monitor/mod.rs`, `src/hardware/mod.rs` (`inventory()`, `nvml_memory_total()`), `src/main.rs` (spawn) | the sampler's tests | 2, 3, 8 |
| 10 | Snapshot, redaction, history API | implementer | `src/monitor/mod.rs`, `src/api/{monitor,events}.rs`, `tests/api_e2e.rs` | the snapshot, API and e2e tests; `cargo test` green | 9 |
| 11 | Types and view helpers | ui-builder | `frontend/src/core/types.ts`, `frontend/src/apps/monitor/gpu.ts`, `frontend/tests/monitor-gpu.test.ts` | `monitor-gpu.test.ts` passes | §16.8 (can start before 10) |
| 12 | GPU panel | ui-builder | `frontend/src/apps/monitor/index.ts`, `frontend/src/styles/apps.css`, `frontend/src/core/icons.ts` | With `scripts/run-local.sh` on this server: two cards (Intel with its clock, NVIDIA "Asleep"); one `nvidia-smi` turns the NVIDIA card awake within one interval without a reload, and "Asleep" returns within about a minute; no GPU heading with `gpus: []` (proved by `monitor-gpu.test.ts`, as the panel hides through `gpu.ts`); screenshots in light and dark and at phone width | 10, 11 |
| 13 | Docs | implementer | `docs/API.md` (snapshot `gpus`, `metric=gpu`, `device`), `docs/TERMINAL.md` (the `metrics` op, version 2), `docs/OPERATIONS.md` (`journalctl -u rast-gpu-metrics`, how the unit starts and stops), `docs/ARCHITECTURE.md` (code map), `CHANGELOG.md` (`[Unreleased]` → Added), this section's status | coordinator review | 12 |
| 14 | Rollout and live check | coordinator | — | §16.14 and §16.15 | 13 |

### 16.14 Rollout

1. PR from `feat/gpu-metrics`; review with §16.16; merge.
2. `~/rast-automation/deploy-build.sh` (local build, no release). RAST
   restarts; the helper keeps running. Expected: the panel shows Intel
   with its clock and `needs: helper-restart`, and NVIDIA "Asleep";
   `rast terminal status` says "GPU load after `sudo systemctl restart
   rast-terminal.service`"; `GET /api/hardware` still shows the cached
   probe.
3. With the maintainer's OK, `sudo systemctl restart
   rast-terminal.service`: open root shells end; `rast-app-*` units keep
   running. Within 30 s RAST asks `metrics` and the helper starts
   `rast-gpu-metrics.service`.
4. Live check, §16.15.
5. Rollback: `rast.rollback-build`. There is no schema change, so there is
   no database step. The old RAST never asks `metrics`; the unit stops
   with `rast.service` (`BindsTo`) and does not start again. The new
   helper keeps serving phase 1's requests.

Nothing else changes on prod: no `rast.toml` key, no package, no apt
package, no file outside `/run/rast-gpu-metrics`.

### 16.15 Live check on this server

| Check | Expected |
| --- | --- |
| `systemctl show rast-gpu-metrics -p User,DynamicUser,DeviceAllow,CapabilityBoundingSet,AmbientCapabilities,BindsTo,MemoryMax,SystemCallFilter` | As §16.5: `nvidiactl` and `nvidia0` `rw`; `CAP_PERFMON` (the i915 PMU is used and `perf_event_paranoid` is 4) |
| `grep Cap /proc/<MainPID>/task/*/status` (every thread) | `CapPrm`, `CapEff`, `CapInh` and `CapAmb` all 0 in each thread after the first sample |
| `stat -c '%a %U' /run/rast-gpu-metrics /run/rast-gpu-metrics/sample.json` | `700` and `600`, owner `rast-gpu-metrics` (uid from the system range) |
| NVIDIA idle for 2 min with the unit running | `runtime_status` stays `suspended`; the card shows "Asleep" |
| One `nvidia-smi` (it wakes the GPU) | Readings within one interval (about 0 %, 47 °C, 17 W, 1 / 6144 MiB), "Idle" after two samples, "Asleep" again within about a minute |
| Load on the NVIDIA GPU, if available (the spike's ANGLE-on-Vulkan Chrome unit; NVENC needs `libnvidia-encode-595`, §15.13) | Load above 0 % and the card stays live (`held`) |
| A 10 s VA-API encode on the Intel GPU (`gst-launch-1.0 videotestsrc num-buffers=600 ! video/x-raw,width=1920,height=1080,framerate=60/1 ! vah264enc ! fakesink`) | Encoder above 0 % on the Intel card and in `metric=gpu` history |
| The unit's RSS | Recorded; `MemoryHigh` and `MemoryMax` set to about twice it |
| The next `deploy-build` | The unit restarts with `rast.service` and runs the new binary |
| A non-administrator's stream | Labels "Intel GPU" and "NVIDIA GPU"; no `pciAddress`, `needs` or `message` |

Not checkable here: AMD, xe, coarse-grained RTD3, and whether Intel's PMU
lets a headless iGPU sleep (this iGPU drives a display and never suspends).
Release notes name AMD and Arc only after a check on such hardware.

### 16.16 Security notes for the reviewer

- `rast.service` is unchanged: `PrivateDevices`, the empty capability set,
  `NoNewPrivileges`, `MemoryMax=1G` and the address families stay. It
  gains reads of `/sys` and `/proc` files it could already read.
- The new helper action takes one integer of 1–60. Device nodes, PMUs,
  paths and properties come from the helper's own sysfs read and a fixed
  template; nothing from the request reaches an argv except that checked
  integer. The helper accepts the same peers as before (root, and `rast`
  inside `rast.service`'s cgroup).
- The root helper loads no vendor library and opens no device. It reads one
  file from the unit's 0700 runtime folder, without following links, capped
  at 64 KiB, into a strict typed struct with bounds, and answers with that
  struct serialized again. The file's text never reaches a message or a log.
- The unit: the fixed system user `rast-gpu-metrics` (own group, `nologin`, no home), no network, `PrivateDevices` with only
  `nvidiactl` and `nvidia<minor>`, a read-only system, RAST's data,
  people's files, settings and the helper's sockets inaccessible,
  `@system-service` system calls, `MemoryDenyWriteExecute`, memory and
  task limits, `BindsTo=rast.service`.
- `CAP_PERFMON` is the one privilege beyond the NVIDIA nodes. With it a
  process could profile other processes system-wide, so the unit holds it
  only from exec until its GPU counters are open, and clears every
  capability set of its only thread before it loads NVML or reads anything
  else (the program runs single-threaded until then, and the drop refuses
  when another thread exists). The counters
  are counting events on the GPU's PMU only (no sampling, no CPU PMU, no
  tracepoints). After the drop the kernel refuses new perf events
  (`perf_event_paranoid` 4). Without an Intel PMU, or with paranoid ≤ 0,
  the unit gets no capability at all.
- The binary is RAST's own, checked as in §15.6. This unit never gets
  `LD_LIBRARY_PATH`; NVML comes from the system's library path.
- Non-administrators get no PCI address, model or helper message (§16.9).
  No GPU UUID, serial or driver version enters the monitor.
- Bounds: one metrics request at a time in the helper; at most one unit
  start per 30 s, plus systemd's backoff up to 5 min; 16 GPUs; 720 points
  per GPU in memory; the sample ≤ 64 KiB; the answer ≤ 128 KiB.
- The sleep policy keeps the monitor from holding GPUs awake; it is not a
  security boundary.
- No new crate, port, route prefix, schema, `rast.toml` key or host API
  version. `HOST_API_SEGMENTS` is unchanged (`monitor` routes exist).

### 16.17 Open questions

Decided by the maintainer on 2026-12-06: questions 1-4 as the plan's
default ("NVIDIA GPU" for non-administrators, `CAP_PERFMON` for the metrics
unit, the 30 s rest rule, a desktop widget later). The rest keep the plan's
default.

| # | Question | Plan's default |
| --- | --- | --- |
| 1 | Labels for non-administrators: "NVIDIA GPU", or the model as administrators see it? | "NVIDIA GPU" (no PCI address either way) |
| 2 | `CAP_PERFMON` at the unit's start for Intel engine load, dropped once the counters are open. Without it, Intel shows its clock only. | Grant it |
| 3 | The rest rule: an idle GPU shows "Idle", and new load shows up to 30 s late, so the laptop's NVIDIA GPU can sleep. The alternative reads every tick and keeps it awake (about 17 W here). | Rest |
| 4 | A GPU widget on the desktop: now or later? | Later |
| 5 | AMD encoder load comes only from `vcn_busy_percent` where the kernel has it; parsing the binary `gpu_metrics` table waits for AMD hardware. AMD and xe are verified on fixtures only. | As planned; release notes name them after a hardware check |
| 6 | A switch to turn GPU metrics off (`monitor_gpu = false`)? | None in phase 2 (new `rast.toml` keys only after prod runs the version that reads them) |
| 7 | The helper restart on prod (open root shells end) | At deploy, with the maintainer's OK |
| 8 | `nouveau`, `radeon` and virtual GPUs are left out. | Left out |
| 9 | VRAM of discrete Intel GPUs (xe exposes it outside sysfs's plain files) | Null in phase 2 |

### 16.18 Differences from the plan

Where the code as built differs from §16.1-§16.17 (the code is the record):

- **`needs` values.** Besides `helper` and `helper-restart`, `needs` is `unit`
  whenever the unit has no usable sample: the helper did not answer, the unit
  failed or restarts, the sample was refused or out of date, or an Intel
  GPU's counters could not be opened. In the last case the GPU stays `awake`
  with its clock, `source` is `sysfs` and `message` carries the reason.
- **Where the unit is recognised.** `in_metrics_unit()` accepts exactly the
  line `0::/system.slice/rast-gpu-metrics.service` in `/proc/self/cgroup`. It
  guards against running the command by hand and is not a security boundary.
- **Intel power** is computed by RAST from `energy1_input` deltas between two
  ticks (`readings::watts_from_energy`), not by the unit. The first tick after
  a start has no power value.
- **NVIDIA driver mismatch.** An NVIDIA GPU whose probe found a module and
  library mismatch shows `unavailable` with the probe's problem text, and RAST
  does not ask the helper for it. A server whose only GPUs are of this kind or
  AMD sends no `metrics` request.
- **The helper's NVIDIA device set** needs `/dev/nvidiactl` and one
  `/dev/nvidia<minor>` per GPU (the minor from sysfs), each a real character
  device. A DRM render node is not needed.
- **The helper's `status` is asked** until it answers with `hardware` of 2 or
  more; after that RAST sends `metrics` only, and asks `status` again when the
  helper refuses (`unsupported`), is off or stops answering. The plan's "at
  most every 30 s" applies while the level is not known to be ready.
- **A unit with nothing to sample** (no NVIDIA GPU with a node, no Intel PMU in
  its own view) prints "there is no GPU to sample here" and exits 0, so
  `Restart=on-failure` leaves it stopped.
- **A fixed user in place of `DynamicUser`.** With systemd 257 and later, a
  dynamic user's folders under `/run` can be owned by the host's `nobody`
  (65534), and `RuntimeDirectory` sits directly under `/run`, so any host
  process running as 65534 could replace `sample.json`. The unit runs as the
  system user `rast-gpu-metrics`, created by the helper like `rast-app-<id>`
  (§16.5); the helper reads the sample only when the folder and the file
  belong to that user. Every other property is unchanged.
- **One thread until the drop.** `rast hardware metrics` is handled in
  `main()` before the async runtime exists; the capability drop refuses to
  run with more than one thread (§16.5).

## 17. Phase 3 plan: hardware broker, host API 12, Control Panel → Hardware

Status: built and reviewed, 2026-12-06, on branch `feat/hardware-broker` (from
main 61a34d1); not merged or deployed yet. The text below is the plan; §17.3
states the final contract. Phase 3 lets app packages lease video
encoders from a broker in RAST, lets administrators choose which apps may use
which device and see what is in use (Control Panel → Hardware), and lets
packages take WebSockets through RAST's checks. It adds host API 12, one table
(schema 34), one helper level (`hardware` 3), no `rast.toml` key and no crate.

### 17.1 Scope

The plan's phase 3 is leases, grants and the page. §4 and §12 added the
session launcher and the WebSocket pass-through to host API 12. This plan
keeps the pass-through in phase 3 and moves the launcher to phase 4, together
with the network rules of §9 that its browser unit needs:

| Part | Phase | Host API | Why there |
| --- | --- | --- | --- |
| Capabilities (`GET /v1/hardware`), `video-encode` leases, the broker, slots per device | 3 | 12 | The plan's phase 3 |
| Grants: which apps may use which device | 3 | admin API | The plan's phase 3 |
| Control Panel → Hardware, with phase 1's Rescan button | 3 | — | §15.13 #1 |
| WebSocket pass-through for paths a manifest declares | 3 | 12 | Needs only RAST; phase 4's window uses it from its first day |
| Rescan beside leases (a skip list for the helper's probe) | 3 | — | §15.13 #9 |
| Session launcher: helper op, browser and stream unit templates from RAST, the leased node bound into the stream unit, one session per account, revoke stops sessions, start and stop in the activity log | 4 | 13 | Its units run phase 4's programs (capture, encode, CDP relay); only with them can its tests run real work |
| The browser unit's own netns (pasta with `--no-map-gw`), nftables deny list, own resolver, allow-listed `/run`, three users (§9, §14 "Session launcher details") | 4, in the launcher's first commit | 13 | Chromium starts only inside these rules, so they arrive in the same release as the launcher |
| `render` leases | when GPU drawing returns (§1, §5) | later | The MVP draws in software |

Why this split:

- **Every release is safe.** A launcher reaches the server's loopback and
  private ranges through Chromium unless the deny list exists. Shipping the
  launcher and the deny list together in phase 4 keeps that true; phase 5
  keeps the security review, parity (§13) and the move away from RAST Web.
- **Versions only add.** Phase 3 deploys like every change, so prod answers
  `hostApi: 12` from then on. The launcher's routes arrive as 13 with phase 4.
  §1, §4 and §12 are updated to "12 + 13" once the maintainer decides
  (§17.16 #1).
- **A lease in phase 3 is a reservation.** It holds room on a device and
  tells the package which API and GStreamer element to use. The device itself
  reaches a process only in phase 4, when the launcher binds the leased node
  into the session's stream unit (§17.5).

Rough size: phase 3 is about 2,500–3,000 lines of Rust with tests and
1,000–1,200 lines of TypeScript, in 14 tasks (§17.12). Phase 4 then adds about
2,500 lines in RAST for the launcher, besides the `rast-browser` package. The
alternative, the launcher with its deny list in phase 3, makes phase 3 about
twice as large and tests its units with placeholder programs until phase 4.

### 17.2 Decisions

| Question | Decision |
| --- | --- |
| Host API version | 12: `/v1/hardware`, leases and the WebSocket pass-through. `/v1/info` answers `hostApi: 12`; routes and answers of 1–11 stay as they are. The manifest's `app.server.hostApi` stays 1 (`HOST_API_VERSIONS`): it names the contract a server speaks, and a package reads `/v1/info` to learn which routes exist |
| Who holds a lease | The app package (app id and package id of the running server) for one account (`userId`, required). Sessions arrive with 13; a session then takes the lease ids it uses |
| How long a lease lives | Until the app's `DELETE`; the app's server stops or restarts (its pid changes); RAST stops; the grant is taken back; the account loses the app, is deactivated or deleted; the device leaves or becomes unavailable; an administrator ends it. Without heartbeats: the server's own lifetime bounds a lease, and limits bound a leaky server |
| Where leases live | In memory, in `Hardware`. A RAST restart restarts every package server (`BindsTo`), so leases start fresh with them |
| What a lease answers | The plan's `{leaseId, api, device}`, plus `codec`, `element`, size, `slots`. `device` is `{id, kind, vendor, label}`: `gpu0` (Resource Monitor's ids), `video11` or `cpu`. Node paths, PCI addresses and driver versions stay with RAST: package servers keep `PrivateDevices`, and in 13 the launcher looks the node up in RAST's own lease table by lease id |
| `api` values | `nvenc`, `vaapi`, `v4l2`, `software`, the values `video::Api` has sent in `/api/hardware` since phase 1. The plan's `v4l2m2m` names the same encoder; `v4l2` keeps one vocabulary across both APIs and is exact, since only memory-to-memory nodes are ever tested for encode. Docs say "V4L2 memory-to-memory" |
| Broker order | API rank (NVENC, VA-API, V4L2, software; §11), then the least used share of slots, then awake before asleep, then live encoder load, then id (§17.6) |
| Slots | Per device, in 1080p60 encodes: a lease costs ⌈width × height × fps ÷ (1920 × 1080 × 60)⌉, at least 1. Defaults by API: NVENC 4, VA-API 4, V4L2 1, software max(1, ⌊cores ÷ 4⌋) (§11). Administrators set 0–32 per device in the page (DB setting `hardware.slots`); no table of cards |
| Another program on the GPU | A GPU whose live encoder load is 90 % or more (Resource Monitor's sample, at most two intervals old) counts as full |
| Software fallback | When the request allows it (`software`, default true) and the app may use the CPU, software is an ordinary answer with `api: "software"`. Otherwise the answer is 409 `full` or `no_encoder` |
| Grants | Per app and device in `app_grants` (migration 0034), bound to app id and package id; none by default; the CPU is a device too. Removed when the package is uninstalled. `PRIVILEGED_HOST_APPS` (compile-time, command routes) stays as it is and is unrelated |
| Taking a grant back | In the same request: the row goes, the app's leases on that device end, events and activity log follow. In 13 the sessions holding them stop too |
| Rescan beside leases | The probe skips devices that have leases; they keep their earlier results (helper `hardware` 3, a checked skip list). With an older helper, a Rescan while leases exist answers 409 `in_use` |
| GPU sleep | Leasing opens no device and calls no NVML; the broker reads the GPU sampler's cache. A lease alone keeps no GPU awake (§17.8) |
| WebSocket pass-through | Only for paths the signed manifest lists (`app.server.webSockets`). Checked like `src/api/terminal.rs`: same-origin `Origin`, the CSRF token in a first message RAST keeps, the session and access re-checked every 60 s and at once on `access.changed` and `session.changed` |
| Administrator API | Under `/api/hardware/…`: leases, slots, grants; administrators only, CSRF on changes |
| Events | `hardware.leases`, `hardware.grants` (administrators). `hardware.changed` and `terminal.changed` join `KNOWN_EVENTS` |
| The page | Control Panel → Hardware, group System, administrators only; tiles in Mail's style, details on pages of their own |
| Settings | DB settings managed in the page; no `rast.toml` key |
| Crates | No new crate. `tokio-tungstenite` (already in `Cargo.lock` through axum's `ws`, 0.29) becomes a direct dependency for RAST's side of the pass-through toward the app |

### 17.3 API shape

This is the contract for phase 3. The rest of §17 says how RAST builds it.

**Terms**

- *Device*: something that encodes video: a GPU (`kind: "gpu"`), a V4L2
  memory-to-memory encoder (`"v4l2"`), or the CPU (`"cpu"`, software
  encoding). Packages know a device by its `id`: `gpu0`, `gpu1`, … (the ids
  Resource Monitor shows, in PCI address order), the node name (`video11`),
  or `cpu`. Administrators also see its `key`: the PCI address of a GPU
  (`0000:01:00.0`), the node name, or `cpu`.
- *Grant*: an administrator allowed an app package to use a device. Apps
  start with none.
- *Lease*: an app holds room on a device for one account's work.
- *Slots*: how many 1080p60 encodes a device takes at once: 4 for a GPU, 1
  for a V4L2 encoder, a quarter of the CPU's cores (at least 1) for
  software, until an administrator sets another number. A lease costs
  ⌈width × height × fps ÷ (1920 × 1080 × 60)⌉ slots, at least 1.

Errors use RAST's shape, `{"error": {"code": "…", "message": "…"}}`.
Messages are for people; programs branch on `code`. Times are Unix
milliseconds.

#### Package routes (host API 12, over `host.sock`)

Who: an app package's server, as for every host API route (the peer is the
app's own user, and the request carries `Authorization: Bearer
<RAST_APP_TOKEN>`).

**`GET /v1/info`**: as before, with `"hostApi": 12`.

**`GET /v1/hardware`**: what this app may use. Every app may ask; without a
grant the list is empty.

```json
{
  "granted": true,
  "kinds": ["video-encode"],
  "limits": { "maxWidth": 4096, "maxHeight": 4096, "maxFps": 60, "leasesPerAccount": 2, "leasesPerApp": 32 },
  "probe": { "state": "done", "scannedAt": 1796529600000 },
  "devices": [
    {
      "id": "gpu0", "kind": "gpu", "vendor": "intel", "label": "Intel GPU", "state": "awake",
      "encode": [
        { "api": "vaapi", "codec": "h264", "element": "vah264enc" },
        { "api": "vaapi", "codec": "hevc", "element": "vah265enc" }
      ],
      "slots": 4, "free": 3
    },
    {
      "id": "cpu", "kind": "cpu", "vendor": null, "label": "CPU", "state": null,
      "encode": [ { "api": "software", "codec": "h264", "element": "x264enc" } ],
      "slots": 1, "free": 1
    }
  ]
}
```

- `devices` lists the devices granted to this app, including those that
  confirmed nothing (`encode: []`).
- `label` is vendor level ("Intel GPU", "NVIDIA GPU", numbered when a vendor
  repeats; "Video encoder"; "CPU"), as Resource Monitor shows accounts that
  are not administrators.
- `state` is Resource Monitor's (`awake`, `idle`, `asleep`, `unavailable`,
  `waiting`); null for V4L2 and the CPU.
- `free`: slots no app holds now.
- `probe.state` is phase 1's (`waiting`, `done`, `helper-off`,
  `helper-old`, `no-tool`, `failed`).
- The answer holds no PCI address, node path, driver or library version,
  hint, or other app's name.

**`POST /v1/hardware/leases`**: lease an encoder.

```json
{ "kind": "video-encode", "userId": 7, "codec": "h264", "width": 1920, "height": 1080, "fps": 60, "software": true }
```

| Field | Rule |
| --- | --- |
| `kind` | `video-encode` (`render` is reserved, §17.16 #2) |
| `userId` | the account the work is for: active, and allowed to open this app now |
| `codec` | `h264`, `hevc` or `av1` |
| `width`, `height` | even integers, 16–4096 |
| `fps` | integer, 1–60 |
| `software` | optional, default `true`: a software encoder is an acceptable answer |

Any other field: 400. RAST picks the device among those granted to the app
that confirmed the codec and have room: the best API first (NVENC, VA-API,
V4L2, software), then the least used device, an awake GPU before a sleeping
one; software only when `software` allows it (§17.6). Answer, 200:

```json
{
  "leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a",
  "kind": "video-encode", "userId": 7,
  "api": "vaapi", "codec": "h264", "element": "vah264enc",
  "device": { "id": "gpu0", "kind": "gpu", "vendor": "intel", "label": "Intel GPU" },
  "width": 1920, "height": 1080, "fps": 60, "slots": 1,
  "startedAt": 1796529600000
}
```

- `api`: `nvenc`, `vaapi`, `v4l2` (V4L2 memory-to-memory) or `software`.
- `element`: the GStreamer encoder the probe confirmed on that device. A
  unit that sees only that device finds it under this name (§15.5).
- `leaseId`: opaque, at most 64 characters. RAST answers about a lease only
  to the app holding it.

| Status | `code` | When |
| --- | --- | --- |
| 400 | `bad_request` | a field is missing, unknown or out of range |
| 400 | `unsupported_kind` | `kind` is `render` or any other kind |
| 403 | `not_granted` | the app may use no device ("an administrator allows apps to use encoders in Control Panel → Hardware") |
| 403 | `no_access` | the account is inactive or may not open this app (`proxy::may_open`: an admin-only window is closed to the others) |
| 404 | `unknown_user` | no such account |
| 409 | `no_encoder` | none of the app's devices confirmed this codec (with `software: false`, the CPU is left out) |
| 409 | `full` | every device that can do it is full: its slots are taken, or another program keeps its encoder 90 % busy |
| 409 | `too_many_leases` | the app holds 32 leases, or 2 for this account |
| 503 | `hardware_pending` | RAST has no probe result yet (first start, or new drivers); `error.retryAfterSecs` is 30 |
| 503 | `unavailable` | the app's server has no running process yet ("the app's server is starting"); every lease is bound to a real server pid, so the app asks again once it runs |

**`GET /v1/hardware/leases?since=<revision>&waitSecs=<0-60>`**: this app's
leases, and those RAST ended. Both parameters are optional. When `since`
equals the current revision, the answer waits up to `waitSecs` (default 0)
for a change.

```json
{
  "revision": 15,
  "leases": [ { "leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a", "kind": "video-encode", "…": "as the POST answers" } ],
  "ended": [ { "leaseId": "hl_Zp3…", "reason": "revoked", "endedAt": 1796529660000 } ]
}
```

- `ended`: the app's leases that ended in the last 10 minutes, newest first,
  at most 64. `reason` is `released` (the app's `DELETE`), `revoked` (the
  grant was taken back), `ended-by-admin`, `access-lost` (the account),
  `device-gone` or `server-stopped`.
- `revision` counts changes to this app's leases.
- 400 `bad_request` for a `waitSecs` outside 0–60 or a `since` that is not
  an integer.

**`DELETE /v1/hardware/leases/{leaseId}`**: end a lease. 200
`{"ended": true}`; when RAST ended it already in the last 10 minutes, 200
`{"ended": false, "reason": "revoked"}`; otherwise 404 `unknown_lease`
(another app's lease reads the same as none).

#### WebSocket pass-through (host API 12)

Who: an account signed in to RAST that may open the app, from the RAST page.
The app declares the paths in its signed manifest:

```json
"server": {
  "executable": "bin/rast-browser", "hostApi": 1,
  "apiPrefix": "/api/browser", "eventPrefix": "browser.",
  "webSockets": ["/api/browser/ws"]
}
```

`webSockets` holds 1–4 exact paths below `apiPrefix`, each 1–4 segments of
lower-case letters, digits, `.`, `_` and `-` (≤ 64 characters each). RASTs
without host API 12 refuse the field (the manifest's `deny_unknown_fields`);
a package using it sets `minRastVersion` to the first RAST with 12. A
WebSocket request to any other path goes through the plain proxy as today:
RAST drops `Upgrade`, and the app sees an ordinary `GET`.

**Opening.** The page opens `wss://<RAST>/api/browser/ws`, with no query
string and no subprotocol. Before upgrading, RAST runs the sign-in and access
layers of every `/api/` route, then checks that `Origin` is the RAST page
(`same_origin`, as for terminals), that the path has no query string, that
the app's server runs, and the socket limits.

| Status | `code` | When |
| --- | --- | --- |
| 101 | — | upgraded |
| 400 | `bad_request` | a query string |
| 401 | `unauthorized` | not signed in |
| 403 | `forbidden` | another site's `Origin`, or the account may not open the app |
| 429 | `too_many_sockets` | 8 open for this account and app, 32 for the app, or 32 for the server (all apps together) |
| 503 | `unavailable` | the app's server is not running |

**First message.** Within 10 s the page sends one text message:

```json
{ "type": "rast.start", "csrf": "<the session's CSRF token>" }
```

RAST checks it and keeps it: the app never receives it. RAST then connects to
the app and sends `{"type": "rast.ready"}`. From then on every message passes
unchanged in both directions, text as text and binary as binary. Before
`rast.ready`, RAST may send `{"type": "rast.error", "code": "…", "message":
"…"}` and close.

| Close code (from RAST) | When |
| --- | --- |
| 1008 | "too slow": one send to this socket took over 15 s (a page that stopped reading, or a link below about 4.5 Mbit/s receiving an 8 MiB message; video frames are far smaller); the socket closes on both sides and its bytes go back to the budgets |
| 1009 | a message over its limit |
| 1011 | the app's server is unreachable, or took no WebSocket within 10 s |
| 4401 | the session ended (signed out, expired, revoked): checked every 60 s and at once on `session.changed` |
| 4403 | the CSRF token was wrong, or the account lost the app, changed role, name or display name, or has a password change or 2FA enrollment pending: checked every 60 s and at once on `access.changed`, `user.changed` and `settings.changed` |
| 4408 | no `rast.start` within 10 s |

Close frames from either end pass through with their code and reason. When
RAST closes with 4401 or 4403, the app's side gets the same code.

**What the app sees.** On `app.sock`, after RAST checked the socket's
owner: `GET /api/browser/ws` with `Upgrade: websocket`, `Host: rast-app`,
`X-Rast-Token`, `X-Rast-User` (`{id, username, displayName, role, admin}`)
and `X-Rast-Client-Ip`. Cookies, `Authorization`, `Origin` and any
`X-Rast-*` the browser sent stay with RAST. The app checks `X-Rast-Token` as
for every request and answers 101 within 10 s.

**Limits.** Browser → app 1 MiB per message, app → browser 8 MiB. RAST keeps
at most 16 messages in flight each way, so a slow side slows the other and the
app sees its own send queue grow (§6). RAST pings both sides every 30 s
(Cloudflare Tunnel closes idle sockets) and closes both after 90 s without an
answer.

#### Administrator routes (the RAST page)

Administrators only; other accounts get 403. Changes need the CSRF token and
pass the Origin check (the protected router's middleware).

**`GET /api/hardware`**: phase 1's report. `video[]` rows that a Rescan kept
carry `"kept": true`, and `probe.kept` counts them.

**`POST /api/hardware/rescan`**: phase 1's, and devices with leases are
skipped (they keep their results; `probe.skipping` lists their keys while the
scan runs). With a helper older than `hardware` 3 while leases exist: 409
`in_use` ("2 encoders are in use. Restart rast-terminal.service to rescan
around them, or end them first").

**`GET /api/hardware/leases`**: devices with their slots and use, and every
lease.

```json
{
  "revision": 41,
  "devices": [
    {
      "key": "0000:00:02.0", "id": "gpu0", "kind": "gpu", "vendor": "intel", "label": "UHD Graphics 630",
      "apis": ["vaapi"], "codecs": ["h264", "hevc"], "available": true, "message": null,
      "state": "awake", "encoderPercent": 6.0,
      "slots": 4, "slotsDefault": 4, "used": 1, "apps": 1
    },
    {
      "key": "0000:01:00.0", "id": "gpu1", "kind": "gpu", "vendor": "nvidia", "label": "GeForce GTX 1660 Ti",
      "apis": [], "codecs": [], "available": true,
      "message": "Install libnvidia-encode-595 at 595.112.07, the loaded driver's version (Debian/Ubuntu name). …",
      "state": "asleep", "encoderPercent": null,
      "slots": 4, "slotsDefault": 4, "used": 0, "apps": 0
    },
    {
      "key": "cpu", "id": "cpu", "kind": "cpu", "vendor": null, "label": "CPU · 6 cores",
      "apis": ["software"], "codecs": ["h264"], "available": true, "message": null,
      "state": null, "encoderPercent": null,
      "slots": 1, "slotsDefault": 1, "used": 0, "apps": 1
    }
  ],
  "leases": [
    {
      "leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a",
      "app": { "id": "browser", "name": "RAST Browser" },
      "user": { "id": 7, "username": "maya", "displayName": "Maya" },
      "kind": "video-encode", "codec": "h264", "width": 1920, "height": 1080, "fps": 60,
      "api": "vaapi", "element": "vah264enc", "device": "0000:00:02.0", "slots": 1,
      "startedAt": 1796529600000
    }
  ]
}
```

`codecs`: the codecs the device confirmed for encode. `message`: why it
encodes nothing (phase 1's problem or hint). `apps`: how many apps may use
it. A lease's `device` here is the device's `key`; `label` is the model.

**`DELETE /api/hardware/leases/{leaseId}`**: 200 `{"ended": true}`, or 404
`unknown_lease`. The app reads the reason `ended-by-admin`.

**`PUT /api/hardware/devices/{key}/slots`** with `{"slots": 1}` (0–32; 0
leases nothing there) or `{"slots": null}` (the default): 200 with the device
as `GET /api/hardware/leases` shows it. Running leases stay; new ones wait
for room. 400 `bad_request`, 404 `unknown_device`.

**`GET /api/hardware/grants`**:

```json
{
  "devices": [
    { "key": "0000:00:02.0", "id": "gpu0", "kind": "gpu", "label": "UHD Graphics 630", "present": true },
    { "key": "0000:01:00.0", "id": "gpu1", "kind": "gpu", "label": "GeForce GTX 1660 Ti", "present": true },
    { "key": "cpu", "id": "cpu", "kind": "cpu", "label": "CPU · 6 cores", "present": true }
  ],
  "apps": [
    { "appId": "browser", "packageId": "rast-browser", "name": "RAST Browser", "running": true,
      "devices": ["0000:00:02.0", "cpu"], "leases": 1 }
  ]
}
```

`apps` lists installed app packages that have a server program. A grant for
a device that left stays listed, with `present: false`.

**`PUT /api/hardware/grants/{appId}/{key}`** with `{"allowed": true}` or
`{"allowed": false}`: 200 `{"appId": "browser", "key": "cpu", "allowed":
false, "endedLeases": 1}`. Taking a grant back ends the app's leases on that
device in the same request. 400 `bad_request`; 404 `unknown_app` (no
installed app package with a server has that id); 404 `unknown_device`
(only with `allowed: true`).

#### Events (administrators' open pages)

| Kind | Data | When |
| --- | --- | --- |
| `hardware.leases` | `{revision, used}` | a lease starts or ends, or slots change; at most one per second |
| `hardware.grants` | `{appId}` | a grant changes, or a package with grants is uninstalled |
| `hardware.changed` | `{scanning}` | phase 1's, now also in `KNOWN_EVENTS` |

Packages learn about ended leases from `GET /v1/hardware/leases` (it waits
up to 60 s).

#### Activity log

| Action | Actor | Object | Detail, for example |
| --- | --- | --- | --- |
| `hardware.grant` | the administrator | the app | "UHD Graphics 630 (0000:00:02.0)" |
| `hardware.revoke` | the administrator, or whoever uninstalled the package | the app | "CPU; 1 lease ended" |
| `hardware.slots` | the administrator | the device key | "UHD Graphics 630: 4 → 1" |
| `hardware.lease.start` | the account (`userId`) | the app | "H.264 1920×1080 at 60 fps on UHD Graphics 630 (vaapi)". A refusal is the same action with result `failure` and its code, at most one per app, account and code per minute |
| `hardware.lease.end` | the account; the administrator for `revoked` and `ended-by-admin` | the app | "revoked after 12 min"; a clean RAST stop records `rast-stopped` for open leases |
| `hardware.rescan` | the administrator | the server | phase 1's, plus the devices skipped |

No entry holds a URL, a WebSocket message or a page title.

#### The `hostApi` 12 note for `docs/APP-PACKAGES.md`

> `hostApi` 12 adds video encoders and WebSockets. `GET /v1/hardware` lists
> the devices an administrator allowed the app to use (Control Panel →
> Hardware) and what each encodes. `POST /v1/hardware/leases` with `{kind:
> "video-encode", userId, codec, width, height, fps, software?}` leases an
> encoder for one account's work and answers `{leaseId, api, element,
> device, …}`, where `api` is `nvenc`, `vaapi`, `v4l2` (V4L2
> memory-to-memory) or `software`; RAST picks the device and answers 409
> `full` when every fitting device is in use, and 503 `unavailable` while the
> app's server has no running process. `DELETE
> /v1/hardware/leases/{leaseId}` ends a lease, and `GET /v1/hardware/leases`
> tells which leases RAST ended and why. A lease reserves room on the device;
> the app's own server keeps running without device access. Paths listed in
> `app.server.webSockets` take WebSocket connections from the RAST page,
> checked like RAST's terminals: the page's first message carries the CSRF
> token, which RAST keeps, and the account arrives in `X-Rast-User`.

The final text is in `docs/APP-PACKAGES.md` (the `hostApi` 12 note and the
`server.webSockets` field).

### 17.4 Module layout

| File | Does | Runs in |
| --- | --- | --- |
| `migrations/0034_app_grants.sql` | The `app_grants` table (§17.7) | — |
| `src/hardware/grants.rs` | Grant rows; the `hardware.slots` setting | `rast.service` |
| `src/hardware/broker.rs` | Pure: request checks, cost, device views, order, choice, refusals, default slots | `rast.service` |
| `src/hardware/leases.rs` | The lease table: limits, ends and reasons, the ended list, revisions and waiters | `rast.service` |
| `src/hardware/mod.rs` | `Hardware` holds the leases; device views from the inventory, the probe and the GPU sampler; the broker task (events, 60 s sweep); Rescan's skip list and kept results | `rast.service` |
| `src/hardware/probe.rs`, `src/hardware/video.rs` | The skip list in the helper's plan | the helper |
| `src/terminal/{mod,helper,unit}.rs` | `Probe { skip }`, `HARDWARE_VERSION` 3, the status line | the helper, CLI |
| `src/apphost/host_hardware.rs` | The host API 12 routes | `rast.service` |
| `src/apphost/host_api.rs` | `hostApi: 12`, the module's rows marked *12*, routes merged | `rast.service` |
| `src/apphost/ws.rs` | The WebSocket pass-through | `rast.service` |
| `src/apphost/proxy.rs` | `to_app` hands declared upgrades to `ws.rs`; everything else as before | `rast.service` |
| `src/apphost/mod.rs` | Socket counts; a stopped server or a new pid ends the app's leases | `rast.service` |
| `src/packages/manifest.rs`, `docs/rast-package.schema.json` | `app.server.webSockets` | — |
| `src/packages/service.rs` | Uninstall removes the app's grants | `rast.service` |
| `src/api/hardware.rs` | The administrator routes | `rast.service` |
| `src/access/mod.rs` | `event_app`: `hardware.*` → `controlpanel` | `rast.service` |
| `frontend/src/apps/controlpanel/hardware-view.ts` | Pure view helpers: tile text, lease lines, grant switches, parsing | browser |
| `frontend/src/apps/controlpanel/hardware.ts`, `hardware.css` | The page | browser |
| `frontend/src/apps/controlpanel/index.ts` | Tab, group, search entries | browser |
| `frontend/src/core/sse.ts`, `frontend/src/core/types.ts` | Events, types | browser |

The broker takes its inputs as values, so its tests run on phase 1's
fixtures (`nvidia`, `amd`, `intel-igpu`, `intel-xe`, `rpi-v4l2`, `no-gpu`)
with their `probe.json` outcomes. GPU ids come from the function that gives
Resource Monitor its ids (`monitor::gpu::candidates`, made `pub(crate)`), so
`gpu1` means the same card in both places.

### 17.5 Leases

- `Lease {id, app_id, package_id, server_pid, user_id, kind, codec, width,
  height, fps, api, element, device_key, slots, started_at}`. The id is
  `hl_` and 22 base64url characters (128 random bits) from RAST's token
  generator.
- The table is a `BTreeMap` behind a mutex in `Hardware`, with per app an
  ended list (10 minutes, 64 entries) and a revision behind a
  `tokio::sync::watch`. At most 4 requests per app wait on it; a fifth
  answers at once.
- Choosing and inserting happen under the one mutex, so two requests never
  take the same last slot.

| A lease ends when | Where RAST notices |
| --- | --- |
| The app sends `DELETE` | the host route |
| An administrator takes the grant back, or ends the lease | the administrator route, in the same request |
| The app's server stops, or its pid changes (systemd restarted it) | `supervise`'s status update in `apphost/mod.rs`, and `AppHost::sync` when it removes the app |
| The account is deactivated, deleted or loses the app | the broker task, at once on `access.changed` and `user.changed`, and every 60 s (as `sandbox::spawn_access_sweeper`), through `access::app_access` |
| The device leaves the inventory, becomes unavailable (a driver mismatch) or confirms the codec no more | after each inventory read or scan merge, and when the sampler reports `unavailable` |
| RAST stops | the graceful shutdown records `rast-stopped` |

**In host API 13** (phase 4), a session names its lease ids when it starts.
The launcher reads each lease's device from RAST's own table and binds that
node into the stream unit (`DeviceAllow`; NVIDIA adds `nvidiactl`,
`nvidia<minor>` and `nvidia-uvm`) with `RAST_VIDEO_ELEMENT` set. A session's
end ends its leases; a lease's end stops its session. The stream unit opens
the encoder only while it encodes (the window is visible), so a hidden
session keeps its lease and its GPU sleeps.

### 17.6 The broker

`broker::choose(&Request, &[DeviceView], &[Lease]) -> Result<Choice,
Refusal>` is pure. `DeviceView`s are built per request from:

- the inventory: GPUs Resource Monitor lists (drivers `nvidia`, `amdgpu`,
  `i915`, `xe`), V4L2 memory-to-memory nodes, the CPU's core count;
- the probe's `video[]`: confirmed `encode` rows give `api`, `codec` and
  `element` per device;
- the GPU sampler (`state.monitor.gpu().gpus()`): `state` and
  `encoderPercent`, from its cache (no I/O);
- the app's grants and the slot settings.

Steps:

1. **Check the request** (fields, ranges) and the account (exists, active,
   `access::app_access` allows the app). The app's limits: 32 leases, 2 per
   account.
2. **Candidates:** devices the app may use whose probe confirmed `encode`
   of the codec; a GPU must be `available` (a render node, no driver
   mismatch) and not `unavailable` in the sampler. The CPU only with
   `software: true`. None → `no_encoder` (or `not_granted` when the app has
   no grant at all).
3. **Room:** `used + cost ≤ slots`, and a GPU's live `encoderPercent` below
   90 (null, `idle` and `asleep` read as 0). None left → `full`.
4. **Order:** API rank (NVENC 0, VA-API 1, V4L2 2, software 3), then
   `used ÷ slots` (least used first), then `awake`/`idle` before `asleep` (a
   sleeping GPU is woken only when an awake one of the same rank is
   fuller), then live encoder load, then id. The first wins.

Sizes and frame rates: the probe tests 1280×720 at 30 fps, and per-device
limits are unknown, so every confirmed device is taken to encode up to
4096×4096 at 60 fps. Cards whose driver caps encode sessions below their
slots: the administrator lowers the slots; phase 4's stream unit reports an
encoder that refuses to open, and its window falls back to the next lease.

On this server today (§15.11: NVENC unconfirmed, VA-API on the Intel GPU,
x264 on the CPU, 6 cores), with both devices granted: H.264 1080p60 leases 1–4
go to `gpu0` (vaapi), the fifth to `cpu` (software), the sixth is refused
`full`; AV1 is refused `no_encoder`.

### 17.7 Grants

```sql
-- What an administrator allowed an app package to use (Control Panel →
-- Hardware). `permission` is `hardware:<device key>`: `hardware:0000:00:02.0`,
-- `hardware:video11`, `hardware:cpu`. Phase 4 adds the session launcher's.
-- Rows belong to the package that was installed then (`package_id`).
CREATE TABLE app_grants (
    app_id     TEXT    NOT NULL,
    package_id TEXT    NOT NULL,
    permission TEXT    NOT NULL,
    granted_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    granted_at INTEGER NOT NULL,
    PRIMARY KEY (app_id, permission)
);
```

- A row applies only while the running app comes from `package_id`, as
  `PRIVILEGED_HOST_APPS` binds RAST AI by app and package id.
- A `permission` column, not a device column: phase 4's launcher grant
  (`sessions`) goes in the same table and the same page.
- `PackageService::uninstall` deletes the app's rows when no version of the
  package is left, records `hardware.revoke` and publishes `hardware.grants`.
  Package management can be granted to groups, so a reinstall starts with
  no grant.
- Lease requests read the app's rows with one indexed query; nothing is
  cached, so a change takes effect at the next request.
- Schema 34: `deploy-build.sh` backs up the database before the migration,
  and a rollback restores that backup first.

### 17.8 Rescan, GPU sleep and leases

**Rescan (§15.13 #9).** Test encodes on a device that encodes for a session
would disturb it, and on a card with a session cap they could fail and
report the device wrongly. So:

- The helper's probe takes an optional skip list:
  `{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.0","video11"]}}`.
  `HardwareAction::Probe { skip }` with `#[serde(default)]`, so `{"do":
  "probe"}` parses as before. Each entry is a checked string, a PCI address
  (`^[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]$`) or a V4L2 node name
  (`^video[0-9]{1,3}$`), at most 16. The helper drops those devices' tests
  from the plan it builds from its own sysfs read; an entry it does not know
  changes nothing. `deny_unknown_fields` stays.
- `HARDWARE_VERSION` 3 with `HARDWARE_PROBE_SKIP_SINCE` 3. RAST sends `skip`
  only to a helper at 3 or later. `rast terminal status` adds "rescans
  around devices in use".
- RAST keeps the earlier `video[]` rows of skipped devices (`kept: true`) and
  stores the probe with `partial: true`; the next start then probes fully
  even with the same fingerprint (no leases exist then).
- The CPU's tests always run (two short runs at `CPUWeight=20`).
- Leases go on during a scan, from the last results. A device leased after
  the scan started may see one test encode next to its session for about a
  second.
- The first probe after a start without a cached result (new drivers)
  answers leases with 503 `hardware_pending`. With a cached probe, leases
  are served from the first second.

**GPU sleep.** The 30 s rest rule of §16.4 stays the only reader of GPU
state. The broker reads the sampler's cache, never NVML or sysfs, and a lease
opens no device. A GPU wakes when phase 4's stream unit encodes on it and
rests again when the encode stops, lease or not. The order of §17.6 prefers
an awake GPU over a sleeping one of the same rank and use.

### 17.9 WebSocket pass-through

- **Where.** `to_app` in `proxy.rs` checks first whether the request is a
  WebSocket upgrade (`GET`, `Upgrade: websocket`, `Sec-WebSocket-Key`) for
  one of the app's `webSockets` paths, and hands it to `ws::relay`.
  Everything else is unchanged: `HOP_BY_HOP` still drops `Upgrade` and
  `Connection`, and hyper's client keeps HTTP/1 without upgrades.
- **Before the upgrade:** `require_auth` and `enforce_app_policy` (the
  protected router's layers), `may_open` (as for HTTP), `same_origin` (moved
  from `api/terminal.rs` to a shared place), no query string, the server
  running, the socket counts (RAII guards in `AppHost`, per app and per
  account). Window sessions of host API 8 reach only File Station, Mail,
  Resource Monitor or Activity Logs, so they reach no package's socket.
- **The browser's side:** axum's `WebSocketUpgrade` with
  `max_message_size(1 MiB)`; the first message within 10 s,
  `csrf::verify_token` against the session.
- **The app's side:** `connect(app)` as for HTTP (the socket's owner is
  checked before a byte is written), then
  `tokio_tungstenite::client_async_with_config` over the Unix stream with
  the identity headers, `max_message_size` 8 MiB, a 10 s timeout.
- **While open:** two pumps with bounded channels (16 messages each way), a
  60 s ticker, and a subscription to the event bus filtered to the account
  (`access.changed`, `session.changed`, `user.changed`) and the app
  (`package.changed`, `app.server`), and to `settings.changed` (turning on
  mandatory 2FA closes the sockets of accounts without it at once). A
  re-check reads the session row (not revoked or expired, the account
  active; read only, as `still_admin` without the role), `may_open`, and
  that `state.apps.get(app_id)` is still the same `Arc<App>`.
- **Logs:** a tracing line at open and close with app id, account id, close
  code and seconds. Message bodies are never logged; the path is the
  declared one and carries no query.

### 17.10 Control Panel → Hardware

Calm and NAS-style, built from Mail's tiles (`mail.ts`: icon, label, value,
state, one action) and the panel helpers in `panel.ts`.

- **Place:** tab `hardware`, label "Hardware", icon `gpu`, `adminOnly:
  true`, in group System after Storage: `["storage", "hardware",
  "components", "update", "settings"]`. Search entries: the page ("hardware
  gpu graphics video encoder nvenc vaapi v4l2 codec h264 hevc av1 devices
  rescan"), In use ("in use encoders leases end"), Apps ("apps allowed
  permission grant devices gpu cpu").
- **Overview**, the tab's first page:
  - the header's action slot: **Rescan**, with a muted "Checked 5 min ago"
    or "Checking…". A 409 `in_use` opens a dialog inside the window with
    **Show in use** and **Close**;
  - one tile per device: the model, the value "Load 12 % · 1 of 4 in use",
    "Idle · 4 free", "Asleep · 4 free" or "Needs a driver package", action
    **Details**;
  - tile **In use**: "1 encoder in use" or "All free", action **View**;
  - tile **Apps**: "1 app allowed" or "Choose apps", action **Manage**.
- **Device page:** a back link; rows for driver, PCI address, render node,
  video engine load (live) and memory; what it encodes ("H.264 · VA-API ·
  vah264enc"), with phase 1's hint where a codec is missing; "At once" (a
  number field 0–32 with "Default (4)", Reset / Apply); the apps allowed to
  use it (a switch each); its leases with **End**.
- **In use page:** one row per lease: app, account, "H.264 1920×1080 · 60
  fps", device, since when; **End** asks inside the window first.
- **Apps page:** one row per app package with a server: its name, running
  or stopped, and a switch per device. Turning one off while leases exist
  asks first ("Ends 1 encode"). With no such app: "Apps with a server program
  appear here".
- **Live:** `getRealtime` for `monitor` (tile load), `hardware.changed`,
  `hardware.leases`, `hardware.grants` and `package.changed`, through
  `debounceTask` as `components.ts` does. No Refresh button.
- **Accounts that are not administrators** see no Hardware tab; the routes
  answer them 403. Resource Monitor keeps showing them the GPUs.
- Light and dark themes; at phone width the tiles stack one per row.

### 17.11 Tests

| Area | Tests |
| --- | --- |
| Broker | `hardware::broker::tests::{only_confirmed_codecs_are_candidates, rank_then_share_of_slots, awake_before_asleep_within_a_rank, a_busy_encoder_counts_as_full, cost_follows_size_and_fps, full_devices_fall_back_to_software, software_only_when_asked_and_granted, unavailable_and_mismatched_gpus_are_skipped, refusals_say_full_or_no_encoder, default_slots_per_api_and_cores, lowered_slots_keep_running_leases, each_fixture_gives_its_devices}` |
| Leases | `hardware::leases::tests::{two_apps_lease_at_once, limits_per_app_and_account, release_frees_room, revoking_ends_that_device_only, a_stopped_server_ends_its_leases, ended_leases_are_kept_ten_minutes, a_change_wakes_a_waiter, waiters_are_bounded}` |
| Grants | `hardware::grants::tests::{grants_round_trip, rows_bind_the_package_id, uninstall_removes_the_rows, slot_settings_round_trip}` |
| Wiring | `hardware::tests::{device_views_from_the_nvidia_fixture, the_sampler_state_reaches_the_broker, lost_access_ends_leases_at_once, a_gone_device_ends_its_leases, a_partial_probe_runs_fully_at_the_next_start}` |
| Host API 12 | `tests/api_e2e.rs::{host_api_12_lists_granted_devices_only, hardware_capabilities_hide_addresses_and_versions, a_lease_needs_a_grant, lease_requests_are_strict, two_apps_lease_encoders_at_once, a_full_device_is_refused_cleanly, an_app_ends_only_its_own_leases, render_leases_are_reserved, leases_wait_for_changes}`, with two apps from `App::for_tests` |
| Administrator API | `tests/api_e2e.rs::{hardware_leases_grants_and_slots_are_for_administrators, revoking_a_grant_ends_the_apps_leases, an_administrator_ends_a_lease, slots_are_checked, hardware_changes_are_audited}` |
| Pass-through | `apphost::ws::tests::{undeclared_paths_keep_the_plain_proxy, another_sites_origin_is_refused, query_strings_are_refused, the_start_message_needs_csrf_within_ten_seconds, the_start_message_never_reaches_the_app, identity_headers_reach_the_app, text_and_binary_pass_both_ways, oversized_messages_close_with_1009, sign_out_closes_with_4401, lost_access_closes_with_4403_at_once, socket_limits, a_slow_browser_slows_the_app}`, against a fake app on a temporary `app.sock` |
| Manifest | `packages::manifest::tests::web_sockets_are_exact_paths_below_the_prefix`; the schema test |
| Helper | `terminal::tests::requests_are_strict` (good: `{"do":"probe"}`, a skip list with an address and a node; refused: a path, `renderD128`, 17 entries, a malformed address, another field); `hardware::probe::tests::skipped_devices_are_left_out_of_the_plan`; `hardware::tests::{rescan_skips_leased_devices, rescan_with_leases_and_an_old_helper_is_refused}`; the `terminal::unit` status line |
| Events | `tests/event_kinds.rs`, extended to `publish_admin`, `publish_scoped` and `EVENT` constants, so `hardware.changed` is checked too |
| Frontend | `frontend/tests/controlpanel-hardware.test.ts`: tile text for awake, idle, asleep, unavailable and "needs a driver package"; slots text; lease lines; grant switches with a device that left; parsing of the three answers |

### 17.12 Tasks

Each Rust task ends with `cargo fmt --all -- --check`, `cargo clippy
--locked --all-targets -- -D warnings` and its tests; each frontend task with
`npm run typecheck` and `npm test` in `frontend/`. Run them as `lufria` with
`TMPDIR=/home/lufria/.cache/rast-tmp`. The test-runner runs the full suite
after each task.

| # | Task | Owner | Files | Done when | After |
| --- | --- | --- | --- | --- | --- |
| 1 | Grants table and store, slot settings | implementer | `migrations/0034_app_grants.sql`, `src/hardware/grants.rs` | the grants tests | — |
| 2 | Broker | implementer | `src/hardware/broker.rs`, `src/monitor/gpu.rs` (`candidates` made `pub(crate)`) | the broker tests | — |
| 3 | Lease table | implementer | `src/hardware/leases.rs` | the lease tests | 2 |
| 4 | Wiring: device views, broker task, server-stop and uninstall hooks, shutdown entries | implementer | `src/hardware/mod.rs`, `src/apphost/mod.rs`, `src/packages/service.rs`, `src/main.rs` | the wiring tests; the uninstall test in `tests/packages_e2e.rs` checks the rows are gone | 1, 3 |
| 5 | Host API 12 routes | implementer | `src/apphost/host_hardware.rs`, `src/apphost/host_api.rs`, `tests/api_e2e.rs` | the host API 12 tests | 4 |
| 6 | Administrator routes, audit, events, `KNOWN_EVENTS` | implementer | `src/api/hardware.rs`, `src/access/mod.rs`, `frontend/src/core/sse.ts`, `tests/event_kinds.rs`, `tests/api_e2e.rs` | the administrator API and events tests | 5 |
| 7 | Manifest `webSockets` | implementer | `src/packages/manifest.rs`, `docs/rast-package.schema.json` | the manifest tests | — |
| 8 | WebSocket pass-through | implementer | `src/apphost/ws.rs`, `src/apphost/proxy.rs`, `src/apphost/mod.rs`, `src/api/terminal.rs` (`same_origin` shared), `Cargo.toml` | the pass-through tests; `scripts/generate-third-party-licenses.sh --check` passes | 7 |
| 9 | Rescan beside leases (helper `hardware` 3) | implementer | `src/terminal/{mod,helper,unit}.rs`, `src/hardware/{probe,video,mod}.rs`, `src/api/hardware.rs` | the helper tests | 4 |
| 10 | Types and view helpers | ui-builder | `frontend/src/core/types.ts`, `frontend/src/apps/controlpanel/hardware-view.ts`, `frontend/tests/controlpanel-hardware.test.ts` | the frontend tests | §17.3 (can start at once) |
| 11 | Overview and device page | ui-builder | `frontend/src/apps/controlpanel/{hardware.ts,hardware.css,index.ts}` | with `scripts/run-local.sh`, its database seeded with this server's `hardware.probe` row (same machine, same fingerprint, so the cached probe confirms VA-API and x264 without the helper): the tab under System, a tile per device, Rescan, the device page with slots; screenshots light, dark and at phone width | 6, 10 |
| 12 | In use and Apps pages | ui-builder | the same files | on that instance, with leases made through an installed app's host socket (`curl`, same-user mode): switches grant and take back, End ends a lease, both pages follow changes made from another window without a reload | 11 |
| 13 | Docs | implementer | `docs/APP-PACKAGES.md` (the `hostApi` 12 note, `webSockets`), `docs/API.md`, `docs/TERMINAL.md` (`hardware` 3), `docs/ARCHITECTURE.md`, `docs/GROUPS.md` (event kinds), `CHANGELOG.md`, this section's status, §1/§4/§12 per the maintainer's answer to §17.16 #1 | coordinator review | 12 |
| 14 | Rollout and live check | coordinator | — | §17.13, §17.14 | 13 |

### 17.13 Rollout

1. PR from `feat/hardware-broker`; review with §17.15; merge.
2. `~/rast-automation/deploy-build.sh` (local build, no release). It backs
   up the database; the migration adds `app_grants` (schema 34). RAST
   restarts, package servers restart with it, the helper keeps running.
   Expected: Control Panel → Hardware under System; no grants, no leases;
   RAST AI and RAST Web work as before; `/v1/info` says 12.
3. The helper restart (open root shells end) waits for the maintainer's OK.
   Until then a Rescan while leases exist answers 409 `in_use`; prod has no
   leases until phase 4 or the live check.
4. Live check, §17.14.
5. Rollback: restore the database from step 2's backup first (schema 33),
   then `rast.rollback-build`. A package that asked for host API 12 (none on
   prod) reads 11 again.

Nothing else changes on prod: no `rast.toml` key, no package, no apt
package.

### 17.14 Live check on this server

| Check | Expected |
| --- | --- |
| Control Panel → Hardware | Tiles: UHD Graphics 630 with live load and "4 free"; GeForce GTX 1660 Ti "Asleep" with "Needs a driver package" (the device page names `libnvidia-encode-595`); CPU "1 free"; In use "All free"; Apps "Choose apps", listing RAST AI and RAST Web without devices |
| The page open for 2 min | the NVIDIA GPU's `runtime_status` stays `suspended` |
| An account that is not an administrator | no Hardware tab; `GET /api/hardware/leases` answers 403 |
| Two apps, with the maintainer's OK: grant RAST AI and RAST Web `gpu0` and `cpu`, set `gpu0` to 1 slot, then lease through their host sockets as their own users (`rast-app-agent`, `rast-app-rastweb`): `sudo -u rast-app-agent curl --unix-socket …/host/host.sock -H @- …`, with the `Authorization` header on stdin, so the token stays out of every argv | RAST AI → `vaapi` on `gpu0`; RAST Web → `software` on `cpu`; a second RAST AI lease for another account → 409 `full`; taking RAST Web's `cpu` grant back ends its lease and `GET /v1/hardware/leases` shows `revoked`; the activity log shows grants, two starts, the refusal, the revoke and the end; the page follows without a reload. Afterwards the grants are taken back and the slots reset |
| WebSocket pass-through, on a `scripts/run-local.sh` instance with a small echo package made for the check (its manifest declares `webSockets`) | the RAST page opens and echoes; another `Origin` gets 403; a wrong CSRF token closes with 4403; signing out closes within 60 s (4401); removing the account's access closes at once (4403) |
| Rescan with a lease, after the helper restart (maintainer's OK) | the leased device keeps its results (`kept`), the others are probed; no `rast-hwprobe-*` unit left |

### 17.15 Security notes for the reviewer

- `rast.service` is unchanged: `PrivateDevices`, the empty capability set,
  `NoNewPrivileges`, `MemoryMax=1G` and the address families stay. Package
  units keep `PrivateDevices`.
- A lease opens no device and gives no node path. It is a reservation that
  phase 4's launcher turns into device access from RAST's own table, never
  from what a package sends.
- Lease requests carry enums and bounded integers only; RAST chooses the
  device, API and element. A package names no device, path or element.
- Grants: administrators only, CSRF and Origin checked, audited, bound to
  app id and package id, removed at uninstall, none by default (the CPU
  included). Taking one back ends the leases in the same request.
- `/v1/hardware` shows an app only its granted devices, at vendor level,
  without PCI addresses, node paths, driver versions or hints, and without
  other apps.
- The pass-through is opt-in per exact path in the signed manifest. Before
  the upgrade: sign-in, access layer, `may_open`, same-origin `Origin`, no
  query string, socket limits. The CSRF token travels in the first message,
  which RAST keeps. Session and access are re-checked every 60 s and at once
  on `access.changed`, `session.changed`, `user.changed`, `package.changed`,
  `settings.changed` and the app's status event; a change of the account's role, name or display
  name (the identity the app was told), a pending password change or 2FA
  enrollment closes with 4403; message sizes, messages in flight and bytes in
  flight (16 MiB per direction and socket, 16 MiB per account and app, 64 MiB
  per app, 128 MiB per server) are bounded, and a send that takes over 15 s
  closes its socket with 1008; cookies and the browser's credentials stay
  with RAST;
  the app's socket owner is checked before a byte is written. The HTTP proxy
  is unchanged for every other request.
- The helper's skip list can only remove tests: entries are checked
  patterns, matched against the helper's own sysfs read, at most 16;
  `deny_unknown_fields` stays.
- Bounds: 32 leases per app, 2 per account and app; 4 waiters per app; 64
  ended entries per app for 10 minutes; 8 sockets per account and app, 32
  per app, 32 per server; 1 MiB and 8 MiB per message; bytes in flight 16 MiB
  per direction and socket, 16 MiB per account and app, 64 MiB per app and
  128 MiB per server. The bound is per server: 128 MiB of budgets, plus one
  message per direction waiting for budget on each of the 32 sockets (32 × (1
  + 8) MiB = 288 MiB), plus the write buffers the WebSocket library keeps at
  the size of each socket's largest message (another 288 MiB), is 704 MiB,
  below `MemoryMax=1G`. A second app with `webSockets` brings a per-account
  share of the server's sockets and bytes (for example 16 sockets and
  32 MiB). One refusal entry per
  app, account and code per minute, at most 64 entries per app and 1024 in
  all; only entries older than a minute are dropped, and an app at its share
  with fresh entries logs no more that minute.
- Grants of a V4L2 device are keyed by its node name (`video11`) in phase 3.
  Before phase 4 binds V4L2 nodes, grants move to a stable key (driver + bus
  info), since node numbers can change across boots.
- Activity-log entries filed under an account (`hardware.lease.start`,
  `hardware.lease.end`) carry the vendor-level device label; entries filed
  under an administrator (grant, revoke, slots) keep the model.
- No log holds a URL, a WebSocket message, a token or a page title.
- No new crate, port, `rast.toml` key or route prefix (`hardware` is
  reserved since phase 1). One table.

### 17.16 Open questions

Decided by the maintainer on 2026-12-06: questions 1, 4, 6 and 10 as
recommended (the launcher in phase 4 as host API 13 with §9's network rules
in its first commit; NVENC 4, VA-API 4, V4L2 1 and CPU max(1, ⌊cores ÷ 4⌋)
slots; the CPU needs a grant; the live check on prod with RAST AI and RAST
Web, granted for the check and taken back after). The rest keep the
recommended option (a).

| # | Question | Options, recommended first |
| --- | --- | --- |
| 1 | Where the session launcher goes | (a) Phase 4 as host API 13, with §9's netns, nftables deny list and resolver in its first commit; phase 3 builds leases, grants, the broker, the page and the pass-through (§17.1). (b) Phase 3 builds the launcher API and helper op with the deny list now: about twice the size, units tested with placeholder programs until phase 4 |
| 2 | `render` leases | (a) Reserved (400 `unsupported_kind`) until GPU drawing returns with zero-copy (§1, §5). (b) Built now, with render slots per GPU |
| 3 | API rank against load | (a) Rank first, the least used device within a rank (NVENC measured 6 ms faster than VA-API, §2.4). (b) The least used device first, rank as the tie-break |
| 4 | Default slots | (a) NVENC 4, VA-API 4, V4L2 1, CPU max(1, ⌊cores ÷ 4⌋), changed per device in the page. (b) Unlimited until an administrator sets a number. (c) 1 per device until set |
| 5 | Rescan while leases exist | (a) Skip leased devices (helper `hardware` 3; works after a helper restart, which phase 4 needs anyway). (b) Refuse, with "End leases and rescan" in the page (no helper change). (c) Wait until the leases end |
| 6 | Software encoding and grants | (a) The CPU is a device that needs a grant. (b) Every app may lease software slots |
| 7 | Which WebSocket paths | (a) Only those in the signed manifest's `webSockets`. (b) Any path below `apiPrefix`, for every app |
| 8 | Grants after an uninstall | (a) Removed; a reinstall starts with none. (b) Kept, as group app rules are |
| 9 | An account per lease | (a) Required (`userId`), so access loss and the activity log follow a person. (b) Optional, for an app's own background work |
| 10 | The live check's two apps | (a) RAST AI and RAST Web on prod, granted for the check and taken back after, with the maintainer's OK. (b) Only on a run-local instance, seeded with this server's cached probe (its RAST runs outside `rast.service`, so the helper answers it no probe) |

### 17.17 Follow-up: Install button

The maintainer asked why "needs a package" leaves the installing to them.
A video row now carries `install` beside `hint`: `{package, version}` for a
package on a fixed list (the GStreamer plugin packages, `gstreamer1.0-libav`,
the Intel and Mesa VA drivers, `libnvidia-encode-<major>` and
`libnvidia-decode-<major>`), or `null`. A missing element whose plugin and
driver files are present gets `null`: the page says "Not supported by this
GPU". `GET /api/hardware` adds the distinct packages as top-level `install`.
The stored probe stays compatible (`install` defaults to `null`, format 1);
rows stored before the button show their hint until the next scan.

`POST /api/hardware/install {package}` (administrators, CSRF) accepts only a
package the current probe suggests: 404 `not_suggested` otherwise, 409
`in_progress` while an install or a scan runs. It starts a job that runs apt
in the unit `rast-component-hw-<package>` through the root helper (the
server-components code, shared), then starts a Rescan. The script is built
from validated tokens only. Before any install apt simulates it
(`apt-get -s`) and the script refuses when a package would be removed.
NVIDIA libraries add the §12 rule: the script finds the candidate whose
upstream version equals the loaded kernel module's (`apt-cache madison`),
simulates that exact version and refuses when the plan would upgrade,
downgrade or remove any installed package ("apt would also change the NVIDIA
driver; install it at a time the server can restart"). Only then does it
install `<package>=<version>`. The check fails closed (only grep's "no
match" goes on), apt's output is read with `printf`, the unit runs with
`LC_ALL=C.UTF-8`, and the real install adds `--no-remove`, so a plan that
changed while apt waited for the dpkg lock still removes nothing (and,
without `--allow-downgrades`, downgrades nothing). The install claim is
released when the job ends, never runs or panics.

### 17.18 Follow-up: Install on every distribution

Status: built and reviewed, pending deploy (plan 2026-12-06, on main at
0d7590f; branch `feat/hardware-install-distros`; security review: approve with
low findings, fixed).

The maintainer decided on 2026-12-06: "One install should install according
to the server they use, Debian or Ubuntu or anything else, without apt."
The Install button reads the distribution from `/etc/os-release` and uses its
own package manager (apt, dnf, zypper or pacman), with a package-name table
per distribution family and §17.17's simulate-then-guard rule on each.
NVIDIA's encode and decode libraries come straight from NVIDIA, at exactly
the loaded driver's version, when the distribution has no matching package;
they stay in RAST's data folder, outside every package manager. RAST runs
only on Linux with systemd (`docs/COMPATIBILITY.md`), so these four managers
and NVIDIA's download are the whole picture.

#### 17.18.1 Decisions

- Probe rows name a neutral need (`intel-va-driver`), never a package. RAST
  turns needs into package names when it builds the report, from the
  distribution it reads at that moment. Rows stored before this change keep
  working (§17.18.3).
- One Install per suggestion. For NVIDIA libraries the job tries the
  distribution first and continues with NVIDIA's download by itself when the
  distribution has no package at the loaded version, the driver came from
  outside the package manager, or the plan would change the driver
  (§17.18.5).
- The same rules on every manager: a script built from validated tokens only,
  a simulation first, a guard that fails closed, a real install that keeps
  every installed package, and a success check by exit code. On dnf, zypper
  and pacman the plan may only add packages; apt keeps §17.17's rule (no
  removals; for NVIDIA also no upgrades or downgrades).
- Repositories stay the administrator's choice. RAST reads which ones are
  enabled; for a package from a repository that is off, the page names the
  repository and links its official how-to (open question 1).
- NVIDIA's download is checked (TLS to `download.nvidia.com`, NVIDIA's own
  `.sha256sum`, size, ELF headers), unpacked by RAST's own code in a locked
  unit without network, and kept root-owned in
  `<data_dir>/hardware/nvidia/<version>/`. Only RAST's encoder units see it,
  through `LD_LIBRARY_PATH`; `/etc/ld.so.conf.d` and the system's library
  folders stay as they are.
- No new `rast.toml` key, route or table. One new crate (`ruzstd`, a pure
  Rust zstd decoder). Helper protocol `hardware` 4.

#### 17.18.2 Distribution detection

`src/hardware/distro.rs` (new) reads below the inventory's root (`/` in
production, a fixture root in tests):

- `etc/os-release`, else `usr/lib/os-release` (the os-release order), at most
  64 KiB. Lines `KEY=value`; values plain or in `"…"` / `'…'` with the
  spec's backslash escapes (`\"`, `\\`, `` \` ``, `\$`); comment lines and
  other keys are skipped. Kept: `ID`, `ID_LIKE`, `VERSION_ID`, `PLATFORM_ID`,
  `VARIANT_ID`, `PRETTY_NAME`. `ID` and `ID_LIKE` tokens and `VERSION_ID`
  match `[a-z0-9._-]{1,32}` (a token that fails is dropped); `PRETTY_NAME` is
  shown, at most 80 characters, control characters removed.
- The family: `ID` first, then each `ID_LIKE` token in order; the first known
  one wins.

| Family | Matched by | Flavor | Examples (`ID` / `ID_LIKE`; "rec." = recorded 2026-12-06) |
| --- | --- | --- | --- |
| apt | `debian`, `ubuntu` | `ubuntu` when `ID` or `ID_LIKE` holds `ubuntu`, else `debian` | `ubuntu` / `debian` (this server); `debian` (Debian 12, rec.); `linuxmint` / `ubuntu debian`; `pop` / `ubuntu debian`; `raspbian` / `debian` |
| dnf | `fedora`, `rhel`, `centos`, `rocky`, `almalinux`, `ol` | `el` when `PLATFORM_ID` starts with `platform:el` or `ID` is `rhel`, `centos`, `rocky`, `almalinux` or `ol`; `fedora` when `PLATFORM_ID` starts with `platform:f`; any other dnf system counts as unknown | `fedora`, `platform:f44` (Fedora 44, rec.); `rocky` / `rhel centos fedora`, `platform:el9` (Rocky 9.9, rec.); `rhel` / `fedora`; `ol` / `fedora` |
| zypper | `opensuse-*`, `suse`, `sles` | `opensuse` | `opensuse-tumbleweed` / `opensuse suse` (Tumbleweed 20261204, rec.); `opensuse-leap` / `suse opensuse`; `sles` / `suse` |
| pacman | `arch` | `arch` | `arch` (rec.); `manjaro` / `arch`; `endeavouros` / `arch`; `cachyos` / `arch` |

RHEL and Oracle Linux name only `fedora` in `ID_LIKE`, so `ID` and
`PLATFORM_ID` decide the dnf flavor.

- The manager must be there, by absolute path: `/usr/bin/apt-get` and
  `/usr/bin/dpkg-query`; `/usr/bin/dnf` and `/usr/bin/rpm` (dnf 5 when
  `/usr/bin/dnf5` exists, else dnf 4); `/usr/bin/zypper` and `/usr/bin/rpm`;
  `/usr/bin/pacman`.
- Image-based systems add packages another way: `/run/ostree-booted` (Fedora
  Atomic, CoreOS: `rpm-ostree`), or `/usr/sbin/transactional-update` with `/`
  mounted read-only in `proc/self/mountinfo` (openSUSE MicroOS, Aeon:
  `transactional-update`). They count as `immutable`, without a manager.
- Enabled repositories (§17.18.4), from the manager's own files only: apt
  `etc/apt/sources.list`, `sources.list.d/*.list` and deb822 `*.sources`
  (`Enabled: no` honoured) for components; dnf `etc/yum.repos.d/*.repo`
  sections and `enabled=` (on when absent); zypper `etc/zypp/repos.d/*.repo`
  (`enabled=`, the `baseurl` host); pacman needs none. At most 64 files of
  64 KiB.
- All of this is file reads, at each report, cached for 10 s. The one command
  is the NVIDIA driver's package owner (§17.18.5), cached per inventory
  fingerprint.

`GET /api/hardware` adds `system`: `{name, id, versionId, family, flavor,
manager, immutable, nvidiaDownload}`. `nvidiaDownload` is true when an NVIDIA
module is loaded and RAST runs on `x86_64` or `aarch64`.

On an unknown distribution, without the manager, or on an image-based
system, each row still names its need (label and upstream project), the
NVIDIA libraries keep their Install (NVIDIA's download needs no manager), and
the page says once, under the encoders:

> RAST installs with apt, dnf, zypper and pacman. On <name> each encoder
> lists the software it needs by its project's name; NVIDIA's libraries
> install straight from NVIDIA.

Image-based systems get: "<name> adds packages with rpm-ostree (or
transactional-update) and a restart. Each encoder lists the software it
needs; NVIDIA's libraries install straight from NVIDIA."

#### 17.18.3 Needs

`src/hardware/needs.rs` (new). `hint()` in `video.rs` returns a `Need`
instead of a Debian package, and the hint text names the need's label.

| Need | What is missing | Label | Upstream |
| --- | --- | --- | --- |
| `gst-parsers` | `h264parse`, `h265parse`, `av1parse` (`libgstvideoparsersbad.so`) | GStreamer video parsers | GStreamer "bad" plugins |
| `gst-va` | `libgstva.so` | GStreamer VA-API plugin | GStreamer "bad" plugins |
| `gst-nvcodec` | `libgstnvcodec.so` | GStreamer NVIDIA plugin | GStreamer "bad" plugins |
| `gst-v4l2` | `libgstvideo4linux2.so` | GStreamer V4L2 plugin | GStreamer "good" plugins |
| `h264-encoder` | `x264enc` and `openh264enc` | Software H.264 encoder | x264 or OpenH264 |
| `h264-decoder` | `avdec_h264` and `openh264dec` | Software H.264 decoder | FFmpeg (gst-libav) or OpenH264 |
| `intel-va-driver` | `iHD_drv_video.so`, or a build without encoders (below) | Intel VA-API driver | Intel media-driver |
| `amd-va-driver` | `radeonsi_drv_video.so`, or a Mesa build without H.264/HEVC (below) | AMD VA-API driver | Mesa |
| `nvidia-encode` | `libnvidia-encode.so.1` at the module's version | NVIDIA video encoding library | NVIDIA driver |
| `nvidia-decode` | `libnvcuvid.so.1` at the module's version | NVIDIA video decoding library | NVIDIA driver |
| `gst-tools` | `/usr/bin/gst-launch-1.0` (probe state `no-tool`) | GStreamer tools | GStreamer |

The needs are named by function, because families cut packages differently:
Arch ships the VA plugin alone (`gst-plugin-va`) and the parsers and the
NVIDIA plugin in `gst-plugins-bad-libs`; Fedora's and openSUSE's software
H.264 is OpenH264. Several needs can share one package; the report lists
each package once.

- `VideoResult` gains `need: {id, version}` (`version` only for the NVIDIA
  needs: the module's version), `#[serde(default)]`, so the stored probe
  stays format 1. New rows write `need` and leave `install` out; the API
  row's `install` is computed (§17.18.8).
- Rows stored before this change, and rows from a helper that has not
  restarted, carry §17.17's `install`. A fixed table maps them back:
  `gstreamer1.0-plugins-bad` → `gst-parsers` when `error` names a parser,
  else `gst-va` (api `vaapi`) or `gst-nvcodec` (api `nvenc`), else
  `gst-parsers`; `gstreamer1.0-plugins-good` → `gst-v4l2`;
  `gstreamer1.0-plugins-ugly` → `h264-encoder` (decode rows asked for it as
  the test's feeder); `gstreamer1.0-libav` → `h264-decoder`;
  `intel-media-va-driver-non-free` → `intel-va-driver`; `mesa-va-drivers` →
  `amd-va-driver`; `libnvidia-encode-<major>` / `libnvidia-decode-<major>`
  with their version → `nvidia-encode` / `nvidia-decode`. Other names map to
  nothing, as an unlisted package does today.
- Detection reads more folders, so plugins and drivers outside Debian's
  multiarch paths count (`detect.rs`): GStreamer plugins also in
  `usr/lib/gstreamer-1.0` (Arch); VA drivers also in `usr/lib/dri` (Arch),
  `usr/lib64/dri` (Fedora, RHEL family, openSUSE), `usr/lib64/dri-nonfree`
  and `usr/lib64/dri-freeworld` (RPM Fusion). The NVIDIA library folders
  already cover `usr/lib64` and `usr/lib`; RAST's own folder joins them
  (§17.18.7). Recorded paths: Fedora 44 `/usr/lib64/gstreamer-1.0/`,
  `/usr/lib64/dri/radeonsi_drv_video.so` (in `mesa-dri-drivers`, which
  provides `mesa-va-drivers` since Fedora 44); RPM Fusion
  `/usr/lib64/dri-nonfree/iHD_drv_video.so`,
  `/usr/lib64/dri-freeworld/radeonsi_drv_video.so`; Arch
  `/usr/lib/gstreamer-1.0/`, `/usr/lib/dri/`, `/usr/lib/libnvidia-encode.so.1`;
  Tumbleweed `/usr/lib64/gstreamer-1.0/`, `/usr/lib64/dri/`.
- Builds without encoders. Fedora's own Mesa leaves out the H.264, HEVC and
  VC-1 VA-API codecs (RPM Fusion's `mesa-va-drivers-freeworld` carries them),
  and Fedora's `libva-intel-media-driver` is built without Intel's non-free
  kernels (RPM Fusion's `intel-media-driver` has them). When an element is
  missing on a dnf system and the only driver file is the distribution's own
  build (`usr/lib64/dri/…`, nothing in `dri-freeworld` or `dri-nonfree`), the
  row needs the full driver instead of showing "Not supported by this GPU".
  The rule needs the family, so `Inventory` gains `os: {id, idLike,
  platformId}`, read by RAST and by the helper alike. openSUSE's `Mesa-libva`
  joins the rule if the container run (§17.18.11) shows it lacks H.264/HEVC.

#### 17.18.4 Package names per family

Researched on 2026-12-06 with the package managers themselves in throwaway
containers (Fedora 44 with dnf 5.4.6, Rocky Linux 9.9 with dnf 4.14.0,
openSUSE Tumbleweed 20261204 with zypper 1.14.102, Arch 2026-11-29 with
pacman 7.1.0, Debian 12), Fedora's mdapi file lists, archlinux.org file lists
and RPM Fusion's Fedora 44 trees. The container run of 2026-12-06
(`scripts/test-hardware-install.sh`, §17.18.11) settled these points: `gstreamer-utils`
exists on Tumbleweed; `libopenh264` needs `repo-openh264` on Leap 16; `rpm -qf`
answers an unprivileged user on a read-only root (Fedora 44, Rocky 9; fixtures
`tests/fixtures/install/rpm/`); dnf 4 waits for a lock holder ("Waiting for
process with pid …"); EL 9's default repositories have no `intel-media-driver`
(RPM Fusion for EL is needed); Ubuntu's `dpkg-query -S` prints
`libnvidia-compute-595:amd64: /usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07`,
so the marker is the versioned file, never the `.so.1` link (tested in
`distro::tests::the_ubuntu_owner_line_and_the_versioned_marker`). Not yet
recorded: Fedora's `h264-decoder`, `intel-media-driver` from RPM Fusion for EL,
EL 10 AMD VA-API, Mesa-libva codecs, the dnf 5 lock wait, other zypper
"The following …" headers, dnf 4 `Removing:`/`Downgrading:` lines. AlmaLinux 10
prints dnf 4's format (`Transaction Summary` without a colon).

| Need | apt: Debian | apt: Ubuntu | dnf: Fedora | dnf: RHEL family | zypper: openSUSE | pacman: Arch |
| --- | --- | --- | --- | --- | --- | --- |
| `gst-parsers`, `gst-va`, `gst-nvcodec` | `gstreamer1.0-plugins-bad` | `gstreamer1.0-plugins-bad` | `gstreamer1-plugins-bad-free` (holds `va`, `nvcodec`, `videoparsersbad`) | `gstreamer1-plugins-bad-free` (AppStream 1.22; holds all three) | `gstreamer-plugins-bad` (holds all three and `openh264`) | `gst-plugin-va` for `gst-va`; `gst-plugins-bad-libs` for the parsers and `nvcodec` |
| `gst-v4l2` | `gstreamer1.0-plugins-good` | same | `gstreamer1-plugins-good` | `gstreamer1-plugins-good` | `gstreamer-plugins-good` | `gst-plugins-good` |
| `h264-encoder` | `gstreamer1.0-plugins-ugly` (x264) | same (universe) | `gstreamer1-plugin-openh264` (`fedora-cisco-openh264`, on by default) | `gstreamer1-plugin-openh264` (EPEL's `epel-cisco-openh264`) | `gstreamer-plugins-bad` (`openh264enc`; `libopenh264` from `repo-openh264`, on by default (recorded on Leap 16: with it off, `No provider of 'libopenh264' found.`, exit 104); the OSS `gstreamer-plugins-ugly` carries no x264) | `gst-plugins-ugly` (x264) |
| `h264-decoder` | `gstreamer1.0-libav` | same | `gstreamer1-plugin-openh264` (`openh264dec`; whether ffmpeg-free behind `gstreamer1-plugin-libav` decodes H.264: not yet recorded) | `gstreamer1-plugin-openh264` (EPEL) | `gstreamer-plugins-bad` (`openh264dec`) | `gst-libav` |
| `intel-va-driver` | `intel-media-va-driver-non-free` (non-free) | `intel-media-va-driver-non-free` (multiverse) | `intel-media-driver` (RPM Fusion nonfree) | `intel-media-driver` (RPM Fusion nonfree for EL: not yet recorded; EL 9's default repositories have none, recorded as `No match for argument: intel-media-driver`) | `intel-media-driver` (OSS) | `intel-media-driver` |
| `amd-va-driver` | `mesa-va-drivers` | `mesa-va-drivers` | `mesa-va-drivers-freeworld` (RPM Fusion free) | none offered: EL 9's AppStream Mesa has no VA drivers (recorded); EL 10: not yet recorded | `Mesa-libva` (OSS; codecs: not yet recorded) | `mesa` (the VA drivers live in it now) |
| `nvidia-encode`, `nvidia-decode` | `libnvidia-encode1`, `libnvcuvid1` (non-free) | `libnvidia-encode-<major>[-server]`, `libnvidia-decode-<major>[-server]` (restricted) | `xorg-x11-drv-nvidia[-<branch>xx]-cuda-libs` (RPM Fusion nonfree; both libraries and `libcuda` in one package, epoch 3) or `nvidia-driver-cuda-libs` (NVIDIA's CUDA repository) | as Fedora | `nvidia-video-G06` (driver ≤ 580) or `nvidia-video-G07` (595 and later), NVIDIA's openSUSE repository | NVIDIA's download: `nvidia-utils` always carries both, so a missing one means the driver came from elsewhere |
| `gst-tools` | `gstreamer1.0-tools` | same | `gstreamer1` | `gstreamer1` | `gstreamer-utils` (recorded: `gstreamer-utils-1.28.9` on Tumbleweed) | `gstreamer` |

The tables live in `needs.rs` as constants: per family and flavor, per need,
a list of `{package, repository}` in order. The report takes the first entry
whose repository is enabled; with none enabled it shows the first entry and
its repository line. NVIDIA entries never wait for a repository: with theirs
off, the suggestion is NVIDIA's download.

Repositories RAST recognises (read only, never changed):

| Repository | Family | Enabled when | Page line ("…, then Rescan.") |
| --- | --- | --- | --- |
| Debian non-free | apt, Debian | a `deb` source of the release lists `non-free` | "Available from Debian's non-free section: add non-free to the Components line in /etc/apt/sources.list.d/debian.sources" (link: wiki.debian.org/SourcesList) |
| Ubuntu universe, multiverse | apt, Ubuntu | the component is listed | "Available from Ubuntu's multiverse section: sudo add-apt-repository multiverse" |
| RPM Fusion free, nonfree | dnf | section `rpmfusion-free[-updates]` (resp. `nonfree`) enabled | "Available from RPM Fusion nonfree: rpmfusion.org/Configuration has the command" |
| Fedora's OpenH264 | dnf, Fedora | section `fedora-cisco-openh264` enabled | "Available from Fedora's OpenH264 repository: sudo dnf config-manager setopt fedora-cisco-openh264.enabled=1" (dnf 4: `--set-enabled fedora-cisco-openh264`) |
| EPEL, EPEL OpenH264 | dnf, RHEL family | section `epel` (resp. `epel-cisco-openh264`) enabled | "Available from EPEL: docs.fedoraproject.org/en-US/epel has the steps" |
| openSUSE OpenH264 | zypper | an enabled repository on `codecs.opensuse.org` | "Available from openSUSE's OpenH264 repository: sudo zypper modifyrepo --enable repo-openh264" |
| NVIDIA's CUDA and openSUSE repositories | dnf, zypper | `baseurl` on `developer.download.nvidia.com` / `download.nvidia.com/opensuse` | none: NVIDIA's download covers these libraries |

#### 17.18.5 NVIDIA libraries from the distribution

A distribution package is right only when the loaded driver came from the
same package manager. RAST finds the package that owns the driver's
userspace and picks the matching library package; otherwise the suggestion is
NVIDIA's download.

- The marker file: the first of `libnvidia-ml.so.<v>`, `libcuda.so.<v>` and
  `libnvidia-glcore.so.<v>` (`<v>` = `/sys/module/nvidia/version`) found in
  the NVIDIA library folders (`detect.rs` gains `glcore`, outside the
  mismatch check). Its path must match
  `/usr/lib(64)?(/(x86_64|aarch64)-linux-gnu)?/lib(nvidia-ml|cuda|nvidia-glcore)\.so\.<v>`.
- The owner, by RAST itself (unprivileged, `LC_ALL=C`, 5 s, cached per
  fingerprint; `components.rs` runs `dpkg-query` the same way):
  `dpkg-query -S <marker>` (first field, `:amd64` stripped), `rpm -qf --qf
  "%{NAME}\n" <marker>`; pacman needs none. `rpm -qf` answers as an
  unprivileged user on a read-only root (recorded); a file nobody owns or a
  missing one gives no owner, and the suggestion is NVIDIA's download.

| Family | Owner (pattern) | Encode package | Decode package |
| --- | --- | --- | --- |
| apt, Ubuntu names | `libnvidia-(compute\|gl\|extra\|common)-<major>(-server)?` | `libnvidia-encode-<major>[-server]` | `libnvidia-decode-<major>[-server]` |
| apt, Debian names | `libnvidia-ml1`, `libcuda1`, `libnvidia-glcore` | `libnvidia-encode1` | `libnvcuvid1` |
| dnf, RPM Fusion | `xorg-x11-drv-nvidia(-<branch>xx)?(-cuda)?-libs` | `xorg-x11-drv-nvidia[-<branch>xx]-cuda-libs` | the same package |
| dnf, NVIDIA's repository | `nvidia-driver(-cuda)?-libs`, `libnvidia-ml` | `nvidia-driver-cuda-libs` | the same package |
| zypper | `nvidia-(compute\|gl\|video\|common)-G0<d>` | `nvidia-video-G0<d>` | the same package |
| pacman, any other owner, no owner | — | NVIDIA's download | NVIDIA's download |

The suggestion is then `{package, version: <v>, source: "distro", fallback:
"nvidia"}`. The script checks the owner again as root (`dpkg -S` / `rpm -qf`
exit 0), finds the exact version, simulates and guards (§17.18.6). Each of
"no owner", "no package at <v>" and "the plan changes other packages" prints
`RAST: nvidia-download <nonce> <reason>` and exits 3; the job reads its nonce
in the unit's journal and goes on with §17.18.7 ("apt has no
libnvidia-encode-595 at 595.112.07; downloading from NVIDIA"). This replaces
§17.17's refusal "install it at a time the server can restart": the download
leaves the driver as it is. `nonce`: 16 hex characters from the claim.

#### 17.18.6 Install scripts per manager

`src/hardware/install/` (today's `install.rs` becomes `mod.rs`, plus
`scripts.rs` and `checks.rs`). Each script is one `sh -c` line inside
`unit_script` (`rast-component-hw-<package>`, as today) and follows these
rules, enforced by a test over every family, flavor and need:

- Only tokens from the tables, plus validated values: `<major>` (1–4 digits),
  `-server`, `<branch>xx` (3–4 digits), `G0<d>`, `<v>` (`valid_version`, equal
  to the loaded module), the nonce, the marker path.
- No `'` (the body sits in `'…'`), no `${` (systemd-run expands it, §17.17),
  no `$$` (systemd-run turns it into `$`), no backtick, no newline, under
  4096 bytes. `%` passes unchanged: on this server (systemd 259)
  `systemd-run --pipe -- /bin/sh -c 'printf "%s|%u" arg'` reached the shell
  as written, which pacman's `--print-format "%n %v"` relies on.
- Every refusal prints one `E: ` line, so `unit_error_line` keeps working for
  all managers.
- A `plan_only` variant of each script stops after the guard with `RAST: plan
  ok` and skips the refresh; tests and container runs use it (§17.18.11).

| Step | apt | dnf (4 and 5) | zypper | pacman |
| --- | --- | --- | --- | --- |
| Refresh | `apt-get update -q \|\| true` | `dnf -q makecache \|\| true` | `zypper -n -q refresh \|\| true` (new repository keys are not accepted) | none: never `-Sy` |
| Exact version (NVIDIA) | `apt-cache madison` loop of §17.17 | `dnf -q repoquery --available <pkg>-<v>` prints a line | the dry run of `"<pkg>=<v>"` exits 104 when absent (recorded: `No provider of 'intel-media-driver=26.2.1' found.`) | — (NVIDIA's download) |
| Target | `<pkg>` / `"<pkg>=$ver"` | `<pkg>` / `<pkg>-<v>` (recorded: `xorg-x11-drv-nvidia-cuda-libs-620.73.04` resolved to `3:620.73.04-1.fc44`) | `<pkg>` / `"<pkg>=<v>"` (version without release; recorded) | `<pkg>` |
| Simulate | `apt-get -s install --no-install-recommends <t>` (exit 100 on error) | `dnf install --assumeno --setopt=install_weak_deps=False <t>`; always exits 1 (recorded), so the output decides: a `Transaction Summary` line means a plan, `Nothing to do.` means installed already | `zypper -n --no-refresh install --dry-run --no-recommends <t>` (exit 0; 104 not found); `Nothing to do.` (recorded, exit 0) means installed already: `RAST: <pkg> is installed already`, exit 0, no install, then the success check | `test -e /var/lib/pacman/sync/core.db`; `pacman -Qu` must print nothing; then `pacman -S --needed --noconfirm --print-format "%n %v" <t>` |
| Guard (refused) | plain: `^(Remv\|Purg) `; NVIDIA: also `^Inst [^ ]+ \[` (unchanged) | any header `^[A-Z][A-Za-z ]*:$` other than `Updating and loading repositories:`, `Installing:`, `Installing dependencies:`, `Installing weak dependencies:`, `Transaction Summary:`; any `^ +replacing ` line | any `^The following ` line other than `NEW package(s) … going to be installed:` and `… will not be installed` | `pacman -Qu` printed a line (updates waiting); a printed target that `pacman -Q` knows (installed already) |
| Message | §17.17's | plain: "dnf would also update installed packages; update the server (dnf upgrade), then Install" | "zypper would also change installed packages; update the server (zypper dup or up), then Install" | "pacman lists updates for this server; update it (pacman -Syu), then Install" |
| Install | `apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 <t>` | `dnf install -y --setopt=install_weak_deps=False <t>` (without `--allowerasing`, dnf stops rather than erase) | `zypper -n --no-refresh install --no-recommends <t>` | `out=$(pacman -S --needed --noconfirm --noprogressbar <t> 2>&1)`, printed afterwards, same exit status. The plan (`--print`) cannot see conflicts; the real run stops at one (`--noconfirm` answers "Remove …? [y/N]" with no; recorded: `unresolvable package conflicts detected`, `failed to prepare transaction (conflicting dependencies)`). On a non-zero exit with one of those phrases the script adds `E: pacman would have to remove a conflicting package; nothing was installed` |
| Lock | `DPkg::Lock::Timeout=600` | dnf waits for another dnf by itself (dnf 4 says "Waiting for process with pid"); dnf 5 checked in the container run; the job's hour bounds both | `ZYPP_LOCK_TIMEOUT=600` before `zypper`; exit 7 → "zypper is busy; try again when the other package tool is done" | a loop of 2 s steps while `/var/lib/pacman/db.lck` exists, up to 600 s, then "pacman is busy (/var/lib/pacman/db.lck)"; a lock left by a crash needs the administrator |
| Success (helper `run`, not systemd-run) | `dpkg-query -W -f='${db:Status-Abbrev}' <pkg>` = `ii` | `rpm -q <pkg>` (NVIDIA `<pkg>-<v>`), exit 0 | `rpm -q <pkg>` (NVIDIA `<pkg>-<v>`), exit 0 | `pacman -Q <pkg>`, exit 0 |

apt's plain guard refuses removals only: dependency upgrades go on (live on
prod, reviewed; the recorded Debian `upgrade` plan goes on for plain packages
and refuses for NVIDIA libraries). For NVIDIA packages the dnf and zypper
guards are the same (only additions) and apt keeps its stricter NVIDIA guard; a refusal exits 3 with the
`RAST: nvidia-download` line instead of `E:`.

Recorded output the guards are tested on (trimmed recordings are in
`tests/fixtures/install/<manager>/<distro>-<case>.txt`: a `# key: value` header
with manager, flavor, package, mode, decision and the line it says, then the
tool calls as logged; `guards_on_recorded_output` stubs each tool to answer
exactly the recorded command lines):

```
# apt, Debian 12
Inst libssl3 (3.0.22-1~deb12u2 Debian-Security:12/oldstable-security [amd64])
Inst dmsetup (2:1.02.185-2 Debian:12.15/oldstable [amd64]) []
E: Package 'intel-media-va-driver-non-free' has no installation candidate   (exit 100, non-free off)
libnvidia-encode1 | 535.309.01-0+deb12u1 | http://deb.debian.org/debian-security bookworm-security/non-free amd64 Packages

# dnf 5.4.6, Fedora 44 (gstreamer1 1.28.1 installed first, so expat needed an update)
Package                           Arch   Version                      Repository                 Size
Upgrading:
 expat                            x86_64 0:2.9.0-1.fc44               updates               349.6 KiB
   replacing expat                x86_64 0:2.7.3-2.fc44               fedora                316.8 KiB
Installing:
 gstreamer1-plugins-bad-free      x86_64 0:1.28.9-1.fc44              updates                10.2 MiB
Installing dependencies:
Transaction Summary:
 Installing:       146 packages
 Upgrading:          1 package
 Replacing:          1 package
Operation aborted by the user.                                              (exit 1)
Failed to resolve the transaction:
No match for argument: gstreamer1-plugins-ugly                              (exit 1, RPM Fusion off)
Nothing to do.                                                              (exit 0)

# dnf 4.14.0, Rocky 9.9
Installing:
Installing dependencies:
Transaction Summary
Install  78 Packages
Operation aborted.                                                          (exit 1)

# zypper 1.14.102, Tumbleweed
The following 295 NEW packages are going to be installed:
295 new packages to install.
Backend:  classic_rpmtrans --dry-run                                        (exit 0)
The following package is going to be upgraded:
The following package is going to be REMOVED:
No provider of 'intel-media-driver=26.2.1' found.                           (exit 104)

# pacman 7.1.0, Arch (image of 2026-11-29 after -Sy)
archlinux-keyring 20260909-1 -> 20261204-1          (pacman -Qu, 11 lines, exit 0)
libunwind 1.8.3-1                                   (--print-format "%n %v" gst-plugin-va, 40 lines, exit 0)
error: target not found: no-such-pkg                (exit 1)
error: package 'gst-plugin-va' was not found        (pacman -Q, exit 1)
```

The apt line `Inst dmsetup (…) []` passes the NVIDIA guard (`\[` must follow
the name directly). Before any sync, `pacman -Qu` prints only warnings and
exits 1; the `core.db` check catches that case first ("pacman has no package
lists yet; update the server (pacman -Syu), then Install").

#### 17.18.7 NVIDIA libraries from NVIDIA

**Source.** `https://download.nvidia.com/XFree86/Linux-<arch>/<v>/` with
`<arch>` from RAST's own build (`x86_64`, `aarch64`):

- x86_64: `NVIDIA-Linux-x86_64-<v>-no-compat32.run` (no 32-bit libraries;
  595.112.07: 316,359,348 bytes), else `NVIDIA-Linux-x86_64-<v>.run`
  (423,351,953 bytes) when the first answers 404.
- aarch64: `NVIDIA-Linux-aarch64-<v>.run` (no `-no-compat32` file exists;
  recorded 404).
- The checksum: the same name plus `.sha256sum`, one line `<64 hex>  <file>`
  (recorded for 595.112.07, 580.95.05, 535.274.02 and 470.256.02, both
  architectures). Driver versions published only under `/tesla/` carry no
  checksum file (recorded 404); for them the page says "NVIDIA publishes no
  checksum for this driver version; install the libraries with the server's
  package manager".

**Download (RAST, in the install job).** With the `ureq` client RAST already
has (rustls): HTTPS only, host `download.nvidia.com` only, no redirects to
other hosts, 30 s connect and 60 s idle timeouts. The checksum file first (at
most 4 KiB, parsed strictly), then a free-space check (`statvfs` on the data
folder: the file's length plus 256 MiB), then the file streamed into
`<data_dir>/hardware-downloads/<file>.part` (rast, 0600, folder 0700) with
SHA-256 on the fly, at most 768 MiB, `Content-Length` matched. Progress every
MiB: "Downloading from NVIDIA: 120 of 302 MB". A `.part` left by a restart
resumes with `Range` (Akamai answers `accept-ranges: bytes`) after hashing
what is there. A matching hash renames it to `.run`; a mismatch deletes it
and fails the job.

**Unpacking (helper op `hardware` 4: `{"do":"nvidia-libs","version":"<v>",
"arch":"<arch>","sha256":"<hex>","want":["encode","decode","cuda"?]}`).**

1. The helper opens `hardware-downloads/<file>` from the data folder with
   `openat` and `O_NOFOLLOW` (as `apps.rs` opens app folders): the folder and
   the file owned by RAST's uid, a regular file, at most 768 MiB. It hashes
   the file itself and compares; it checks `/sys/module/nvidia/version` still
   says `<v>`.
2. It starts the unpack unit, the file as its stdin:
   `systemd-run --quiet --wait --pipe --collect
   --unit=rast-hw-nvidia-unpack-<n> -p DynamicUser=yes -p PrivateNetwork=yes
   -p IPAddressDeny=any -p RestrictAddressFamilies=AF_UNIX -p
   PrivateDevices=yes -p ProtectSystem=strict -p ProtectHome=yes -p
   InaccessiblePaths=-<data_dir> -p NoNewPrivileges=yes -p
   CapabilityBoundingSet= -p MemoryDenyWriteExecute=yes -p
   SystemCallFilter=@system-service -p MemoryMax=256M -p TasksMax=4 -p
   RuntimeMaxSec=300 -p LimitCORE=0 -- <rast> hardware nvidia-unpack
   --arch <arch> --version <v> --want encode,decode[,cuda]`. The binary is
   RAST's own, checked as in §15.6. NVIDIA's installer, its shell header and
   its bundled `zstd` never run.
3. `nvidia-unpack` (`src/hardware/makeself.rs`) reads the makeself header
   (at most 2 MiB): `skip=<n>` within the first 16 lines, `label="NVIDIA
   Accelerated Graphics Driver for Linux-<arch> <v>"` and
   `targetdir=NVIDIA-Linux-<arch>-<v>[-no-compat32]` exactly. The payload
   starts after line `skip − 1` and must begin with zstd's magic `28 b5 2f
   fd`. Recorded for 595.112.07 `-no-compat32`: `skip=1018`, payload at byte
   160,538, "Uncompressed size : 1065263 KB", "Compression : zstd"; tar names
   without `./` (`firmware/`, `firmware/gsp_ga10x.bin` first) except one
   folder entry `./` (the tenth), which the reader passes over; any other
   name with a `.` or `..` part is refused. `rast hardware nvidia-unpack`
   runs on the process's one thread, before any async runtime, so the unit's
   `TasksMax=4` holds (checked offline on 2026-12-07: the real 595.112.07
   file unpacks, and its encode and decode libraries are byte-identical to
   Ubuntu's `libnvidia-encode-595` and `libnvidia-decode-595`; an NVENC test
   encode loaded them from RAST's folder through `LD_LIBRARY_PATH`). 535.274.02,
   550.163.01, 570.195.03 and 580.95.05 use zstd too; 470.256.02 uses xz
   (open question 5). It decodes with `ruzstd`, walks the tar with the `tar`
   crate (at most 2 GiB and 4096 entries), and writes out only regular files
   whose name is exactly one of `libnvidia-encode.so.<v>`,
   `libnvcuvid.so.<v>`, and, when asked, `libcuda.so.<v>` and
   `libnvidia-ptxjitcompiler.so.<v>`. Each must start with an ELF64
   little-endian `ET_DYN` header for the architecture (`e_machine` 62 or 183)
   and stay within its cap (encode 16 MiB, nvcuvid 128 MiB, cuda 256 MiB,
   ptxjitcompiler 128 MiB). Stdout: `RAST-NVIDIA-LIBS 1\n`, then per file
   `<name> <size>\n<bytes>`, then `END\n`; exit 0 only with every wanted file.
4. The helper accepts only that frame: the names asked for, sizes within the
   caps, at most 512 MiB together, the trailer, exit 0. It writes
   `<data_dir>/hardware/nvidia/.new-<v>/` (root, 0755; files 0644), adds the
   `.so.1` links (`libnvidia-encode.so.1 → libnvidia-encode.so.<v>` and so
   on), `SHA256SUMS` and `source.json` (`{version, arch, file, sha256,
   fetchedAt}`), syncs, and renames the folder to `<v>`. It answers with the
   files, sizes and hashes; RAST deletes the `.run`.

`cuda` (with `ptxjitcompiler`) is asked for only when the system has no
`libcuda.so.1` at `<v>`: GStreamer's NVIDIA plugin needs CUDA for both
encode and decode. One download serves both needs, so encode and decode
always come together.

**The folder.**

```
<data_dir>/hardware/                         root:root 0755
<data_dir>/hardware/nvidia/                  root:root 0755
<data_dir>/hardware/nvidia/<v>/              root:root 0755
    libnvidia-encode.so.<v>   libnvidia-encode.so.1 -> libnvidia-encode.so.<v>
    libnvcuvid.so.<v>         libnvcuvid.so.1 -> libnvcuvid.so.<v>
    (libcuda.so.<v>, libcuda.so.1, libnvidia-ptxjitcompiler.so.<v>, .so.1: only when asked)
    SHA256SUMS  source.json                  root:root 0644
<data_dir>/hardware-downloads/               rast:rast 0700, empty between installs
```

Before every use and every write, the helper walks `hardware`, `nvidia` and
`<v>` with `openat` and `O_NOFOLLOW` from the data folder: each owned by root
and writable by root only; inside, only the listed regular root-owned 0644
files and the four `.so.1` links naming their sibling. Anything else leaves
the folder unused (logged once; the row keeps its Install).

**Who sees it.**

- Detection: `NvidiaInfo` gains `rastFolder: {version, encode, decode,
  cuda}`, counted only when its version equals the loaded module. The system's
  own libraries win when both exist. The mismatch check ignores the folder.
  The fingerprint adds a line for it, so a new folder starts a new probe.
- The probe: NVENC test units get `--setenv=LD_LIBRARY_PATH=<data_dir>/hardware/nvidia/<v>`
  when the walk passes, and nothing else changes (GStreamer's NVIDIA plugin
  opens `libnvidia-encode.so.1`, `libnvcuvid.so.1` and `libcuda.so.1` by
  name; each unit builds a fresh registry). The data folder is 0751 on this
  server, so `DynamicUser` units reach the 0755 folder. `LD_LIBRARY_PATH`
  stays honoured under `NoNewPrivileges` and `DynamicUser` (no set-uid).
- Phase 4: the encoder unit of a session gets `BindReadOnlyPaths=<folder>`
  inside the `TemporaryFileSystem=<data_dir>:ro` it shares with app units,
  plus `Environment=LD_LIBRARY_PATH=<folder>`, from the helper's own walk.
  Chromium's unit gets neither. The metrics unit keeps NVML from the system.
- Nothing else: `/etc/ld.so.conf.d`, `ldconfig` and the system's library
  folders stay untouched.

**Cleanup and staleness.** After an unpack and at each probe start, the
helper removes `nvidia/<other>` when `/sys/module/nvidia/version` names
another version, and removes `nvidia/<v>` when the system itself now has
both libraries at `<v>`; with no NVIDIA module loaded it keeps everything.
Removal walks with `O_NOFOLLOW` and `unlinkat`, root-owned entries only.
After a driver update the folder still serves the old module until the
restart; after it, the module's new version leaves the folder uncounted, the
changed fingerprint starts a probe, the row needs the libraries at the new
version (another download of about 300 MB, or the distribution's package),
and that probe removes the old folder. RAST deletes leftover `.run` files and
`.part` files older than a day when it starts.

#### 17.18.8 API, audit, events

The row's `install` is computed when the report is built:

```json
{"need": "intel-va-driver", "label": "Intel VA-API driver", "upstream": "Intel media-driver",
 "package": "intel-media-driver", "manager": "dnf", "version": null,
 "source": "distro", "fallback": null,
 "repository": {"id": "rpmfusion-nonfree", "name": "RPM Fusion nonfree", "enabled": false,
                "url": "https://rpmfusion.org/Configuration"}}
```

NVIDIA on this server: `{"need": "nvidia-encode", "package":
"libnvidia-encode-595", "manager": "apt", "version": "595.112.07", "source":
"distro", "fallback": "nvidia", "repository": null}`; on Arch or an unknown
distribution: `{"package": "NVIDIA-Linux-x86_64-595.112.07", "manager": null,
"source": "nvidia", "fallback": null}`. Another need without a manager:
`package`, `manager` and `source` are `null` (label and upstream only). A
stored row of §17.17 maps through §17.18.3 first. `package` and `version`
keep their meaning, so a page loaded before the update still reads them.

`GET /api/hardware`:

- `system` (§17.18.2).
- `install[]`: one entry per distinct `package` that has an Install or a
  repository line: `{package, manager, version, source, fallback, repository,
  needs, labels, fixes, installing, jobId}`; `fixes` as in §17.17. With probe
  state `no-tool`, a `gst-tools` entry with empty `fixes`.

`POST /api/hardware/install {package}` accepts the `package` of a current
`install[]` entry, computed from the current probe, distribution and loaded
module (the NVIDIA module check of §17.17 stays):

| Answer | When |
| --- | --- |
| 200 `{jobId}` | the job started |
| 404 `not_suggested` | any other name |
| 409 `in_progress` | an install or a scan runs |
| 409 `repository_off` + `{repository}` | the entry's repository is off |
| 409 `helper_restart` | NVIDIA's download needs helper `hardware` 4 and the helper answers an older version (as §17.8's skip-list check) |
| 400 `bad_request` | a body other than `{package}` |

The job (kind `hardware.install`) says what it does: "Installing
intel-media-driver with dnf", "apt has no libnvidia-encode-595 at 595.112.07;
downloading from NVIDIA", "Downloading from NVIDIA: 120 of 302 MB",
"Unpacking NVIDIA's libraries", "Checking the encoders". A failed check in the
job (no space, checksum, unpack) ends it with one sentence.

Audit `hardware.install`, one line, no URL: "Intel VA-API driver:
intel-media-driver with dnf: installed"; "NVIDIA video encoding library:
NVIDIA-Linux-x86_64-595.112.07 from NVIDIA (sha256 8a0aa63b…): kept
libnvidia-encode.so.595.112.07, libnvcuvid.so.595.112.07"; with a fallback the
line starts with apt's reason; a failure ends with "failed (<E: line>)".

Events: unchanged. `hardware.changed` when a claim starts and ends, `job.*`
for progress. `docs/API.md` (Hardware) and `docs/TERMINAL.md` (`hardware` 4)
follow.

#### 17.18.9 Page

`hardware.ts`, `hardware-view.ts`, `types.ts`:

- General tab, one row per `install[]` entry: "Needs Intel VA-API driver"
  (the labels of its needs), the muted line `intel-media-driver · dnf`, and
  **Install**. NVIDIA from the distribution: `libnvidia-encode-595 · apt ·
  from NVIDIA when apt has no 595.112.07`. NVIDIA's download: `595.112.07 from
  NVIDIA · about 300 MB`.
- A repository that is off: the row's action is the line "Available from RPM
  Fusion nonfree: turn it on, then Rescan." with **How** (the official link)
  in place of Install.
- No manager: "Needs Intel VA-API driver (Intel media-driver)", and the note
  of §17.18.2 once.
- The NVIDIA note follows `need`, not `libnvidia-`: "Installs NVIDIA's video
  libraries at 595.112.07, the version of the driver now running: from apt
  when it has that version, else straight from NVIDIA into RAST's data
  folder. The driver stays as it is. NVIDIA's license applies." with a link to
  the `license.txt` of NVIDIA's folder for that version.
- Device page codec rows: "Needs <label>" with the same Install.
- The parse accepts §17.17's shape (`{package, version}` → `source:
  "distro"`, `manager: "apt"`).

#### 17.18.10 Tests

| Area | Tests |
| --- | --- |
| os-release and families | `hardware::distro::tests::{os_release_follows_the_spec, families_from_id_and_id_like, el_and_fedora_by_platform_id, a_missing_manager_is_none, image_based_systems_have_no_manager, unknown_systems_name_needs_only, repositories_from_apt_sources, repositories_from_yum_and_zypp_files}` over `tests/fixtures/os-release/<name>` for Ubuntu 26.04, Debian 12 and 13, Mint 22, Pop 24.04, Raspberry Pi OS, Fedora 44, Fedora Silverblue (`run/ostree-booted`), Rocky 9.9, AlmaLinux 10, RHEL 10, Oracle 9, CentOS Stream 10, Tumbleweed, Leap 16.0, SLES 16, MicroOS, Arch, Manjaro, EndeavourOS, NixOS and Alpine (both unknown); repository fixtures beside them |
| Needs | `hardware::needs::tests::{every_need_has_a_package_or_a_reason_per_family, packages_are_plain_tokens, nvidia_packages_follow_the_owner, a_repository_that_is_off_shows_its_line, nvidia_entries_never_wait_for_a_repository, rows_from_the_install_button_map_to_needs, builds_without_encoders_need_the_full_driver}`; `video::tests::hints_name_needs`; `detect::tests::{arch_and_fedora_folders_are_read, the_rast_folder_counts_only_at_the_module_version}` with new fixture roots `fedora-amd` (`usr/lib64`, `dri`, `dri-freeworld`) and `arch-intel` (`usr/lib/gstreamer-1.0`, `usr/lib/dri`) |
| Scripts | `hardware::install::scripts::tests::{each_manager_snapshot, every_script_holds_no_quote_brace_or_double_dollar, plan_only_stops_after_the_guard, nvidia_scripts_check_the_owner_then_fall_back, tokens_come_from_the_tables}` |
| Guards on recorded output | `hardware::install::scripts::tests::guards_on_recorded_output`: runs each manager's guard with `/bin/sh` on `tests/fixtures/install/<manager>/<case>.txt` (`sim` read from the file) and expects go on, refuse or fall back: apt plain, removal, NVIDIA upgrade; dnf 5 install-only, upgrade with `replacing`, failed resolve, nothing to do; dnf 4 install-only plus a removal case; zypper NEW only, upgraded, REMOVED, no provider; pacman `-Qu` empty and not, a printed installed target, target not found |
| NVIDIA download | `hardware::nvidia_download::tests::{the_checksum_line_is_strict, size_and_hash_must_match, a_part_file_resumes, other_hosts_are_refused, too_little_space_stops_before_downloading}` against a local test server (plain HTTP allowed only in `cfg(test)`) |
| Unpack | `hardware::makeself::tests::{a_small_archive_gives_its_libraries, the_label_and_folder_must_match, names_outside_the_list_are_skipped, links_and_dots_are_refused, oversized_files_are_refused, a_missing_library_fails, xz_and_other_payloads_are_refused, truncated_streams_fail, non_elf_and_other_machines_are_refused, the_frame_is_strict}` on `tests/fixtures/nvidia/NVIDIA-Linux-x86_64-999.1.2.run` (a few KiB: a makeself-style header and a zstd tar of small ELF stubs), rebuilt by `tests/fixtures/nvidia/make.sh` with the system's `zstd` and `tar` |
| Helper | `terminal::tests::requests_are_strict` with `nvidia-libs` (good; refused: a path, a version that is not the module's, unknown `want`, another field); `hardware::nvidia_dir::tests::{a_folder_of_another_owner_is_unused, only_so_1_links_to_siblings, other_versions_go_when_the_module_differs, everything_stays_without_a_module, the_frame_is_checked_again}` with the helper's test owner (`euid`, as `apps.rs`) |
| Probe | `video::tests::{the_library_folder_reaches_nvenc_units_only, unit_argv_is_fixed}` (snapshot updated) |
| API | `tests/api_e2e.rs::{hardware_install_names_follow_the_distribution, a_repository_that_is_off_answers_409, nvidia_download_is_offered_without_a_manager, rows_stored_before_need_still_install, an_old_helper_asks_for_a_restart}`, with `etc/os-release` in fixture roots and a fake owner lookup |
| Frontend | `frontend/tests/controlpanel-hardware.test.ts`: labels per need, the muted package line per source, the repository line and How link, NVIDIA's download line, the note without a manager, §17.17's shape |

#### 17.18.11 Verification without prod

- **Containers, plan and install.** `scripts/test-hardware-install.sh` (a
  maintainer script, not run in CI; usage at its top: `[--out DIR]
  [--generated DIR] [--host-cgroup] [--list] FAMILY...`, families `debian ubuntu
  fedora alma10 rocky9 tumbleweed leap16 arch arch-lock rpmqf-fedora
  rpmqf-rocky9`, and `systemd-debian systemd-rocky` by name only; one container
  at a time, `--rm`, `nice -n 19 ionice -c 3`, `--cpus 2 --memory 2g`, mounts
  only the generated scripts read-only and the output folder; case drivers in
  `scripts/hardware-install-cases/`) takes the `plan_only` and full scripts (`inner` part) that an
  ignored test writes for each family, flavor and need, and runs them with
  `sh` in throwaway containers: `debian:12`, `debian:13`, `ubuntu:24.04`,
  `ubuntu:26.04`, `fedora:44`, `rockylinux/rockylinux:9`, `almalinux:10`,
  `opensuse/tumbleweed`, `opensuse/leap:16.0`, `archlinux:latest`. Plan-only
  everywhere; full installs of the GStreamer needs inside the containers,
  then the success checks. Each run also enables the third-party
  repositories inside the container (RPM Fusion, EPEL, Debian non-free) to
  check those rows, records the outputs into `tests/fixtures/install/`
  (`--record`), and settles every "to confirm" of §17.18.4, `rpm -qf` under a
  read-only bind, and dnf 5's lock wait (two installs at once).
- **systemd in the containers.** The same images with systemd as PID 1, as
  `scripts/test-installer-clean.sh` does for Ubuntu, run the full
  `start_script` through `systemd-run`: the quote, `${` and `$$` rules on
  systemd 252 (Debian 12, Rocky 9) and on the newer ones.
- **This server, apt.** The plan-only apt scripts through `systemd-run --wait
  --pipe`: they skip `apt-get update` and simulate only, so nothing is
  installed or changed.
- **NVIDIA, offline.** Download 595.112.07 `-no-compat32.run` into a scratch
  folder, run `rast hardware nvidia-unpack` in a `DynamicUser`,
  `PrivateNetwork` unit with the file as stdin, and compare the SHA-256 of
  the libraries with this server's `/usr/lib/x86_64-linux-gnu/libnvidia-encode.so.595.112.07`
  and `libnvcuvid.so.595.112.07` (identical bytes expected; if Ubuntu's
  differ, compare SONAME and size). With the maintainer's OK (it wakes the
  NVIDIA GPU): one probe-style `nvh264enc` unit with `LD_LIBRARY_PATH` at the
  unpacked folder and `LD_DEBUG=libs`, which must load from there.
- **SELinux.** Containers have none: one Fedora VM with SELinux enforcing
  runs the probe-style unit against a folder labelled `var_lib_t`.

#### 17.18.12 Tasks

Checks per task as in §17.12 (fmt, clippy, tests as `lufria` with
`TMPDIR=/home/lufria/.cache/rast-tmp`; `npm run typecheck` and `npm test`).
The test-runner runs the full suite after each task.

| # | Task | Owner | Files | Done when | After |
| --- | --- | --- | --- | --- | --- |
| 1 | Distribution detection, repositories, owner lookup (behind a trait with a fake) | implementer | `src/hardware/distro.rs`, `tests/fixtures/os-release/`, `src/hardware/mod.rs` | the distro tests | — |
| 2 | Needs, tables, old-row mapping; `hint()` returns needs; `Inventory.os`; new scan folders | implementer | `src/hardware/{needs,video,detect}.rs`, fixture roots `fedora-amd`, `arch-intel`, `probe.json` files | the needs, video and detect tests | 1 |
| 3 | Scripts per manager, guards, plan-only variants, success checks, fallback marker | implementer | `src/hardware/install/{mod,scripts,checks}.rs`, `src/packages/components.rs` (`unit_script` env for `ZYPP_LOCK_TIMEOUT` stays in the body) | the script tests | 2 |
| 4 | Record dry-run outputs in containers; settle "to confirm" | test-runner | `scripts/test-hardware-install.sh`, `tests/fixtures/install/` | fixtures committed; §17.18.4 updated by the coordinator | 3 |
| 5 | Guard tests on the recordings | implementer | `src/hardware/install/scripts.rs` | the guard tests | 4 |
| 6 | Makeself reader and `rast hardware nvidia-unpack`; `ruzstd`; licenses | implementer | `src/hardware/makeself.rs`, `src/main.rs`, `Cargo.toml`, `tests/fixtures/nvidia/` | the unpack tests; `scripts/generate-third-party-licenses.sh --check` | — |
| 7 | Helper op `nvidia-libs` (`hardware` 4), folder walk, writes, cleanup; probe `LD_LIBRARY_PATH`; detection of the folder | implementer | `src/terminal/{mod,helper}.rs`, `src/hardware/{nvidia_dir,probe,video,detect}.rs` | the helper, probe and detect tests | 6 |
| 8 | Download in the job, fallback, report and route changes, audit | implementer | `src/hardware/{nvidia_download,mod}.rs`, `src/hardware/install/mod.rs`, `src/api/hardware.rs`, `tests/api_e2e.rs` | the download and API tests | 5, 7 |
| 9 | Page | ui-builder | `frontend/src/apps/controlpanel/{hardware.ts,hardware-view.ts}`, `frontend/src/core/types.ts`, `frontend/tests/controlpanel-hardware.test.ts` | the frontend tests; screenshots from `scripts/run-local.sh` with fixture reports for Fedora (repository off), Arch, an unknown system and this server, light and dark | §17.18.8 (can start at once) |
| 10 | NVIDIA offline check and the systemd-container runs | test-runner | — | §17.18.11 results in the PR | 8 |
| 11 | Review | security-reviewer | the PR | §17.18.14 items answered | 10 |
| 12 | Docs | implementer | `docs/API.md`, `docs/TERMINAL.md`, `docs/COMPATIBILITY.md` (a "Hardware → Install" row per family: apt tested on this server, the others verified in containers), `CHANGELOG.md`; here: §15.6 and §15.12 ("`LD_LIBRARY_PATH` is never set" becomes "set only for NVENC units, only to RAST's checked folder"), this section's status | coordinator review | 11 |
| 13 | Rollout and live check | coordinator | — | §17.18.13 | 12 |

#### 17.18.13 Rollout

1. PR from `feat/hardware-install-distros`; review; merge.
2. `~/rast-automation/deploy-build.sh`. No migration. This server reads as
   Ubuntu 26.04 with apt; its suggestions keep their packages in the new
   shape; rows from the running helper map through §17.18.3.
3. The helper restart (open root shells end) waits for the maintainer's OK;
   until then NVIDIA's download answers 409 `helper_restart` and probes run
   without the folder.
4. Live check: `GET /api/hardware` shows `system`; the page shows the rows in
   the new wording; plan-only apt checks as in §17.18.11. The NVIDIA
   libraries are installed on this server now, so the download path is
   checked offline (§17.18.11) and, with the maintainer's OK, by one probe
   unit.
5. Rollback: `rast.rollback-build`; stored rows carry both `need` and the
   fields §17.17 reads, and a folder under `hardware/nvidia` is ignored by
   the old build.

#### 17.18.14 Security notes for the reviewer

- Scripts: tokens from constant tables plus values matched against fixed
  patterns and the loaded module; no `'`, `${`, `$$`, backtick or newline
  (tested over every combination); `LC_ALL=C.UTF-8`; guards fail closed (a
  grep error or an unexpected header stops); the real install keeps installed
  packages (`--no-remove` on apt; no `--allowerasing` on dnf; `--noconfirm`
  conflicts answer no on pacman; zypper installs the plan it just showed,
  without a refresh between).
- Repositories are read, never written; RAST adds no sources and imports no
  keys itself. dnf and pacman may import the GPG key that an
  administrator-configured repository names, on first use.
- The download: one host, HTTPS, NVIDIA's checksum file, strict sizes, hash
  again in the helper while it copies the file into a sealed `memfd` that the
  unpack unit reads (the hashed bytes are the unpacked bytes), ELF headers
  checked, free space checked on both sides. Trust rests on TLS to
  `download.nvidia.com` (open question 3).
- Unpacking runs RAST's own code in a `DynamicUser` unit without network,
  devices or the data folder, with the kernel, control-group, clock, hostname,
  namespace and `/proc` protections of §17.18.7's unit, memory, task and time
  limits; NVIDIA's
  installer and its shell header never run. The helper accepts a fixed frame
  of named files only.
- The folder is root-owned and walked with `O_NOFOLLOW` before every use.
  RAST's service account already reaches root through the helper for
  administrators (`docs/TERMINAL.md`), so the walk is defence in depth
  against RAST's own bugs, not a new boundary; the short window between the
  walk and the unit's start needs that account.
- `LD_LIBRARY_PATH` is set only on NVENC probe units and, in phase 4, on
  encoder units, only to that folder for the loaded version.
- The owner lookup runs `dpkg-query` / `rpm` unprivileged with a fixed
  argument pattern and a timeout.
- Bounds: one install at a time (the claim); checksum file 4 KiB; download
  768 MiB; header 2 MiB; tar 2 GiB and 4096 entries; kept files 512 MiB;
  unpack unit 256 MiB memory and 300 s; scripts 4096 bytes.
- No new route prefix, table, `rast.toml` key or port. One crate (`ruzstd`).
- Known limits (review of 2026-12-07, accepted as they are):
  - I3: dnf and pacman may import the GPG key that an administrator-configured
    repository names, on first use; RAST adds no repository and no key.
  - I4: `hardware/` sits in the `rast`-owned data folder, so the `rast`
    account could swap the tree between the helper's walk and an NVENC
    unit's `dlopen`; what it gains is code in a sandboxed unit with GPU
    access, below what `rast` already reaches through the helper. Phase 4's
    encoder units revisit this (bind the folder by file descriptor, or a
    root-only folder outside the data folder).
  - I6: the `set_*_for_tests` setters are public and `#[doc(hidden)]` in
    production builds; only `tests/` calls them and no configuration or API
    reaches them.
  - I8: with the data folder at 0750 (`packages_shell_path` off), the
    DynamicUser NVENC units cannot enter it, so libraries from NVIDIA
    install but the probe still reports NVENC as missing; the default 0751
    (and this server) is unaffected.

#### 17.18.15 Risks

- Package names move (Fedora 44 folded `mesa-va-drivers` into
  `mesa-dri-drivers`; RPM Fusion's legacy branches add `-<branch>xx`;
  openSUSE went from G06 to G07 at 595). The tables carry ordered lists, the
  managers' own "no match" becomes an `E:` line, and the container script can
  run on a schedule to catch drift.
- Output formats: dnf 4 and 5 differ (both recorded); `LC_ALL=C.UTF-8` keeps
  them in English; unknown headers refuse.
- Arch servers that are behind see "update first" until `pacman -Syu`; that
  keeps partial upgrades away.
- NVIDIA changes the `.run` layout or compression: the strict reader refuses
  and the job says so; the distribution path stays.
- About 300 MB per driver version on the server's link and disk, again after
  each driver update.
- SELinux may refuse libraries labelled `var_lib_t` in confined domains;
  RAST's units run unconfined, and the Fedora VM run confirms it.
- `rpm -qf` inside `rast.service` may need a writable lock folder; when it
  answers nothing, NVIDIA's download takes over.

#### 17.18.16 Open questions

Decided by the maintainer on 2026-12-06: questions 1, 2, 6 and 7 as
recommended (RAST names a repository that is off and links its how-to;
NVIDIA falls back to NVIDIA's download inside one Install; OpenH264 for
software H.264 on the Fedora, RHEL and openSUSE families; the page shows
NVIDIA's license line before Install and zypper agrees to it), and the
others keep option (a).

| # | Question | Options, recommended first |
| --- | --- | --- |
| 1 | Third-party repositories (RPM Fusion, EPEL, Debian non-free, Ubuntu multiverse, Packman) | (a) RAST reads them and, when one is off, the page names it with its official how-to; enabling stays with the administrator, since a repository changes where every later update comes from. (b) An "Enable" button that installs the repository's release package after a confirmation |
| 2 | NVIDIA's fallback | (a) Automatic inside one Install: the distribution first, NVIDIA's download when the distribution has no package at the loaded version, the driver came from elsewhere, or the plan would change other packages; the job and the audit say which. (b) Two buttons, one per source |
| 3 | Trust in NVIDIA's download | (a) TLS to `download.nvidia.com`, NVIDIA's `.sha256sum`, sizes and ELF checks. (b) Also a hash list in RAST's signed package catalog, refusing versions it lacks (stronger, needs a catalog step per driver release) |
| 4 | Where the libraries live | (a) `<data_dir>/hardware/nvidia/<v>/`, root-owned, walked before every use (the maintainer's wording; Backup Center takes named data subfolders, so `hardware/` stays out of backups, and the uninstaller's `--purge` removes it with the data folder). (b) A root-only folder outside the data folder |
| 5 | Payloads | (a) zstd only (535 and later, checked up to 595); legacy 470 servers use their distribution's packages. (b) Also xz via a second pure-Rust crate (`lzma-rs`) for 470 |
| 6 | Software H.264 on Fedora, RHEL family and openSUSE | (a) OpenH264 from the distribution's Cisco repository (on by default on Fedora and openSUSE; EPEL's on EL). (b) x264 from RPM Fusion or Packman |
| 7 | NVIDIA's license | (a) The page shows "NVIDIA's license applies" with the link before Install; zypper's NVIDIA packages get `--auto-agree-with-licenses`, since the click follows that line. (b) No automatic agreement: openSUSE's NVIDIA packages go through NVIDIA's download |
| 8 | Compatibility claims | (a) `docs/COMPATIBILITY.md` says apt is tested on this server and dnf, zypper and pacman are verified in containers. (b) Wait for real machines before listing them |
| 9 | Image-based systems | (a) Needs and NVIDIA's download only; the page names the packages to layer. (b) Run `rpm-ostree install` / `transactional-update pkg install` and ask for a restart |
| 10 | Old NVIDIA folders | (a) Removed at the next probe once the loaded module differs. (b) Keep the last two versions |
| 11 | Arch | (a) Never `-Sy`; refuse while `pacman -Qu` lists updates. (b) Run `pacman -Syu` as part of Install |

## 18. Phase 4 plan: RAST Browser MVP, host API 13 session launcher

Status: the RAST part is built (2026-12-07, branch `feat/rast-browser-launcher`
from main 9d1e1cb) and awaits the checks that need root (task 6) and review
(gate A, task 13). The package part (`apps/rast-browser` in rast-packages) is
not started. Where the code differs from the plan below, the code wins and
this text was changed to match. §18.16 holds the questions for the
maintainer. Phase 4 builds RAST Browser's first working version: Google
Chrome or Chromium on the server, one per account, in its own network
namespace, streamed into a RAST window. RAST adds host API 13 (the session
launcher, chunked file upload and byte ranges), the helper area `session` 1,
the manifest field `app.server.sessions` and the grant `sessions`. It needs
no schema change (34 stays), no `rast.toml` key and no crate. The
rast-packages repository adds `apps/rast-browser`: a server program, a
stream program, the window, a workflow and a catalog entry. Done when
YouTube plays with sound, Gmail and a Google sign-in work, and the latency
targets of §1 hold on this server, measured as in §2.4 (§18.13).

### 18.1 Scope and split

| Part | Repository | Contract | Order |
| --- | --- | --- | --- |
| Network rules: deny list, nftables inside the session's netns, own resolver, pasta uplink (§18.6) | RAST | helper `session` 1 | the launcher's first commit |
| Session launcher: three units per session from RAST's templates, users, folders, profile checks (§18.5, §18.7) | RAST | helper `session` 1 | with the network rules |
| Browser program `rast session browser`: Xvfb, PulseAudio, Chrome with fixed flags and managed policy, CDP relay, sandbox check (§18.8) | RAST | the helper's own binary | with the launcher |
| `/v1/sessions`, chunked upload into an account's files, byte ranges from `/v1/files/bytes` | RAST | host API 13 | after the helper area |
| Grant `sessions`, manifest field `app.server.sessions`, administrator routes, events, activity log | RAST | admin API, manifest | with host API 13 |
| Control Panel → Hardware: Browser sessions switch, sessions under In use with End, requirements with Install rows | RAST | — | after the administrator routes |
| File Station's picker in the window SDK (`ui.pickFiles`) | RAST | SDK v1, additive | any time before uploads |
| `apps/rast-browser` server program: sessions, CDP control, signalling, input routing, clipboard, downloads, uploads, W relay | rast-packages | host API 12 + 13 | after the RAST PR is deployed |
| Stream program: capture, encode, W, R, XTest input, clipboard, audio | rast-packages | — | with the server program |
| Window: tabs, address bar, Back/Forward/Reload, video, input with IME and Mac shortcuts | rast-packages | — | with the server program |
| Workflow `rast-browser.yml`, catalog entry (unpublished, or a preview) | rast-packages | — | with the scaffold |

Order of delivery, control path and video first, as the plan asks:

1. RAST PR: the launcher with the network rules, the browser program, host
   API 13, administrator routes, the page and docs. Reviewed (gate A, task
   13) and deployed before Chrome starts through the launcher on prod.
2. Package stage 1: control path and W video. First light on this server,
   latency, and the Google sign-in smoke check (task 19).
3. Stage 2: R (WebRTC) as an upgrade of W.
4. Stage 3: audio. Stage 4: clipboard. Stage 5: downloads and uploads.
5. Stage 6: fallbacks (switching, reconnect and resume, bitrate thresholds)
   and the screen following the window.
6. Package review (gate B), the preview on prod, the live check.

**Items the plan files under phase 5 that §9 and §17.16 #1 need before
Chromium runs.** They move into phase 4:

| Item | Plan | Lands in | Why now |
| --- | --- | --- | --- |
| Per-session netns, nftables deny list (loopback, private ranges, link-local including cloud metadata, every host address), own resolver | phase 5, network isolation | the launcher's first commit | §17.16 #1 (decided 2026-12-06), §9 |
| Limits per unit (`MemoryHigh`, `MemoryMax`, `TasksMax`, `CPUWeight`), the session cap, a memory check before a start | phase 5, resource limits | §18.7, host API 13 limits | §9, §11: one Chrome stays within its share |
| Separate users (browser per account, stream slot, package, pasta); allow-listed `/run`; `ProtectProc=invisible`; secrets out of argv | phase 5 | §18.5, §18.7 | §9 |
| Managed policy; the sandbox kept on and checked while Chrome runs | phase 5 | the browser program (§18.8) | hard rule, §9 |
| Session start and stop in the activity log; no URL in any log | phase 5 | host API 13 audit, §18.14 | hard rule |
| Hidden window: capture and encode stop at once | §1 | stream program | §2.4 idle CPU |

**Stays in phase 5:** the idle stop as an administrator setting (5 min–24 h;
phase 4 has a fixed 30 minutes if §18.16 #8 goes that way); administrator
settings (session cap, private ranges per group, resolver, TURN, extension
allow-list); TURN relays; the stable catalog release with README and
release notes; parity (§13), including the start page and the move of RAST
Web's `sites.json`; RAST AI's browser tool; the deprecation of RAST Web and
the fix of its description; the "behind stable" warning and "Restart to
update"; Forget (an account's profile and browser user); PipeWire audio;
the NVIDIA folder limit of §17.18 (I4); stable V4L2 keys (sessions refuse
V4L2 leases until then); `SystemCallFilter=` tuning for the session units;
RAST AI's own Chrome (it runs as `nobody` with `IPAddressAllow=127.0.0.1/32`,
the pattern §9 replaces), recorded as a follow-up.

Rough size: RAST about 3,500 lines of Rust with tests and 700 lines of
TypeScript, in 14 tasks; the package about 6,000 lines of Rust and 2,500 of
TypeScript, in 13 tasks (§18.11).

### 18.2 Decisions

| Question | Decision |
| --- | --- |
| Host API version | 13: `/v1/sessions`, chunked upload into an account's files, byte ranges from `/v1/files/bytes`. `/v1/info` answers `hostApi: 13`; routes of 1–12 stay as they are. The manifest's `app.server.hostApi` stays 1 (`HOST_API_VERSIONS`) |
| Version gating | RAST answers 503 `helper_old` while the helper's status lacks `session` ≥ 1 (the key `sessions` already counts open shells). The package reads `/v1/info` and shows "This RAST needs an update" below 13; its manifest field `app.server.sessions` also sets `minRastVersion`, since `deny_unknown_fields` refuses it on older RASTs |
| Netns uplink | **pasta** (package `passt`), started by the helper's net unit as the slot's net user with ambient `CAP_SYS_ADMIN` and `CAP_NET_ADMIN`, joining the session's netns, every port forward off, host loopback and the guest address unmapped (§18.6). Rejected: a veth pair with host nftables. It needs `ip_forward`, IPv4 and IPv6 NAT and rules in the host's forward chain beside ufw, firewalld or Docker, so a mistake there changes the server's own firewall; pasta keeps every rule inside the session's netns and works the same on every distribution |
| pasta availability | Debian 12+, Ubuntu (universe), Fedora, RHEL 9+ (AppStream), openSUSE, Arch, each as `passt`. 680 KB, depends on libc only. A missing pasta refuses every start (`no_pasta`) and shows an Install row (§17.18's needs). Installing it on prod waits for the maintainer's OK |
| How pasta reaches the netns | Through `/proc/<pid>/ns/net` of a holder process the helper keeps inside the netns until pasta's tap has its address. Ubuntu's AppArmor profile for pasta allows `/proc/*/ns/net` and has no rule for `/run/netns/` (read from the package on 2026-12-07); the PID path works under every packaged profile |
| Users | Browser user static per app and account, `rast-ses-<app>-u<account id>`; stream user static per app and slot, `rast-ses-<app>-s<n>` (n < 4); net user (pasta's) static per app and slot, `rast-ses-<app>-n<n>`. Created or adopted by the helper with `useradd_system_argv` and a marker comment, as `apps.rs` does; kept after a session, since the browser user owns the profile (§18.5) |
| Profile | The hard rule's `<RAST_APP_DATA>/accounts/<id>/profile`, owned by the account's browser user, mode 0700. The helper walks there with `O_NOFOLLOW`, creates it empty with `mkdirat` + `fchown` on the opened descriptor, and refuses one with another owner or mode; the browser program checks it again after systemd's bind. The package user owns the parents and reads nothing inside |
| Who runs what | The browser unit runs RAST's own program (`/usr/local/bin/rast session browser`), so Chrome's flags, the policy, Xvfb, PulseAudio and the CDP relay are RAST code that packages choose nothing about. The stream unit runs the package's stream program named in the signed manifest. This refines §4, which let the package name an executable for each unit (§18.16 #6) |
| X display | Xvfb runs in the browser unit; its socket file lives in the session's `x11/` folder, its abstract socket inside the session's netns, out of the host's reach. The stream unit connects by path and checks `SO_PEERCRED` = the browser user. XShm by descriptor (MIT-SHM 1.2), so both units keep `PrivateIPC=yes` |
| CDP | `--remote-debugging-pipe`. The browser program relays it to `cdp/cdp.sock`, which only the package user reaches (folder group, mode 0660, `SO_PEERCRED` = the package user). The stream unit uses no CDP. This narrows §4, which also listed the stream unit |
| Audio | PulseAudio per session inside the browser unit: private native socket, `module-pipe-sink` writing raw 48 kHz stereo into a FIFO that the stream program reads; the stream side speaks no Pulse protocol with the browser's side. PipeWire-only systems run sessions without sound until phase 5 (§18.16 #10) |
| Lease → devices | The session names a `video-encode` lease of the same app and account. RAST reads the lease from its own table and sends the helper the device key, API and element; the helper finds the nodes in its own sysfs read and binds only those into the stream unit (`BindPaths` + `DeviceAllow`, the probe's pattern). V4L2 leases answer 409 `lease_unsupported` until V4L2 keys are stable |
| Lease lifetime | A session holds its lease. Ending the session ends the lease (new lease end reason `session-ended`); ending the lease (grant taken back, administrator, device gone) ends the session |
| Chrome or Chromium | Found on disk from a fixed list, the snap stub refused, the version read from the package manager without running the binary (§18.8). Missing: an Install row for the distribution's Chromium where one exists (Debian, Fedora, RHEL family via EPEL, openSUSE, Arch); on Ubuntu a line with Google Chrome's download page, since Ubuntu's Chromium is the snap and RAST adds no repositories |
| Transport | **W first, R as an upgrade inside phase 4** (§1, §12): W is the path through Cloudflare Tunnel, where prod sits, and gives the first frame at once. The plan's ladder (WebRTC UDP → TURN → W) is §18.16 #1 |
| Limits | 1 session per account and app; 4 per server (constant until the phase 5 setting); 2 starts at once; a start needs 3 GiB `MemAvailable`; width and height up to the lease's size and 3840 × 2160; 10 tabs (the package) |
| Lifetime | All three units bind to the app's server unit, so a package or RAST restart ends its sessions; Chrome restores the tabs at the next start (`RestoreOnStartup`). Sessions live in RAST's memory only, like leases |
| Downloads | Into the session's disk folder; the package moves each finished file into Home → Downloads through host API 13's chunked upload (quota, File Station events). 4 GiB per file and the account's quota; larger downloads are cancelled with a note in the window |
| Uploads | From the device (bytes over the WebSocket) or from RAST files (File Station's picker in the SDK); the package writes them into the session's uploads folder, which the browser unit reads only; then `DOM.setFileInputFiles` |
| Grant | `sessions` in `app_grants`, no schema change. A switch per app on Control Panel → Hardware → Apps, offered for packages whose manifest declares `sessions`, with the line "The app starts Chrome for each person and controls those browsers, their pages and sign-ins" |

### 18.3 API shape

This is the contract for phase 4. Errors use RAST's shape, `{"error":
{"code": "…", "message": "…"}}`; times are Unix milliseconds.

**Terms**

- *Session*: one running browser for one account of one app: three units
  (net, browser, stream) that RAST's root helper starts from RAST's
  templates. Its id is `s` and 16 lower-case hex characters; it is a handle,
  never a credential.
- *Browser user*, *stream user*: the Unix users the browser unit and the
  stream unit run as (§18.5).
- *Requirements*: what the server needs before a session starts: the helper
  at `session` 1, a browser, pasta, Xvfb, nftables and iproute2, the
  GStreamer parts the stream program needs, and PulseAudio for sound.

#### Package routes (host API 13, over `host.sock`)

Who: an app package's server whose manifest declares `app.server.sessions`
and whose app holds the `sessions` grant, as for every host API route
(`require_peer` + `require_token`). Without the grant, `GET /v1/sessions`
answers `granted: false` and `POST` 403 `not_granted`. An app that declares
sessions still reads and stops its own sessions with `GET` and `DELETE` on
`/v1/sessions/{sessionId}` after the grant is taken back, so it learns the
reason (`revoked`) and cleans up. An app that declares none reads
`granted: false` and gets 403 `not_granted` from the other routes.

**`GET /v1/info`**: as before, with `"hostApi": 13`.

**`GET /v1/sessions?since=<revision>&waitSecs=<0-60>`**: what the app may
start, its running sessions, and those that ended. When `since` equals the
current revision the answer waits up to `waitSecs` for a change.

```json
{
  "granted": true,
  "kinds": ["browser"],
  "limits": { "perAccount": 1, "perServer": 4, "running": 1, "maxWidth": 3840, "maxHeight": 2160, "scales": [1, 1.25, 1.5, 2] },
  "requirements": {
    "ready": true,
    "helper": "ok",
    "browser": { "state": "ok", "name": "Google Chrome", "version": "158.0.8127.36" },
    "network": { "state": "ok" },
    "display": { "state": "ok" },
    "media": { "state": "ok" },
    "audio": { "state": "ok" }
  },
  "revision": 3,
  "sessions": [ { "sessionId": "s3f9a0c41d2b7e655", "…": "as the POST answers" } ],
  "ended": [ { "sessionId": "s0b6e2d94a1c7f310", "userId": 7, "reason": "stopped", "endedAt": 1796529660000 } ]
}
```

- `helper`: `ok`, `old` (restart `rast-terminal.service`) or `off`.
- Each other requirement: `ok`, or `missing` with a `message` for people
  ("An administrator installs pasta in Control Panel → Hardware") and, when
  Control Panel offers an Install button for it, `need` (§17.18.3's id). `browser.version` is null when the package manager knows
  nothing about the binary. `ready` is true when everything but `audio` is `ok`.
  `media` also covers `env` (coreutils), which starts the stream program; a
  helper too old to report it counts as having it.
- `ended`: the app's sessions that ended in the last 10 minutes, newest
  first, at most 64.

**`POST /v1/sessions`**: start a session.

```json
{ "kind": "browser", "userId": 7, "leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a",
  "width": 1920, "height": 1080, "scale": 1, "audio": true,
  "locale": "en-US", "timezone": "Europe/Berlin" }
```

| Field | Rule |
| --- | --- |
| `kind` | `browser` |
| `userId` | the account the session is for: active and allowed to open this app now (`proxy::may_open`) |
| `leaseId` | a running `video-encode` lease of this app, this account and the app's current server pid, held by no other session; NVENC, VA-API or software |
| `width`, `height` | even integers, 320–3840 and 240–2160, at most the lease's size |
| `scale` | 1, 1.25, 1.5 or 2 (Chrome's device scale factor) |
| `audio` | boolean; with PulseAudio missing the session starts without sound and answers `audio: false` |
| `locale` | optional, `ll` or `ll-CC` (default `en-US`) |
| `timezone` | optional, an IANA name the server's zoneinfo holds (default the server's) |

Any other field: 400. The answer comes once all three units run and their
sockets are in place, usually within 3 s and at most 30 s. Answer, 200:

```json
{
  "sessionId": "s3f9a0c41d2b7e655",
  "kind": "browser", "userId": 7, "leaseId": "hl_q8KX2m4TfJ1vZ7bNc0rW5a",
  "state": "running",
  "width": 1920, "height": 1080, "scale": 1, "audio": true,
  "encoder": { "api": "nvenc", "element": "nvh264enc" },
  "browser": { "name": "Google Chrome", "version": "158.0.8127.36" },
  "peers": { "browserUid": 976, "streamUid": 972 },
  "sockets": {
    "cdp": "/run/rast-sessions/browser/s3f9a0c41d2b7e655/cdp/cdp.sock",
    "stream": "/run/rast-sessions/browser/s3f9a0c41d2b7e655/stream/stream.sock"
  },
  "folders": {
    "downloads": "<data_dir>/apps/browser/sessions/s3f9a0c41d2b7e655/downloads",
    "uploads": "<data_dir>/apps/browser/sessions/s3f9a0c41d2b7e655/uploads",
    "downloadsInBrowser": "/run/session/downloads",
    "uploadsInBrowser": "/run/session/uploads"
  },
  "startedAt": 1796529600000
}
```

- `peers`: the uids the package expects at the other end of each socket
  (`SO_PEERCRED`), so it checks whom it talks to as the units check it.
- `folders.*InBrowser`: the same folders as Chrome sees them, for
  `DOM.setFileInputFiles` and the download events.

| Status | `code` | When |
| --- | --- | --- |
| 400 | `bad_request` | a field is missing, unknown or out of range |
| 400 | `unsupported_kind` | any `kind` other than `browser` |
| 403 | `not_granted` | the app lacks the `sessions` grant ("an administrator allows browser sessions in Control Panel → Hardware") |
| 403 | `no_access` | the account is inactive or may not open this app |
| 404 | `unknown_user` | no such account |
| 404 | `unknown_lease` | no running lease of this app has that id |
| 409 | `session_exists` | the account has a session of this app; `error.sessionId` names it |
| 409 | `too_many_sessions` | 4 sessions run on the server |
| 409 | `lease_in_use` | another session holds the lease |
| 409 | `lease_mismatch` | the lease belongs to another account or server pid, or is smaller than `width` × `height` |
| 409 | `lease_unsupported` | a V4L2 lease (§18.1) |
| 503 | `not_ready` | a requirement is missing; `error.requirements` lists them as `GET` does |
| 503 | `helper_off`, `helper_old` | the helper is off, or older than `session` 1 |
| 503 | `low_memory` | `MemAvailable` below 3 GiB |
| 503 | `busy` | 2 starts are in progress; `error.retryAfterSecs` is 2 |
| 503 | `unavailable` | the app's server has no running process |
| 503 | `start_failed` | the helper refused or a unit failed; `error.detail` is the helper's code (§18.3, helper) and nothing was left behind |
| 500 | `internal_error` | RAST could not read its settings |

**`GET /v1/sessions/{sessionId}`**: one session as the POST answers it; 404
`unknown_session` (another app's session reads the same as none).

**`DELETE /v1/sessions/{sessionId}`**: stop it. 200 `{"ended": true}`; when
RAST ended it in the last 10 minutes, 200 `{"ended": false, "reason":
"revoked"}`; otherwise 404 `unknown_session`. The lease ends with it.

| End `reason` | When |
| --- | --- |
| `stopped` | the app's `DELETE` |
| `revoked` | the `sessions` grant, or the grant of the lease's device, was taken back |
| `ended-by-admin` | an administrator ended the session or its lease |
| `access-lost` | the account was deactivated or lost the app (checked every 60 s and at once on `access.changed` and `user.changed`) |
| `device-gone` | the lease's device left or became unavailable |
| `server-stopped` | the app's server stopped or restarted |
| `exited` | the browser or stream unit ended by itself; `detail`: `sandbox` (§18.8 check failed), `uplink` (pasta ended), `display`, `crashed` |
| `rast-stopped` | RAST stopped |

**Chunked upload into an account's files** (host API 13), for downloads
larger than `PUT /v1/files/bytes` takes (64 MiB). Every app may use these,
as it may use `/v1/files/*` today.

| Method | Path | Body → answer |
| --- | --- | --- |
| POST | `/v1/files/upload/init` | `{userId, dir, name, size}` → `{uploadId, name}`; File Station's name rules and quota; `name` comes back changed (`file (1).pdf`) when taken |
| PUT | `/v1/files/upload/chunk?uploadId=&offset=` | up to 8 MiB of bytes → `{received}` |
| POST | `/v1/files/upload/complete?uploadId=` | → `{entry}`, with File Station's live events |
| DELETE | `/v1/files/upload?uploadId=` | → `{cancelled}` |
| POST | `/v1/files/bytes` | gains optional `offset` and `length` (at most 64 MiB per call); the answer carries `X-Rast-File-Size` |

At most 4 open uploads per app; an upload idle for 1 hour is dropped. 413
past the quota; 409 `conflict` when `offset` differs from the bytes
received.

#### The helper's `session` area

`Request::Session { action }`, `SESSION_VERSION` 1; the helper's status
gains `"session": 1` (the key `sessions` already counts open shells). Only RAST talks to it (the helper socket's peer
check), and RAST sends values it checked or computed, never a package's
text. `deny_unknown_fields` and `checked_string!` types throughout.

```json
{ "op": "session", "action": { "do": "start",
  "app": "browser", "package": "rast-browser", "version": "0.1.0",
  "session": "s3f9a0c41d2b7e655", "user": 7, "userStamp": 1780000000000,
  "kind": "browser", "width": 1920, "height": 1080, "scale": 1, "audio": true,
  "locale": "en-US", "timezone": "Europe/Berlin",
  "stream": "bin/rast-browser-stream",
  "encoder": { "device": "0000:01:00.0", "api": "nvenc", "element": "nvh264enc" } } }
```

| Field | Check in the helper |
| --- | --- |
| `app`, `package`, `version` | `AppId`, `PackageId`, `VersionText`; the version folder exists under RAST's package root and is the one `rast-app-<app>.service` runs |
| `session` | `s` + 16 lower-case hex; no unit, netns or folder of that name exists |
| `user` | 1 … 2³¹ − 1 |
| `userStamp` | the account's `created_at` in ms, 0 … 99 999 999 999 999 (checked type). The browser user's marker comment holds it (`RAST <app> browser of account <id> created <stamp>`), and a root-owned file `accounts/<id>/profile.owner` beside `profile` holds it too; a different stamp for the same account id (the account was deleted and the id reused) refuses with `user_conflict` |
| `width`, `height`, `scale` | as host API 13 |
| `locale` | `^[a-z]{2,3}(-[A-Z]{2})?$` |
| `timezone` | a regular file below `/usr/share/zoneinfo`, walked with `O_NOFOLLOW`, no `..` |
| `stream` | `Executable` rules: relative, inside the version folder, a regular file owned by `rast` or root, writable by nobody else |
| `encoder.device` | a key from the helper's own sysfs read (a DRM device's PCI address) or `cpu` |
| `encoder.api`, `encoder.element` | `nvenc`/`nvh264enc`, `vaapi`/`vah264enc`, `software`/`x264enc` or `openh264enc` |

Steps, each undone in reverse when a later one fails, so a refusal leaves
nothing behind:

1. Check the requirements (§18.8 discovery, `pasta`, `Xvfb`, `nft`, `ip`).
2. Create or adopt the browser user, a free stream slot user and the pasta
   user (marker comments, `adoptable_marked`).
3. Create the session folders (§18.5).
4. Walk to the profile, create it or check it.
5. Read the host's addresses and build the deny lists (§18.6); an odd or
   empty list refuses.
6. `ip netns add rast-<session>`, loopback up, load the ruleset with `ip
   netns exec … nft -f -`, read it back with `nft -j list table inet rast`
   and compare.
7. Write `session.json`, the policy, `resolv.conf` and `hosts` (§18.8).
8. Start the holder in the netns, then the net unit; wait up to 5 s for the
   tap's addresses inside the netns; end the holder.
9. Start the browser unit; wait up to 20 s for `cdp/cdp.sock` owned by the
   browser user.
10. Start the stream unit; wait up to 10 s for `stream/stream.sock` owned by
    the stream user.

Answer: `{"started": true, "browserUid": 976, "streamUid": 972, "audio":
true, "browser": {"name": "Google Chrome", "version": "158.0.8127.36"}}`.

| Refusal | When |
| --- | --- |
| `unsupported` | a helper older than `session` 1 (the `Launcher` trait's default) |
| `bad_request` | a field failed its check |
| `exists` | a unit, netns or folder of that session exists |
| `no_browser`, `no_pasta`, `no_xvfb`, `no_nft`, `no_ip`, `no_env` | a requirement is missing |
| `user_conflict` | a user of that name exists without RAST's marker, or with another `userStamp`; an existing profile has no matching `profile.owner` |
| `profile_owner` | the profile is a link, has another owner or mode, or a fresh one was not empty; the folder appeared between the look and the `mkdirat` (never adopted); it is not owned by the helper's own uid; the marker file is odd |
| `addresses` | the host's address list or route list is odd, unreadable or empty |
| `no_system_uids` | a new browser user is needed and fewer than 100 system uids are free in `SYS_UID_MIN..SYS_UID_MAX` of `/etc/login.defs` (defaults 100..999); the Control Panel shows it as the requirement "Free user ids" (not part of `ready`) |
| `timeout` | the start passed its total deadline of 80 s (the client waits 100 s); the helper undid everything it made. The clock starts at the top of the start, before `check_package` and `exists` ask systemd |
| `cancelled` | a `stop` of the session arrived while its start ran: the stop only sets a flag (answer `{"stopped": true, "cancelled": true}`), the start notices at its next step or wait, undoes what it made and refuses, so no running session is left without a record |
| `profile_unmarked` | the account's profile exists but its `profile.owner` marker is missing; the message tells an administrator to stop the app's sessions and remove the folder `accounts/<id>/profile` as root (browsing data in it is lost), after which the next start makes a fresh profile. The marker is written before the profile is made, so a start cut short leaves a marker with no profile, which the next start completes |
| `disk` | the data file system has less free space than max(2 GiB, 2 %), or the account's profile is over 8 GiB (or too big to measure): refused at the start instead of started and ended again |
| `netns_failed`, `nft_failed`, `nft_mismatch` | the netns, the ruleset, or its read-back |
| `uplink_failed` | pasta gave the tap no address within 5 s |
| `unit_failed` | a unit failed to start, or its socket was missing at the deadline |
| `bad_device` | the device key names no node the helper found |

`{"op": "session", "action": {"do": "stop", "app": "browser", "session":
"s…"}}` stops the units (stream, browser, net), deletes the netns and both session
folders, and keeps the profile and the users: `{"stopped": true}`.

`{"op": "session", "action": {"do": "status"}}` answers every session's units
(`active`, `inactive`, `failed`), the browser program's end reason when it
left one, the requirements, and whether the host's addresses changed since
each start (the helper then adds them to each session's sets, §18.6). RAST
asks every 10 s while sessions run and at start. At its own start the
helper stops every session unit, deletes every session netns and removes
every session folder (a sweep): no session of an earlier helper can be
managed any more, so none is left running. Profiles and users stay.

Gate A additions to `status` and `stop`:

- Per session: `addressesApplied` (true only when the address and route
  lists were read, parsed and, after a change, applied), `downloadsBytes`
  and `profileBytes` (blocks used, 512 per `st_blocks`; the walk uses no
  links, no cross-device step, at most 400 000 entries and depth 64, and is
  cached 60 s per session), and `usageTruncated` when a walk hit its cap.
  At the top: `disk` (`freeBytes`, `totalBytes` of the data file system) and
  `leftovers` (session folders a removal could not finish).
- RAST ends a session with `exited` and detail `addresses` when the rules
  are not applied, and with `disk` when downloads exceed 4 GiB, the profile
  exceeds 8 GiB, a walk was truncated, or the data file system has less free
  than max(2 GiB, 2 %). The constants are `MAX_DOWNLOADS_BYTES`,
  `MAX_PROFILE_BYTES`, `MIN_FREE_BYTES` and `MIN_FREE_PERCENT` in
  `sessions/service.rs`. Gate B adds the package-side 4 GiB download cap.
- RAST's poll runs on every tick. With no session of its own it asks the
  helper at most every 60 s and stops any session it does not hold. A start
  that fails with an I/O error or a timeout on RAST's side also asks the
  helper to stop that session id.
- The slow work of one `status` call has a wall-clock budget
  (`Timing.status_work`, 3 s): folder retries stop when it is used, and the
  measuring of a session's folders runs on a thread of its own that the call
  waits for until the budget ends. Past it the call answers with the last
  numbers (none before the first) and `usageStale: true`; the thread
  finishes behind it and the next call has fresh numbers. RAST checks stale
  numbers as it does fresh ones, and missing numbers check nothing.
- `status` lists `unrecorded`: loaded `rast-session-*` units that no record
  holds (`session`, `app` from the runtime folder or `unknown`, `units`).
  RAST's poll stops them by name, as it stops orphan sessions. The leftover
  retries of a status call start after the one the last call ended on, so a
  package that keeps refilling one folder cannot starve the rest.
- RAST counts status calls that fail in a row while its sessions run. The
  third ends those sessions with `exited` and detail `helper` (fail
  closed: the disk and address checks are blind). The end goes to the
  activity log as `hardware.session.end` ("exited (helper)"), which reaches
  the administrators like every other session end.
- `stop` drops the helper's record once the units are stopped and the netns
  is deleted. Folders that would not go are reported as `leftovers` (and
  `"foldersLeft": true` in the stop answer) and retried on later status
  calls and by the sweep. A netns that stays keeps the record and the stop
  can be tried again. Removal works on raw bytes with an explicit stack (no
  depth limit; 200 000 entries per call, the rest waits for the next retry),
  with `NO_SYMLINKS|NO_XDEV`.

#### Administrator routes (the RAST page)

Administrators only; changes need the CSRF token and pass the Origin check.

**`GET /api/hardware/sessions`**:

```json
{
  "revision": 12,
  "limits": { "perServer": 4, "running": 1 },
  "requirements": { "ready": true, "…": "as /v1/sessions; the Install rows are `install[]` of GET /api/hardware, `for: sessions` (§17.18.8)" },
  "sessions": [
    { "sessionId": "s3f9a0c41d2b7e655",
      "app": { "id": "browser", "name": "RAST Browser" },
      "user": { "id": 7, "username": "…", "displayName": "…" },
      "kind": "browser", "browser": "Google Chrome 158",
      "encoder": "GeForce GTX 1660 Ti (nvenc)", "width": 1920, "height": 1080,
      "audio": true, "startedAt": 1796529600000 }
  ]
}
```

**`DELETE /api/hardware/sessions/{sessionId}`**: 200 `{"ended": true}`, or
404 `unknown_session`; the app reads `ended-by-admin`.

**`PUT /api/hardware/grants/{appId}/sessions`** with `{"allowed": true}` or
`{"allowed": false}`: phase 3's grant route with the reserved key
`sessions` (device keys are PCI addresses, node names or `cpu`). 200
`{"appId": "browser", "key": "sessions", "allowed": false, "endedSessions":
1}`; taking it back ends the app's sessions in the same request. 409
`not_declared` when the app's manifest has no `app.server.sessions`.

**`GET /api/hardware/grants`**: each app gains `sessions`: `null` (the
manifest declares none), `false` or `true`.

#### Manifest

```json
"server": {
  "executable": "bin/rast-browser", "hostApi": 1,
  "apiPrefix": "/api/browser", "eventPrefix": "browser.",
  "webSockets": ["/api/browser/ws"],
  "sessions": { "kinds": ["browser"], "stream": "bin/rast-browser-stream" }
}
```

`sessions.kinds`: `["browser"]`. `sessions.stream`: the stream program,
checked like `executable` at install and again by the helper. RASTs without
host API 13 refuse the field.

#### Events (administrators' open pages)

| Kind | Data | When |
| --- | --- | --- |
| `hardware.sessions` | `{revision, running}` | a session starts or ends; at most one per second |
| `hardware.grants` | `{appId}` | as phase 3, now also for `sessions` |

Packages learn about ended sessions from `GET /v1/sessions` (it waits up to
60 s) and from their sockets closing.

#### Activity log

| Action | Actor | Object | Detail, for example |
| --- | --- | --- | --- |
| `hardware.grant`, `hardware.revoke` | the administrator, or whoever uninstalled the package | the app | "Browser sessions"; "Browser sessions; 1 session ended" |
| `hardware.session.start` | the account | the app | "Google Chrome 158 · 1920×1080 · NVIDIA GPU (nvenc) · sound on". A refusal is the same action with result `failure` and its code, at most one per app, account and code per minute |
| `hardware.session.end` | the account; the administrator for `revoked` and `ended-by-admin` | the app | "stopped after 42 min"; "exited (sandbox)" |
| `browser.download` (the package, through `/v1/audit`) | the account | the file's path in Home | "report.pdf, 2.1 MB" |

No entry holds a URL, a page title, a search or a WebSocket message.

#### The `hostApi` 13 note for `docs/APP-PACKAGES.md`

> `hostApi` 13 adds sessions: programs RAST starts for one account, each in
> units of its own. An app whose manifest declares `app.server.sessions`
> (kind `browser` and its stream program) and that an administrator allowed
> in Control Panel → Hardware starts one with `POST /v1/sessions` `{kind,
> userId, leaseId, width, height, scale, audio}`; RAST runs Chrome or
> Chromium for that account under a user of its own, in a network namespace
> that reaches the internet only, and the app's stream program with the
> leased encoder. The answer names the CDP socket and the stream socket
> (only the app's user may connect) and the session's download and upload
> folders. `GET /v1/sessions` lists requirements, running sessions and why
> others ended; `DELETE /v1/sessions/{id}` stops one. Host API 13 also adds a
> chunked upload into an account's files (`/v1/files/upload/…`) and byte
> ranges from `/v1/files/bytes`.

### 18.4 Module layout

RAST:

| File | Does | Runs in |
| --- | --- | --- |
| `src/sessions/netrules.rs` (new) | Pure: host addresses → deny sets; the nftables ruleset; the read-back comparison; `resolv.conf` and `hosts` text | the helper |
| `src/sessions/chrome.rs` (new) | Pure: browser discovery from a root path, Chrome's flags, the managed policy, the forbidden-flag list | the helper, the browser program |
| `src/sessions/browser.rs` (new) | The browser program: profile check, Xvfb, PulseAudio, Chrome, CDP relay, X focus, uplink watch, sandbox check | the browser unit |
| `src/sessions/mod.rs` (new) | The session table: limits, revisions and waiters, ended list, end reasons | `rast.service` |
| `src/sessions/service.rs` (new) | Start and stop through the helper, the 10 s status sweep, lease, grant and access hooks, audit, events | `rast.service` |
| `src/terminal/sessions.rs` (new) | The helper area: users, folders, profile walk, netns, holder, unit argv, stop, status, sweep | the helper |
| `src/terminal/{mod,helper,unit}.rs` | `Request::Session`, `SESSION_VERSION` 1, the status line ("browser sessions after `sudo systemctl restart rast-terminal.service`") | the helper, CLI |
| `src/main.rs` | `rast session browser` dispatched before the configuration loads, like `rast hardware metrics`; the session service on start and stop | — |
| `src/apphost/host_sessions.rs` (new) | The `/v1/sessions` routes | `rast.service` |
| `src/apphost/host_api.rs` | `hostApi: 13`, rows marked *13*, chunked upload and byte ranges, routes merged | `rast.service` |
| `src/apphost/mod.rs` | A stopped server or a new pid ends the app's sessions | `rast.service` |
| `src/hardware/{lease_service,leases}.rs` | End reason `session-ended`; a lease's end ends its session | `rast.service` |
| `src/hardware/needs.rs` | Needs `pasta`, `xvfb`, `pulseaudio`, `chromium`, `nftables`, `gst-webrtc`, `gst-nice`, `gst-base` | `rast.service`, the helper |
| `src/api/hardware.rs` | Sessions and the `sessions` grant key | `rast.service` |
| `src/packages/manifest.rs`, `docs/rast-package.schema.json` | `app.server.sessions` | — |
| `src/access/mod.rs`, `frontend/src/core/sse.ts`, `tests/event_kinds.rs` | `hardware.sessions` | — |
| `frontend/src/apps/controlpanel/hardware*.ts` | The switch, sessions under In use, the requirements rows | browser |
| `frontend/src/core/sdk.ts`, `sdk-v1.json`, `frontend/src/apps/files/picker.ts` | `ui.pickFiles` for package windows | browser |
| `scripts/test-session-netns.sh` (new) | The root-only checks of §18.10 | this server, by hand |

`apps/rast-browser` in rast-packages:

| Path | Does |
| --- | --- |
| `server/src/main.rs` | axum on `app.sock`; token and `X-Rast-User` checks; routes |
| `server/src/host.rs` | Host API client: `/v1/info`, leases, sessions, chunked upload, audit |
| `server/src/sessions.rs` | One session per account: lease + start, attach by owner, reconnect, stop |
| `server/src/cdp.rs` | CDP over `cdp.sock` (peer check): tabs, navigation, history, titles, popups, dialogs, permissions, downloads, file chooser |
| `server/src/stream.rs` | `stream.sock` client (peer check): frames in; input, clipboard and signalling out |
| `server/src/window.rs` | The window protocol on `/api/browser/ws` |
| `server/src/downloads.rs`, `uploads.rs` | §18.9 |
| `stream/src/{capture,encode,w,rtc,input,clipboard,audio,control}.rs` | The stream program (§18.9) |
| `ui/*.ts` | The window |
| `PROTOCOL.md` | Window ↔ server ↔ stream messages |
| `scripts/build.sh`, `rust-toolchain.toml`, `rast-commit.txt`, `CHANGELOG.md` | As RAST Web's |
| `.github/workflows/rast-browser.yml`, `catalog.config.json` | §18.9 |

### 18.5 Users, folders and the profile

| User | Name | Owns | Lifetime |
| --- | --- | --- | --- |
| Package | `rast-app-<app>` (phase 3) | the app's data, its server | the app |
| Browser, per account | `rast-ses-<app>-u<id>` | the profile, Chrome, Xvfb, PulseAudio | kept; Forget in phase 5 |
| Stream, per slot | `rast-ses-<app>-s<n>`, n < 4 | capture, encode, the stream socket | kept |
| Net, per slot | `rast-ses-<app>-n<n>`, n < 4 | the slot's pasta and its netns holder | kept |

Names longer than 31 characters become `rast-ses-` and 12 hex characters of
SHA-256 over app, role and id; the marker comment ("RAST <app> browser of
account 7") carries the whole identity, so adoption never takes a stranger's
user. Account ids are never reused (RAST deactivates accounts), so a browser
user always means the same person. Each user has its own group; the stream
user joins the encoder node's group only inside its unit
(`SupplementaryGroups`).

Runtime folder, `/run/rast-sessions/<app>/<session>/` (tmpfs; the chain is
root-owned, so no unit can move a folder another one trusts):

| Folder | Owner:group, mode | Browser unit | Stream unit | Package |
| --- | --- | --- | --- | --- |
| `/run/rast-sessions/<app>/` | root:`rast-app-<app>` 0750 | — | — | traverses |
| `<session>/` | root:root 0711 | — | — | traverses |
| `config/` | root:root 0755 | ro: `session.json`, policy, `resolv.conf`, `hosts` | ro: `session.json` | — |
| `x11/` | browser:stream 2750 | rw at `/tmp/.X11-unix` (Xvfb's `X0`, `Xauthority` 0640) | ro at `/run/session/x11` | — |
| `audio/` | browser:stream 2750 | rw (`pcm` FIFO, 0640) | ro | — |
| `cdp/` | browser:`rast-app-<app>` 2750 | rw (`cdp.sock` 0660) | — | connects |
| `stream/` | stream:`rast-app-<app>` 2750 | — | rw (`stream.sock` 0660) | connects |
| `private/` | browser:browser 0700 | rw at `/run/session/private` (PulseAudio's socket, `XDG_RUNTIME_DIR`, the end-reason file) | — | — |

Disk folder, `<data_dir>/apps/<app>/sessions/<session>/` (downloads can be
large, so they stay out of RAM). `sessions/` is root:root 0711, made at
prepare for apps that declare sessions and bound read-write into the app's
own unit (`BindPaths=-…`, a fifth bind in `apps.rs`):

| Folder | Owner:group, mode | Browser unit | Package |
| --- | --- | --- | --- |
| `downloads/` | browser:`rast-app-<app>` 2770 | rw at `/run/session/downloads` (`UMask=0027`, so files arrive 0640) | reads, deletes after the move |
| `uploads/` | `rast-app-<app>`:browser 2750 | ro at `/run/session/uploads` | writes |
| `cache/` | browser:browser 0700 | rw at `/run/session/cache` (`NoExecPaths`) | nothing: Chrome's disk cache (256 MiB), on disk (not on /run, which is memory), outside the profile whose size RAST limits, removed with the session |

**The profile.** `<RAST_APP_DATA>/accounts/<id>/profile`, owned by the
browser user, 0700. The package creates `accounts/<id>/` (it owns them);
the helper:

- opens `<data_dir>/apps/<app>/data` and walks `accounts`, `<id>` with
  `openat(O_DIRECTORY | O_NOFOLLOW)`, each owned by the package user;
- opens `profile` the same way: it must be owned by the browser user with
  mode 0700. When it is absent, `mkdirat` 0700, open it with `O_NOFOLLOW`,
  check it is empty, `fchown` the descriptor. It never changes an existing
  tree and never follows a link;
- refuses everything else with `profile_owner`. A folder that `mkdirat`
  reports as already there, though the earlier look did not see it, is
  never adopted. After opening, the descriptor's owner must be the helper's
  own uid before the empty check and the `fchown`;
- the root-owned file `accounts/<id>/profile.owner` beside `profile` holds
  the account's `userStamp` and a proof of the profile folder:
  `<stamp> <token>`. When the profile is created the helper makes 128 random
  bits (32 hex characters) and sets them as the `trusted.rast.owner`
  attribute of the folder with `fsetxattr` on the descriptor. Only
  CAP_SYS_ADMIN reads or sets `trusted.*`, so neither the browser user nor
  the package can touch it, and `cp -a` or `rsync -aX` as root keep it: the
  token moves with the folder, across a reboot (device numbers change on
  LVM, btrfs and md) and a restore from backup (inode numbers change).
  Before a profile is reused the helper reads the attribute by descriptor
  and requires it to equal the marker's token (`user_conflict` otherwise).
  Where the file system refuses trusted attributes (`ENOTSUP`) the marker
  holds `ino:<n>` instead and the folder's inode is compared (a restore
  then needs the marker removed by an administrator: `profile_unmarked`
  or `user_conflict` says so). No device number is kept.
  A marker with the stamp only is what an interrupted start leaves (the
  marker is written first, then the profile, then the proof): it is accepted
  next to an existing profile only when that profile is empty, and is then
  completed; any other profile refuses with `user_conflict`. The marker is
  replaced atomically (a temporary file made with `O_EXCL|O_NOFOLLOW`
  beside it, flushed, `renameat` over `profile.owner`);
- when the profile is over 8 GiB or too big to measure at a start, the
  helper first removes `profile/cache` (an older layout's disk cache, rebuilt
  by Chrome) by descriptor and measures again before it refuses with `disk`.
  The measuring reads each folder as a stream: one folder of any number of
  files is no reason to refuse, only the 400 000 entries in all (or a depth
  of 64) are.

The package owns the parent folders and could move them between the
helper's walk and systemd's bind. The helper therefore writes the
`st_dev` and `st_ino` of the profile folder it checked by descriptor (and of
the session's cache folder) into the root-owned `session.json`
(`profileDev`, `profileIno`, `cacheDev`, `cacheIno`), and the browser program
requires the mounted folders to have the same numbers (a bind mount shows its
source's own numbers; the device number is stable within one boot, which is all
this check needs): another folder in its place ends the session with the end
reason `profile-changed` before Chrome starts. The browser program also checks
again
inside the unit: `/run/session/profile` is a directory owned by its own uid
with mode 0700, and `chrome/` and `home/` inside it are its own too, and
`/run/session/cache` is a folder owned by its own uid with mode 0700. Everything the browser user owns belongs to that one account, so a
swapped folder either fails the check or is the account's own. Chrome uses
`profile/chrome` (`--user-data-dir`), `profile/home` (`HOME`) and
`/run/session/cache` (disk cache, 256 MiB).

**Clean-up.** Stop removes both session folders; the profile and the users
stay. Uninstalling the package ends its sessions and keeps the data folder,
profiles included, as for every package; removing profiles and users is
phase 5's Forget, after an administrator confirms.

### 18.6 Network

**Deny sets**, built by the helper at each start from its own read of the
host (`ip -j addr`, parsed in `netrules.rs`):

- §9's ranges: `127.0.0.0/8`, `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`,
  `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`, `224.0.0.0/4`,
  `255.255.255.255`, `::1`, `fc00::/7`, `fe80::/10`, `ff00::/8`, plus the
  IPv4-mapped (`::ffff:0:0/96`), NAT64 (`64:ff9b::/96`) and 6to4
  (`2002::/16`) prefixes, which embed IPv4 addresses.
- Gate A widened the ranges: `198.18.0.0/15`, `240.0.0.0/4`,
  `192.0.0.0/24`, `fec0::/10`, `64:ff9b:1::/48` and `::/128` join the fixed
  set (`255.255.255.255` lies inside `240.0.0.0/4`).
- Every host address with its on-link prefix: IPv4 prefixes from /16 to
  /32, IPv6 from /56 to /128 (a longer on-link prefix than /56 is widened
  to /56). A shorter prefix counts as the address alone and the start logs
  a warning.
- Every route of the host: `ip -j -4 route show table all` and `ip -j -6
  route show table all` (without a family flag `ip` lists IPv4 only), parsed
  strictly (a list of objects with a destination in its family, at most
  4096 routes, 4 MiB). Every destination except the default route, the
  local and VPN tables included, is denied with its own prefix (only the
  host's *addresses* widen: IPv6 to /56). Destinations shorter than /8
  (IPv4) or /16 (IPv6) read like a default route and are left out: OpenVPN's
  `0.0.0.0/1` + `128.0.0.0/1` and `2000::/3` would otherwise deny the
  internet; the fixed ranges still cover private space inside them. The
  `IPAddressDeny=` value may not pass 64 KiB (`MAX_DENY_TEXT`): a longer
  list refuses the start with `addresses` ("too long"), and a status that
  finds it too long reports `addressesApplied: false`.
  An IPv6 read failing is tolerated only on a host with no IPv6 address.
- Fail closed: an empty list, an address or route the parser finds odd, or
  `ip` failing refuses the start (`addresses`). While sessions run the
  status call reports `addressesApplied: false` when the list cannot be
  read, parsed or applied, and RAST ends the session (`addresses`).
- Addresses that change while sessions run: the 10 s status call compares
  the list, adds new entries to each session's sets (`nft add element`) and
  to the units' `IPAddressDeny` (`systemctl set-property --runtime`);
  removed addresses stay denied until the session ends.

**Ruleset**, loaded inside the netns and read back:

```
table inet rast {
  set deny4 { type ipv4_addr; flags interval; elements = { … } }
  set deny6 { type ipv6_addr; flags interval; elements = { … } }
  chain output {
    type filter hook output priority 0; policy accept;
    icmpv6 type { nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert } ip6 hoplimit 255 accept
    ip daddr @deny4 reject with icmpx type admin-prohibited
    ip6 daddr @deny6 reject with icmpx type admin-prohibited
  }
  chain input {
    type filter hook input priority 0; policy drop;
    ct state established,related accept
    icmpv6 type { nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert } ip6 hoplimit 255 accept
  }
}
```

Neighbour discovery with hop limit 255 is the one traffic toward link-local
and multicast addresses, so IPv6 reaches pasta's gateway. Loopback inside
the netns is denied too, as §9 says; the browser unit's `IPAddressDeny`
does the same, and the spike's Chrome ran that way. Phase 5's resolver and
private-range settings add `accept` rules for an address and port before the
deny rules.

**Uplink.** The net unit (§18.7) runs:

```
/usr/bin/pasta --config-net --netns /proc/<holder pid>/ns/net --no-netns-quit
  --foreground --quiet --ns-ifname tap0
  --map-host-loopback none --map-guest-addr none
  -t none -u none -T none -U none
  --no-dhcp --no-dhcpv6 --no-ra
```

- No `--runas`: the unit runs pasta as the slot's net user from the start
  (§18.7).
  pasta started as root drops to its user *before* it opens the netns, and
  then the open of the root holder's `/proc/<pid>/ns/net` fails (the
  kernel's ptrace check) and `setns` lacks `CAP_SYS_ADMIN`. Paths under
  `/run/netns/` are denied by Ubuntu's AppArmor profile for pasta, so the
  `/proc` path stays. (Found on Ubuntu 26.04 with passt
  0.0~git20260120, task 6.)
- No `--no-dhcp-dns` or `--no-dhcp-search`: they are passt-mode options and
  pasta refuses to start with them; with `--no-dhcp`, `--no-dhcpv6` and
  `--no-ra` pasta answers no request that could carry a resolver.

- `--map-host-loopback none` and `--map-guest-addr none`: pasta's default
  maps the gateway's address to the host's loopback (§14), and the guest's
  own address to the host's.
- `-t none -u none -T none -U none`: pasta forwards ports by default in
  both directions; `-T`/`-U` `auto` would expose the host's loopback ports.
- `--config-net` copies the host's addresses and default routes into the
  netns, so the guest's own address equals the host's: the deny sets cover
  it, and Chrome's `WebRtcIPHandling` policy keeps it out of WebRTC (§18.8).
- `--no-netns-quit`: the holder ends once the uplink is up; pasta then
  lives as long as its unit.
- Task 6's script (`scripts/test-session-netns.sh`) checks the flags
  against the installed pasta's `--help`; a missing pasta refuses starts
  (`no_pasta`).

**Holder.** The helper forks a child that enters the netns
(`setns(/run/netns/rast-<session>)`), marks every descriptor above 2
close-on-exec (`close_range`), drops to the slot's net user's uid and gid
with no supplementary groups, and waits on a pipe; pasta joins it through
`/proc/<child>/ns/net`. The kernel opens that for a process with the same
uid and gid (or root); each slot has its own net user, so no other
session's pasta passes the check. The child lives until the helper sees `tap0`
with its addresses inside the netns, so the pid stays the holder's while
pasta joins, and the tap's presence inside the right netns confirms the join.

**Resolver.** `resolv.conf` names Cloudflare's and Quad9's public resolvers
(IPv4 and IPv6, constants in `netrules.rs`), `options timeout:2
attempts:2`; `hosts` holds only `localhost` lines. Both are bound over
`/etc/` in the browser unit, so the host's stub, search domains and LAN
names stay out. The resolvers are public addresses, so the deny sets leave
them reachable without a special rule; an administrator's resolver is phase
5.

**Walls**, each enough alone for the hard rule:

1. nftables inside the netns (above).
2. `IPAddressDeny` with the same sets on the browser unit (cgroup BPF on
   Chrome's sockets).
3. `IPAddressDeny` with the same sets on the net unit (pasta's host-side
   sockets).

| Failure | Result |
| --- | --- |
| pasta missing | starts refused, `no_pasta`; Install row |
| pasta refuses a flag (an older build) | pasta exits, the start ends with `uplink_failed` and is undone |
| `nft` or `ip` fails, read-back differs | start refused, everything undone |
| pasta ends during a session | the browser unit stops (`BindsTo`), reason `exited` / `uplink` |
| an unknown or empty address list | start refused, `addresses` |
| host addresses change | added to every session's sets within 10 s |

### 18.7 Units

The helper starts each unit with `systemd-run --unit=… --collect --quiet`
and these properties; every value comes from the helper's own checks.
`<s>` is the session id, `<rs>` its runtime folder, `<ds>` its disk folder.

**Net unit** `rast-session-<s>-net.service`, as the slot's net user
`rast-ses-<app>-n<n>` with the ambient capabilities pasta needs to join the
netns (`CAP_SYS_ADMIN`, since the netns belongs to the host's user
namespace) and make its tap (`CAP_NET_ADMIN`). Once set up, pasta keeps only
`CAP_SYS_ADMIN`: it drops `CAP_NET_ADMIN` from its permitted set and cannot
get it back (`NoNewPrivileges`, no file capabilities, no ambient set left),
so the netns' nftables rules stay out of its reach. Ubuntu's AppArmor
profile for pasta allows `sys_admin` and `net_admin`, and other
distributions ship none, so RAST's own layer limits what the remaining
`CAP_SYS_ADMIN` reaches: `RestrictNamespaces` (pasta unshares mnt, ipc and
uts for its sandbox and joins net), a `SystemCallFilter` that denies `bpf`,
`@debug`, `@keyring`, `@module`, `@raw-io`, io_uring and the rest below
(pasta needs `@privileged` and `@mount` for its own sandbox, so
`fanotify_init` and `fanotify_mark`, which would hand a holder of
`CAP_SYS_ADMIN` descriptors of the host's files past their permission
checks, are named one by one), `ProtectProc=invisible` and
`ProtectHostname=yes`. Measured on Ubuntu 26.04 with passt
0.0~git20260120: TCP, UDP (DNS), eight parallel fetches and a 1 MB download
run under this filter.

```
-p Description=RAST session <s> network
-p BindsTo=rast-app-<app>.service -p After=rast-app-<app>.service
-p Type=exec -p KillMode=control-group -p TimeoutStopSec=5 -p Restart=no
-p User=rast-ses-<app>-n<n> -p Group=rast-ses-<app>-n<n>
-p AmbientCapabilities=CAP_SYS_ADMIN CAP_NET_ADMIN
-p CapabilityBoundingSet=CAP_SYS_ADMIN CAP_NET_ADMIN
-p NoNewPrivileges=yes -p ProtectSystem=strict -p ProtectHome=yes -p PrivateTmp=yes
-p DevicePolicy=closed -p DeviceAllow=/dev/net/tun rw
-p ProtectKernelModules=yes -p ProtectKernelLogs=yes -p ProtectControlGroups=yes
-p ProtectProc=invisible -p ProtectHostname=yes -p RestrictNamespaces=net mnt ipc uts
-p LockPersonality=yes -p RestrictRealtime=yes -p RestrictSUIDSGID=yes -p SystemCallArchitectures=native
-p SystemCallFilter=~@clock @cpu-emulation @debug @keyring @module @obsolete @raw-io @reboot @swap bpf fanotify_init fanotify_mark io_uring_enter io_uring_register io_uring_setup open_by_handle_at pidfd_open process_vm_readv process_vm_writev userfaultfd
-p RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
-p IPAddressDeny=<deny4> <deny6>
-p MemoryMax=256M -p TasksMax=16 -p CPUWeight=50 -p LimitCORE=0
-p StandardOutput=null -p StandardError=journal
/usr/bin/pasta …  (§18.6)
```

**Browser unit** `rast-session-<s>-browser.service`:

```
-p Description=RAST browser session <s>
-p BindsTo=rast-session-<s>-net.service -p After=rast-session-<s>-net.service
-p BindsTo=rast-app-<app>.service -p After=rast-app-<app>.service
-p Type=exec -p KillMode=control-group -p TimeoutStopSec=10 -p Restart=no
-p User=rast-ses-<app>-u<id> -p Group=rast-ses-<app>-u<id>
-p NetworkNamespacePath=/run/netns/rast-<s>
-p NoNewPrivileges=yes -p CapabilityBoundingSet= -p AmbientCapabilities=
-p ProtectSystem=strict -p ProtectHome=tmpfs -p PrivateTmp=yes -p PrivateDevices=yes -p PrivateIPC=yes
-p ProtectProc=invisible -p ProtectKernelTunables=yes -p ProtectKernelModules=yes -p ProtectKernelLogs=yes
-p ProtectControlGroups=yes -p ProtectHostname=yes -p LockPersonality=yes -p RestrictRealtime=yes
-p RestrictSUIDSGID=yes -p SystemCallArchitectures=native
-p RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
-p IPAddressDeny=<deny4> <deny6>
-p TemporaryFileSystem=/run:mode=0755 /var:mode=0755 /srv /mnt /media /opt:mode=0755
-p TemporaryFileSystem=/etc/opt:ro            (Chromium: /etc/chromium:ro)
-p BindReadOnlyPaths=<the browser's folder, when below /opt>  -/var/cache/fontconfig
-p BindReadOnlyPaths=<rs>/config/policy:/etc/opt/chrome/policies/managed   (Chromium: /etc/chromium/policies/managed)
-p BindReadOnlyPaths=<rs>/config/resolv.conf:/etc/resolv.conf <rs>/config/hosts:/etc/hosts
-p BindReadOnlyPaths=<rs>/config/session.json:/run/session/session.json
-p BindPaths=<rs>/x11:/tmp/.X11-unix <rs>/audio:/run/session/audio <rs>/cdp:/run/session/cdp <rs>/private:/run/session/private
-p BindPaths=<profile>:/run/session/profile <ds>/downloads:/run/session/downloads <ds>/cache:/run/session/cache
-p BindReadOnlyPaths=<ds>/uploads:/run/session/uploads
-p NoExecPaths=/run/session/downloads /run/session/uploads /run/session/cache
-p InaccessiblePaths=-<data_dir> -<storage roots> -/etc/rast -/etc/cloudflared -/etc/ssh -/etc/netplan -/etc/NetworkManager -/etc/wireguard -/boot -/etc/systemd -/etc/cron.d -/etc/crontab -/etc/sudoers.d -/etc/ssl/private -/usr/bin/xdg-open -/usr/bin/sudo -/usr/bin/pkexec
-p TemporaryFileSystem=/dev/shm:mode=1777,size=512M
-p UMask=0027 -p LimitCORE=0
-p MemoryHigh=1536M -p MemoryMax=2G -p TasksMax=1024 -p CPUWeight=50
-p Environment=HOME=/run/session/profile/home LANG=C.UTF-8 TZ=<timezone> XDG_RUNTIME_DIR=/run/session/private
-p StandardOutput=null -p StandardError=journal
/usr/local/bin/rast session browser
```

- Kept off, as §9 says: `MemoryDenyWriteExecute` (V8's JIT),
  `RestrictNamespaces` and `PrivateUsers` (Chrome's sandbox makes user, pid
  and net namespaces), `ProtectClock`, `SystemCallFilter` (phase 5 tunes
  one).
- `PrivateDevices=yes` with no node: Chrome draws in software (§1); the
  `render` lease stays reserved.
- The browser program writes its own lines only; Chrome's, Xvfb's and
  PulseAudio's stderr go to `/dev/null` (§9: no URLs in logs).

**Stream unit** `rast-session-<s>-stream.service`:

```
-p Description=RAST stream of session <s>
-p BindsTo=rast-session-<s>-browser.service -p After=rast-session-<s>-browser.service
-p Type=exec -p KillMode=control-group -p TimeoutStopSec=5 -p Restart=no
-p User=rast-ses-<app>-s<n> -p Group=rast-ses-<app>-s<n> -p SupplementaryGroups=<the node's group, with a GPU>
-p NoNewPrivileges=yes -p CapabilityBoundingSet= -p AmbientCapabilities=
-p ProtectSystem=strict -p ProtectHome=tmpfs -p PrivateTmp=yes -p PrivateIPC=yes
-p PrivateDevices=yes -p BindPaths=<each leased node> -p DeviceAllow=<each leased node> rw
-p ProtectProc=invisible -p ProtectKernelTunables=yes -p ProtectKernelModules=yes -p ProtectKernelLogs=yes
-p ProtectControlGroups=yes -p ProtectHostname=yes -p ProtectClock=yes -p RestrictNamespaces=yes
-p LockPersonality=yes -p RestrictRealtime=yes -p RestrictSUIDSGID=yes -p SystemCallArchitectures=native
-p RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
-p IPAddressDeny=127.0.0.0/8 ::1/128 169.254.0.0/16 fe80::/64 224.0.0.0/4 ff00::/8 <each of the host's own addresses alone: /32, /128>
-p SocketBindDeny=ipv4:tcp -p SocketBindDeny=ipv6:tcp
-p TemporaryFileSystem=/run:mode=0755 /var:mode=0755 /srv /mnt /media /opt:mode=0755
-p BindReadOnlyPaths=<rs>/config/session.json:/run/session/session.json <rs>/x11:/run/session/x11 <rs>/audio:/run/session/audio
-p BindPaths=<rs>/stream:/run/session/stream
-p BindReadOnlyPaths=<the package's version folder>:/run/session/package
-p BindReadOnlyPaths=<RAST's NVIDIA folder, when the lease uses it>
-p InaccessiblePaths=-<data_dir> -<storage roots> -/etc/rast -/etc/cloudflared -/etc/ssh -/etc/netplan -/etc/NetworkManager -/etc/wireguard
-p TemporaryFileSystem=/dev/shm:mode=1777,size=512M
-p UMask=0007 -p LimitCORE=0
-p MemoryHigh=1536M -p MemoryMax=2G -p TasksMax=512 -p CPUWeight=100
-p Environment=GST_PLUGIN_SYSTEM_PATH_1_0=<the system plugin folder> GST_PLUGIN_PATH_1_0= GST_REGISTRY_1_0=/tmp/gst-registry.bin
-p Environment=LD_LIBRARY_PATH=<RAST's NVIDIA folder>   (only when the lease uses it)
-p StandardOutput=null -p StandardError=journal -p SyslogIdentifier=rast-session-stream
/usr/bin/env /run/session/package/<sessions.stream>
```

- Leased nodes: VA-API → the render node; NVENC → `nvidiactl`,
  `nvidia<minor>`, `nvidia-uvm`; software → none. Each is a character
  device the helper found itself (§18.2, lease → devices).
- Host netns, so LAN and Tailscale clients reach R; private ranges stay
  allowed here, as §4 and §9 say. No TCP listener (`SocketBindDeny`); the
  package reaches the program over `stream.sock` only.
- `env` (the host's, found like every other tool: root's, writable by
  nobody else) starts the program: `systemd-run` looks for the command on
  the host before it makes the unit, and the program exists only inside the
  unit, at `/run/session/package`. `Executable` allows no `=` and the path
  starts with `/`, so `env` takes it as the command.
- The deny list writes out the prefixes systemd's `localhost`, `link-local`
  and `multicast` stand for: `systemd-run -p` and `systemctl set-property`
  take those words only as the whole value, and one rule per
  `SocketBindDeny=` (systemd 259 refuses the unit otherwise, measured
  2026-12-08). The helper's tests hold every unit's argv to both rules.
- `MemoryDenyWriteExecute` stays off: GStreamer's ORC and NVIDIA's
  libraries generate code.

### 18.8 The browser program and Chrome

`rast session browser` runs as the browser user inside the browser unit. It
reads `/run/session/session.json` (format 1, root-written, no secret: size,
scale, locale, the browser's path and kind, the package's uid, the audio
switch) and then:

1. Checks the profile (§18.5) and the cache folder, and creates `chrome/`
   and `home/` inside the profile when absent.
2. Waits up to 5 s for `tap0` with a default route in its netns, then
   watches it over netlink; the uplink's end ends the program (`uplink`).
3. Makes a 128-bit X cookie, writes `/tmp/.X11-unix/Xauthority` (0640, the
   stream user's group reads it) and starts `Xvfb :0 -screen 0
   <w>x<h>x24 -nolisten tcp -auth … -displayfd <fd>`.
4. With audio: writes `private/pulse.pa` and starts `pulseaudio -n -F
   private/pulse.pa --daemonize=no --system=no --exit-idle-time=-1
   --disallow-exit --disallow-module-loading --use-pid-file=no`:

   ```
   load-module module-native-protocol-unix socket=/run/session/private/pulse/native auth-anonymous=1
   load-module module-pipe-sink file=/run/session/audio/pcm sink_name=rast format=s16le rate=48000 channels=2 use_system_clock_for_timing=yes
   set-default-sink rast
   ```

   The socket's folder is the unit's own (0700), so anonymous access means
   the session's own processes only. `use_system_clock_for_timing` keeps
   Chrome's playback clock steady while the stream side reads slowly; task
   21 confirms PulseAudio 17's behaviour with a full FIFO.
5. Starts Chrome with the fixed flags below, the CDP pipe on descriptors 3
   and 4, `DISPLAY=:0`, `XAUTHORITY`, `PULSE_SERVER` and `TZ`.
6. Relays CDP to `/run/session/cdp/cdp.sock` (0660): one client at a time,
   accepted only when `SO_PEERCRED` is the package's uid; NUL-framed JSON
   both ways, 16 MiB per message.
7. Keeps X input focus on Chrome's window (no window manager runs).
8. Checks the sandbox 3 s after start and whenever a renderer appears:
   every renderer, GPU and utility process shows `Seccomp: 2` and
   `NoNewPrivs: 1` in `/proc/<pid>/status`, and renderers sit in a user
   namespace other than the program's. One miss stops Chrome; the program
   writes `sandbox` to `private/end-reason` and exits 78, and the session
   ends `exited` / `sandbox`.

**Chrome's flags**, fixed in `chrome.rs`:

```
--kiosk --window-position=0,0 --window-size=<w>,<h> --force-device-scale-factor=<scale>
--user-data-dir=/run/session/profile/chrome
--disk-cache-dir=/run/session/cache --disk-cache-size=268435456
--remote-debugging-pipe --no-first-run --no-default-browser-check --password-store=basic
--hide-crash-restore-bubble --lang=<locale> --ozone-platform=x11
--disable-background-timer-throttling --disable-renderer-backgrounding
--autoplay-policy=no-user-gesture-required
about:blank
```

A test walks every input and asserts that none of these appears:
`--no-sandbox`, `--disable-setuid-sandbox`, `--disable-namespace-sandbox`,
`--disable-seccomp-filter-sandbox`, `--disable-gpu-sandbox`, `--no-zygote`,
`--single-process`, `--enable-automation`, `--headless`,
`--remote-debugging-port`, `--remote-debugging-address`,
`--disable-web-security`, `--ignore-certificate-errors`,
`--allow-running-insecure-content`, `--user-agent`. Values in the flags are
numbers and checked locales only.

**Managed policy**, `config/policy/rast.json` (the spike's set, extended):

| Policy | Value | Why |
| --- | --- | --- |
| `URLBlocklist` | `file://*`, `chrome://*`, `devtools://*`, `chrome-untrusted://*`, `view-source:*` | §9 |
| `ExtensionInstallBlocklist` | `["*"]` | §1 (allow-list per group in phase 5) |
| `ExtensionSettings` | `{"*": {"installation_mode": "blocked", "blocked_permissions": ["debugger"]}}` | no extension drives tabs through `chrome.debugger`; `installation_mode` repeats the blocklist, as this policy takes precedence over it. Phase 5, which lets groups allow extensions, repeats `blocked_permissions` in each extension's own entry (an entry may not inherit it from `"*"`) and pins that in a test |
| `DownloadDirectory`, `PromptForDownloadLocation`, `DownloadRestrictions` | `/run/session/downloads`, false, 1 (dangerous files blocked) | downloads land in the session folder; the spike's 3 blocked all |
| `DeveloperToolsAvailability` | 0 (Chrome's default) | 2 makes Chrome refuse the package's DevTools session on a tab ("Not allowed", seen on Chrome 158 at first light), and with it every page command. The DevTools window stays shut by two walls, each verified enough on its own on Chrome 158: `--kiosk` (Chrome refuses DevTools in it) and `devtools://*` in `URLBlocklist`. The window's filter of F12, Ctrl+Shift+I/J/C and Cmd+Option+I/J/C only spares the person Chrome's refusal dialog; it is no wall, as the window is the person's own. 0 rather than 1 keeps DevTools off policy-installed extensions |
| `IncognitoModeAvailability` | 1 | no private window outside the window's tabs |
| `BrowserSignin`, `SyncDisabled`, `PasswordManagerEnabled` | 0, true, false | Chrome's own account features stay off; site sign-ins keep their cookies in the profile |
| `BrowserGuestModeEnabled`, `BrowserAddPersonEnabled` | false | one profile per account |
| `RestoreOnStartup` | 1 | tabs come back after a stop |
| `PrintingEnabled` | false | — |
| `WebRtcIPHandling` | `default_public_interface_only` | pasta copies the host's addresses into the netns |
| `DefaultNotificationsSetting`, `DefaultGeolocationSetting`, `DefaultSensorsSetting`, `DefaultSerialGuardSetting`, `DefaultWebUsbGuardSetting`, `DefaultWebHidGuardSetting`, `DefaultWebBluetoothGuardSetting`, `DefaultFileSystemReadGuardSetting`, `DefaultFileSystemWriteGuardSetting` | 2 | §8: denied until the window asks per site (after the MVP) |
| `DefaultClipboardSetting` | 2 | §7: `navigator.clipboard` reads, and writes without the person's click or key, are refused; no site can be granted more, and a grant already in the profile is overridden (checked on Chrome 158). Copy and paste by keys and menus still work. The package bridges X's clipboard to the person's device, so one granted site could otherwise read the person's last paste or replace their device's clipboard at any time |
| `AudioCaptureAllowed`, `VideoCaptureAllowed` | false | the server has no microphone or camera for the person |
| `AllowFileSelectionDialogs` | false, with every chooser intercepted over CDP | Chrome opens no file dialog of its own (it would list the unit's file system). Task 23 checked on Chrome 158 that `Page.fileChooserOpened` still fires with the policy off, in the page and in frames of other sites; a chooser the package misses opens nothing |
| `ExternalProtocolDialogShowAlwaysOpenCheckbox` | false | no "always open" choice for external protocols |
| `AutoLaunchProtocolsFromOrigins` | `[]` | no origin launches an external program by itself |
| `MetricsReportingEnabled`, `BackgroundModeEnabled`, `DefaultBrowserSettingEnabled` | false | — |

**Flags.** The fixed list holds no flag of `FORBIDDEN_FLAGS`; gate A grew the
list to 29 (`--no-sandbox` and friends plus `--renderer-cmd-prefix`,
`--utility-cmd-prefix`, `--gpu-launcher`, `--browser-subprocess-path`,
`--disable-features`, `--js-flags`, `--disable-site-isolation-trials`,
`--in-process-gpu`, `--load-extension`, `--proxy-server`,
`--host-resolver-rules`, `--remote-allow-origins`,
`--allow-file-access-from-files`,
`--unsafely-treat-insecure-origin-as-secure`). A flag matches by prefix, so
`--x=value` and longer names count. The sandbox watch names a process by
pid and start time (`/proc/<pid>/stat`, field 22), so a reused pid is a new
process, and `verified` is set only by a renderer in its own user namespace
with more `Seccomp_filters` than the program (where the kernel prints the
count); a GPU process alone never sets it.

Chrome draws in software because the unit has no GPU node, the measured
d1 setup (§1); the policy leaves hardware acceleration at its default.

**Discovery**, in the helper and in the status answer, from a fixed list
(`chrome.rs`, tested against fixture trees):

| Order | Path | Name | Policy folder |
| --- | --- | --- | --- |
| 1 | `/opt/google/chrome/chrome` | Google Chrome | `/etc/opt/chrome/policies/managed` |
| 2 | `/usr/lib/chromium/chromium` (Debian, Arch) | Chromium | `/etc/chromium/policies/managed` |
| 3 | `/usr/lib64/chromium-browser/chromium-browser` (Fedora, RHEL family) | Chromium | `/etc/chromium/policies/managed` |
| 4 | `/usr/lib64/chromium/chromium` (openSUSE) | Chromium | `/etc/chromium/policies/managed` |

- The file must be an ELF executable owned by root and writable by nobody
  else. Scripts, links leaving these folders, and anything resolving into
  `/snap` are refused (Ubuntu's `chromium-browser` is the snap stub).
- The version comes from the package manager's owner query
  (`dpkg-query -S`/`-W`, `rpm -qf`, `pacman -Qo`, as §17.18.5 reads
  owners), never from running the binary; unknown is allowed.
- Needs: `chromium` (Debian `chromium`, Fedora `chromium`, RHEL family
  `chromium` from EPEL, openSUSE `chromium`, Arch `chromium`); on Ubuntu
  the requirement row links Google Chrome's download page instead of an
  Install button.
- On a system that limits unprivileged user namespaces through AppArmor
  (Ubuntu 23.10 and later), Chrome's sandbox works through the `chrome`
  profile shipped with the system; a Chromium without such a profile fails
  the sandbox check, and the session says so rather than run without it.

**Built (task 5, 2026-12-07).** A manual run in a unit with
`PrivateNetwork=yes` and the browser unit's hardening showed Chrome 158 with
`NoNewPrivs 1` and `Seccomp 2` in every process, renderers and the storage
service in their own user namespace, the CDP relay answering
`Browser.getVersion` for the package uid, and root and the stream uid
refused. What the build added to this section:

- Xvfb gets `__EGL_VENDOR_LIBRARY_DIRS=/nonexistent`: on a host with
  NVIDIA's userspace libraries libglvnd otherwise loads NVIDIA's EGL in a
  unit without the device node and Xvfb stops at start.
- The unit's own properties install a seccomp filter, so `Seccomp: 2` alone
  proves little inside it. The check also requires a renderer's
  `Seccomp_filters` to exceed the program's own count (Chrome adds its
  filter on top), where the kernel prints the count. Chrome's GPU process
  (software drawing) and its network service (`--service-sandbox-type=none`,
  as Chrome ships it on Linux) carry only the unit's filter; they pass the
  basic rule, the renderers carry the browser's own sandbox.
- A process is judged after it shows in two scans 250 ms apart; with no
  renderer passing within 10 s the session ends with `sandbox`.
- End reasons written to `private/end-reason`: `sandbox`, `uplink`,
  `display`, `crashed`, `profile`, `config`, `failed`; a stale file is
  removed at start.
- PulseAudio's pipe-sink makes the FIFO 0666; the program sets it to 0640.
- The uplink watch reads `/proc/net/route` for `tap0` each second after a
  5 s start window.
- Open for task 17/18: Xvfb's size is in device pixels and `--window-size`
  matches it; with a scale above 1 the window sends device pixels (only
  scale 1 was tried in this run).

### 18.9 The package

**Server program** (`rast-browser`, in `rast-app-browser.service`):

- *Start.* On the window's `start` message (account from `X-Rast-User`): a
  `video-encode` lease at the window's size (`software: true`), then `POST
  /v1/sessions`. Refusals become the window's messages ("An administrator
  allows browser sessions in Control Panel → Hardware").
- *Attach.* A WebSocket attaches to the account's running session only when
  `X-Rast-User` owns it; administrators included, any other account gets the
  socket closed. The session id in the window's message is a hint (§6).
- *CDP* over `cdp.sock` after checking `SO_PEERCRED` = `peers.browserUid`:
  §8's table (tabs as targets, popups as tabs, ≤ 10 tabs, navigation,
  history, titles, page dialogs, permissions denied, downloads, file
  chooser). The package enables no `Runtime` domain on pages and sends no
  script into them, so sites see an ordinary Chrome (§18.15).
- *Stream* over `stream.sock` after checking `SO_PEERCRED` =
  `peers.streamUid`: W frames in; input, clipboard, signalling and pause or
  resume out.
- *Input routing.* Keys, mouse and wheel go to the stream program (XTest);
  text the key table lacks and IME composition go to CDP
  (`Input.insertText`, `Input.imeSetComposition`). One ordered queue lives in
  the stream program for both transports: it sends a CDP-bound event to the
  server and waits for its acknowledgement before the next XTest event, so a
  committed word arrives before the Enter typed after it.
- *Downloads.* `Browser.setDownloadBehavior` (`default`, events on): Chrome
  handles each download itself into `downloadsInBrowser` (the policy's
  `DownloadDirectory`), so `DownloadRestrictions` and Safe Browsing apply.
  `allow` and `allowAndName` skip both: on Chrome 158 `DownloadRestrictions`
  3 still let a download complete under `allowAndName`, and cancelled it
  under `default`. Over 4 GiB: `Browser.cancelDownload`. On completion:
  take the name out of `filePath` only when its folder is
  `downloadsInBrowser` and it is a plain name, open that file in
  `downloads/` with `O_NOFOLLOW`, require a regular file with one link owned
  by `peers.browserUid`, move it into Home → Downloads with the chunked
  upload, record `browser.download`, delete it. The window shows progress
  and "Show in File Station".
- *Uploads.* `Page.setInterceptFileChooserDialog`; on `fileChooserOpened`
  the window asks "This device" or "RAST files" (`ui.pickFiles`). Bytes from
  the device travel over the WebSocket in 512 KiB pieces; RAST files come
  through `/v1/files/bytes` with ranges. The server writes them into
  `uploads/` (0640, group of the browser user), then calls
  `DOM.setFileInputFiles` with `uploadsInBrowser` paths. 2 GiB per chooser.
- *Stop.* The window's Close or the package's own end; `DELETE
  /v1/sessions/{id}`. With §18.16 #8 (a): 30 minutes after the last window
  left.

**Stream program** (`rast-browser-stream`, in the stream unit):

| Part | Does |
| --- | --- |
| `capture` | x11rb (pure Rust) to `/run/session/x11/X0`, `SO_PEERCRED` = the browser user, Xauthority from the bound folder; XShm by descriptor (memfd), XDamage-gated grabs of the damaged rectangles into a kept frame, nothing grabbed while nothing changes (§5); XFixes cursor shapes (≤ 128 × 128, cached by serial) |
| `encode` | `appsrc` → `nvh264enc` fed BGRx (§2.4 tuning), `vapostproc ! vah264enc`, or `x264enc tune=zerolatency speed-preset=ultrafast intra-refresh=false bframes=0`, per the lease's element; CBR with ~100 ms VBV; IDR on request; `max_num_reorder_frames=0` added to NVENC's SPS (§2.5) |
| `w` | §6's binary frames to the server; acks on decode; ~50 ms send budget before the encoder; ack timeout only with an empty queue; AIMD bitrate (`abr=1`, a7e65be) with thresholds that follow the measured jitter (§14) |
| `rtc` | `webrtcbin`: H.264 (`rtph264pay aggregate-mode=zero-latency`), data channel `input` (ordered), NACK/RTX, PLI/FIR → IDR, TWCC feeding the encoder's bitrate; ICE over UDP with host and srflx candidates; remote candidates on loopback, link-local, multicast or the host's own addresses dropped |
| `input` | DOM `code` → X keycode (US layout), XTest keys, buttons, wheel and moves (coalesced per frame); the ordered queue above |
| `clipboard` | Owns `CLIPBOARD` with the device's text, then Ctrl+V; watches owner changes (XFixes) and sends the page's text to the window; text only, 1 MiB |
| `audio` | Reads the FIFO all the time (no viewer: read and drop); with a viewer `opusenc` 48 kHz 20 ms frames → W binary type 3, or R's audio track |
| `control` | `stream.sock` (0660, `SO_PEERCRED` = the package's uid): one client; pause when the window is hidden, resume with an IDR |

The program sets `PR_SET_DUMPABLE 0`, loads GStreamer plugins from the
system folder only, and treats everything from X (pixels, cursor images,
selection text) as untrusted input of bounded size.

**Window** (`ui/`, built with RAST's `build-app.mjs` at the commit in
`rast-commit.txt`):

- Tab strip (titles and icons from CDP, ≤ 10), address bar (an address or a
  search), Back, Forward, Reload/Stop, a menu with Downloads and Close.
- Video: a `<canvas>` fed by WebCodecs `VideoDecoder` with
  `optimizeForLatency` (W), or a `<video>` with `jitterBufferTarget = 0`
  (R); the newest frame drawn per animation frame; cursor drawn by CSS from
  the shapes; letterboxed when the window's size differs from the session's.
- Input: pointer and wheel scaled to the screen; keys by `code`; a hidden
  `<textarea>` takes composition events for IME (`compositionupdate` →
  `imeSetComposition`, `compositionend` → `insertText`); Mac: Cmd+C, V, X,
  A, Z, Shift+Z, F → Ctrl; Cmd+L focuses the address bar; Cmd+T, W, R and
  Cmd+[, ] act on the window's tabs and history; Cmd+←/→ → Home/End;
  Option+←/→ → Ctrl+←/→; Cmd+Backspace deletes to the line start.
- Hidden window (`visibilitychange`, minimised): pause; shown: resume.
- Reconnect at once after a drop with the session id, then a keyframe; input
  typed during the gap is dropped (§6).
- Audio: W's Opus frames through `AudioDecoder` into an `AudioWorklet`; R's
  track as is. The first click in the window starts audio where the
  device's browser asks for a gesture.
- Dialogs open over the window only.

**Window protocol** (`PROTOCOL.md`, text messages as JSON, binary as §6):

| Direction | Messages |
| --- | --- |
| window → server | `start {width, height, scale, audio, locale, timezone}`, `attach {sessionId}`, `tab.*` (new, close, activate), `navigate {url}`, `back`, `forward`, `reload`, `stop`, `input` (W), `ack {seq}`, `pause`, `resume`, `clipboard {text}`, `rtc.offer/answer/candidate`, `upload.*`, `dialog.answer`, `close` |
| server → window | `ready {sessionId, browser, encoder}`, `tabs {…}`, `nav {…}`, `cursor {…}`, `clipboard {text}`, `download.*`, `chooser {…}`, `dialog {…}`, `rtc.*`, `ended {reason}`, `error {code}`; binary: 1 H.264, 3 Opus |

**Build and release**, modelled on RAST Web:

- Cargo workspace `server` + `stream`, edition 2024, the toolchain of
  `rust-toolchain.toml`, AGPL-3.0-only. The stream program links GStreamer
  dynamically through `gstreamer-rs` with features capped at `v1_20`, so a
  build on the Ubuntu 22.04 runner (glibc 2.35, GStreamer 1.20) runs on
  newer systems; x11rb needs no C library.
- `scripts/build.sh <RAST checkout> [out]` builds the window with RAST's
  frontend; no WebAssembly.
- `.github/workflows/rast-browser.yml`: tests on every change (fmt, clippy,
  tests, third-party notices, the window's typecheck and tests); on a tag
  `rast-browser-v<version>` builds x86_64 (ubuntu-22.04) and aarch64
  (ubuntu-24.04-arm), attests and publishes the release.
- `catalog.config.json`: `packages.rast-browser` (app id `browser`, API
  prefix `/api/browser`, event prefix `browser.`, `releaseRepos`, GitHub
  attestations, icon), left out of the published catalog until phase 5 or
  listed as a preview (§18.16 #4); `minRastVersion` is the first release
  with host API 13.

### 18.10 Tests

| Layer | Tests |
| --- | --- |
| Network rules (`netrules.rs`) | Deny sets from `ip -j addr` fixtures: private and public IPv4 with their prefixes, global IPv6 → its /64, prefixes shorter than /16 or /48 → the address alone, temporary IPv6 addresses, an empty list, an unknown family or a parse error → refusal; additions when the list changes; the ruleset against a golden file; the read-back comparison on `nft -j` fixtures (equal; an element missing; a rule added or reordered → mismatch) |
| Chrome (`chrome.rs`) | Discovery on fixture trees for each row of §18.8 and for the snap stub, a script, a link out of the folder, a group-writable binary; every flag set for every input checked against the forbidden list; the policy against a golden file; locales and scales out of range refused |
| Names and manifest | User names, shortening, uniqueness over a generated set of app ids and account ids; `app.server.sessions` parsed, refused on unknown fields, `stream` checked like `executable`; the needs tables |
| Helper area (fixture) | A fake `Host` (the seam `apps.rs`'s tests use) records every argv and answers `ip`, `nft`, `useradd`, `getent`, `systemctl` and `systemd-run` from scripts: the ten steps in order; a fault at each step → its refusal code and the undo list in reverse; golden argv for the three units; `stop` and the start-up sweep; the profile walk in a temporary tree (links, wrong mode, a non-empty fresh folder; owners injected) |
| Browser program | `session.json` parsing; NUL framing and the 16 MiB cap; peer checks over socket pairs; the sandbox check on fixture `/proc/<pid>/status` files; the Xauthority bytes |
| Session table and service | Limits (per account, per server, starts at once, memory); revisions, waiters, ended list; each end reason, including a lease's end ending the session and the session's end ending the lease (`session-ended`); grant taken back; access lost; a new server pid |
| Host API 13 (`tests/api_e2e.rs`, scripted helper as for host API 12) | `granted: false` and 403 without the grant; 503 `helper_old`, `not_ready` with requirements, `low_memory`, `busy`; a start; `session_exists` with the id; `too_many_sessions`; `lease_mismatch`; `lease_unsupported`; `DELETE` and the lease's end; revoke, administrator End, deactivation and restart reasons; the long poll; chunked upload (quota, name taken, wrong offset, complete with File Station's events, idle drop); byte ranges; administrator routes 403 for other accounts; `hardware.sessions` in `KNOWN_EVENTS`; activity-log entries hold no URL |
| Frontend | Session rows, the switch's text and states, requirement rows with Install; the SDK export list (`sdk-v1.json`) |
| Root-only, this server (`scripts/test-session-netns.sh`) | Runs the branch's helper on its own socket (`RAST_TERMINAL_SOCKET`, `RAST_TERMINAL_PEER_USER`), prepares a throwaway app with a stub stream program, starts a real session and checks from a probe unit joining the session's netns as its browser user with the browser unit's properties: every socket listening on the host (`ss -Hltnu`) refused on every host address and on loopback; the gateway, cloud metadata, the Docker bridge and Tailscale addresses refused; DNS to the host's stub refused, to the public resolvers answered; public HTTPS over IPv4 and IPv6 reachable. Inside the browser unit: `/run` holds only the session's folders; the host's abstract sockets are absent (`ss -xl`); `/proc` shows only the unit's processes; renderers show `Seccomp: 2`, `NoNewPrivs: 1` and their own user namespace; Chrome's flags match the list. Killing pasta ends the session; `stop` leaves no unit, netns or session folder and keeps the profile. The script lists what it creates and removes only that, and runs with the maintainer's OK |
| Package | Server: protocol, attach rules (owner only, administrators included), download checks on temporary folders (links, hard links, other owners injected), upload names, CDP routing with a fake CDP peer. Stream: SPS rewrite, W framing, ack and bitrate state machine, key table, ICE candidate filter, clipboard bounds. Window: key and Mac mapping, IME sequences, transport switch decisions, reconnect, decoder queue |

### 18.11 Tasks

Each Rust task ends with `cargo fmt --all -- --check`, `cargo clippy
--locked --all-targets -- -D warnings` and its tests; each frontend task
with `npm run typecheck` and `npm test` in `frontend/`; all as the
repository's owner with the disk `TMPDIR` (§17.12). The test-runner runs the
full suite after each task. Package containers and builds run one at a time
with `nice`/`ionice`. Sizes: S up to ~300 lines, M up to ~800, L more.

| # | Task | Owner | Files | Done when | After | Size |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | Network rules | implementer | `src/sessions/netrules.rs` | the network-rule tests | — | S |
| 2 | Chrome discovery, flags, policy | implementer | `src/sessions/chrome.rs` | the Chrome tests | — | S |
| 3 | Manifest field and needs | implementer | `src/packages/manifest.rs`, `docs/rast-package.schema.json`, `src/hardware/needs.rs` | the manifest and needs tests | — | S |
| 4 | Helper `session` area: users, folders, profile walk, netns and ruleset, holder and net unit, browser and stream units, stop, status, sweep | implementer | `src/terminal/{mod,helper,unit,sessions}.rs`, `src/terminal/apps.rs` (the `sessions` bind) | the fixture tests and golden argv | 1, 2, 3 | L |
| 5 | Browser program | implementer | `src/sessions/browser.rs`, `src/main.rs` | its unit tests; a manual run under `systemd-run` on this server shows Chrome sandboxed with the relay answering | 2 | L |
| 6 | Root-only checks, including pasta's flags against the installed `--help`, and the gate A list: (1) `findmnt /dev/shm` inside both units shows a private 512M tmpfs and Chrome and GStreamer work with it; (2) running a file from downloads or uploads fails inside the browser unit (`NoExecPaths`); (3) `systemd-run --expand-environment=no` is accepted; (4) `fs.protected_hardlinks=1` is set; (5) route reads work with Tailscale, Docker, a def1 VPN and `ipv6.disable=1`, and the 64 KiB deny limit holds; (6) a start with slow `systemctl` answers, and a stop during a start (the `cancelled` case) leaves no unit, netns or folder; (7) deep and non-UTF-8 trees are removed over several passes; (8) note what the GTK file dialog lists until task 23 decides on `AllowFileSelectionDialogs`; (9) a profile with more than 65 536 files in one folder (a page fetching about 70 000 small unique URLs) still starts and measures, and Chrome's cache lives in `/run/session/cache` on the data disk and is gone after the stop; (10) `status` lists `unrecorded` for a unit with no record and RAST stops it; (11) after a reboot an existing profile is still accepted; (12) the `trusted.rast.owner` attribute is present on the profile (`getfattr -n trusted.rast.owner`) and a non-root user cannot read it; (13) rename the profile between the helper's check and the unit start (a second folder, same owner and mode 0700, in its place) and confirm the browser program refuses with the end reason `profile-changed` | implementer writes, test-runner runs | `scripts/test-session-netns.sh` | every check passes on this server; output kept with the PR | 4, 5; passt installed (§18.12 step 4) | M |
| 7 | Session table and service | implementer | `src/sessions/{mod,service}.rs`, `src/hardware/{lease_service,leases}.rs`, `src/apphost/mod.rs`, `src/main.rs` | the session tests | 4 | M |
| 8 | Host API 13 routes, chunked upload, byte ranges | implementer | `src/apphost/{host_sessions,host_api}.rs`, `tests/api_e2e.rs` | the host API 13 tests | 7 | M |
| 9 | Administrator routes, `sessions` grant key, events, audit | implementer | `src/api/hardware.rs`, `src/access/mod.rs`, `frontend/src/core/sse.ts`, `tests/event_kinds.rs`, `tests/api_e2e.rs` | the administrator tests | 7 | S |
| 10 | Control Panel → Hardware: Browser sessions switch, sessions under In use with End, requirement rows | ui-builder | `frontend/src/apps/controlpanel/hardware*.ts`, `frontend/src/core/types.ts`, tests | with `scripts/run-local.sh` and a scripted helper: the switch, a session row and End follow live; screenshots light, dark and phone width | 9 | M |
| 11 | File Station picker in the SDK | ui-builder | `frontend/src/core/sdk.ts`, `sdk-v1.json`, `frontend/src/apps/files/picker.ts` | the SDK test lists `ui.pickFiles`; a test window picks a file | — | S |
| 12 | RAST docs | docs-writer | `docs/APP-PACKAGES.md` (`hostApi` 13, `sessions`, upload routes), `docs/API.md`, `docs/TERMINAL.md` (`session` 1), `docs/ARCHITECTURE.md`, `docs/GROUPS.md` (event kind), `CHANGELOG.md`, §1/§4 here and this section's status | coordinator review | 8–11 | S |
| 13 | Security review, gate A | security-reviewer | the RAST PR, with §18.14 and task 6's output | findings fixed or answered | 6, 12 | — |
| 14 | RAST rollout | coordinator | — | §18.12 steps 1–4 | 13 | — |
| 15 | Package scaffold: workspace, manifest, `PROTOCOL.md`, build script, workflow, catalog entry (unpublished) | implementer | `apps/rast-browser/**`, `.github/workflows/rast-browser.yml`, `catalog.config.json` | the workflow's test job passes on the PR | 3 | M |
| 16 | Server program: host client, start and attach, CDP control, window protocol, W relay, input routing | implementer | `server/src/*` | its tests; against RAST from task 8 on `run-local.sh`, a session starts, tabs and navigation work through `curl`-driven messages | 15, 8 | L |
| 17 | Stream program, W: capture, encoders per lease, SPS fix, acks and bitrate, XTest input with the ordered queue, cursor shapes, pause and resume | implementer | `stream/src/*` | its tests; a frame dump decodes; typing via the queue keeps its order | 15 | L |
| 18 | Window: tabs, address bar, buttons, W canvas, input with IME and Mac shortcuts, hidden → pause, reconnect | ui-builder | `ui/*` | its tests; against a mock server the window draws frames and sends input | 15 | L |
| 19 | First light on this server: control path and W video; latency S2 and S3 as §2.4; Google sign-in smoke check | coordinator + test-runner | — | a page browses in the window; numbers recorded in §2-style tables; the sign-in result recorded | 14, 16, 17, 18 | — |
| 20 | R: `webrtcbin` video, data channel input, NACK/RTX/PLI, TWCC → bitrate, ICE filter; the window's peer connection and the W ↔ R switch | implementer + ui-builder | `stream/src/rtc.rs`, `server/src/window.rs`, `ui/` | LAN and Tailscale clients move to R; W stays through the Tunnel; P1 numbers recorded | 19 | L |
| 21 | Audio: FIFO → Opus, W audio messages with `AudioDecoder` and `AudioWorklet`, R's audio track; PulseAudio's pipe-sink with a full FIFO checked | implementer + ui-builder | `stream/src/audio.rs`, `ui/` | YouTube plays with sound on both transports; lip sync within 100 ms | 19 (R part: 20) | M |
| 22 | Clipboard both ways | implementer + ui-builder | `stream/src/clipboard.rs`, `ui/` | copy and paste both ways with plain text | 19 | S |
| 23 | Downloads and uploads; `AllowFileSelectionDialogs` with interception checked | implementer + ui-builder | `server/src/{downloads,uploads}.rs`, `ui/` | a PDF and a 200 MB file arrive in Home → Downloads live; a Gmail attachment from the device and from RAST files | 8, 11, 19 | M |
| 24 | Fallbacks: switching on stalls, reconnect and resume, W thresholds that follow jitter; the screen following the window (RandR in Xvfb if it resizes in place, else letterbox and "Fit to window" restarting Chrome with tabs restored) | implementer + ui-builder | stream, server, `ui/` | a cut WebSocket resumes within 2 s with a keyframe; resize behaves as chosen | 20 | M |
| 25 | Security review, gate B | security-reviewer | the package PR, with §18.14 | findings fixed or answered | 20–24 | — |
| 26 | Package docs | docs-writer | `apps/rast-browser/{README.md,CHANGELOG.md,PROTOCOL.md}` | coordinator review | 25 | S |
| 27 | Preview on prod and the live check | coordinator | — | §18.12 steps 5–8, §18.13 | 26 | — |

### 18.12 Rollout

1. RAST PR from `feat/rast-browser-launcher`; gate A (task 13); merge.
2. `~/rast-automation/deploy-build.sh` (local build, no release). It backs
   up the database as always; schema stays 34. RAST restarts, package
   servers restart with it. Expected: `/v1/info` says 13; Control Panel →
   Hardware shows Browser sessions with "Restart the terminal helper"; RAST
   AI and RAST Web work as before.
3. Helper restart with the maintainer's OK (open root shells end). The
   status then reports `session: 1`. The helper unit gains
   `LimitNOFILE=65536`, and only `sudo rast terminal enable` rewrites the
   unit file (it compares the text, writes it, runs `daemon-reload` and
   restarts the helper). `deploy-build.sh` restarts `rast` and `rast-worker`
   only, `rast update` does not touch the unit, and Control Panel's
   "Restart the terminal helper" runs `systemctl restart
   rast-terminal.service`, which keeps the old unit file: an existing install
   runs `sudo rast terminal enable` for this step.
4. passt with the maintainer's OK: the Install row on Control Panel →
   Hardware (Ubuntu universe). Task 6's script runs now unless it ran
   before.
5. Package preview with the maintainer's OK: a build of the package branch
   (workflow artifacts, or built here as RAST Web's previews were),
   version `0.1.0-preview.<n>`, `minRastVersion` set to the version prod
   reports. Installed by hand as RAST Web's previews: database backup
   first, the archive unpacked into RAST's package root with its
   `.rast-install.json` and `current` link, the package rows added, RAST
   restarted. §18.16 #4 offers a prerelease catalog entry instead.
6. The maintainer grants RAST Browser "Browser sessions", the NVIDIA GPU
   and the CPU on Control Panel → Hardware.
7. Live check (§18.13).
8. Rollback: the package through App Center's Uninstall (sessions end,
   grants go, the data folder with profiles stays; deleting it waits for
   the maintainer's OK); RAST through `rast.rollback-build` (no schema
   change) and a helper restart with the maintainer's OK; passt stays
   installed unless the maintainer asks.

RAST version: the next release carries host API 12 and 13 together; the
catalog entry's `minRastVersion` is that release. Needs the maintainer's
OK: the helper restart, installing passt, the preview install and its RAST
restart, the grants, signing in to a Google account during the live check
(the maintainer signs in), a Tunnel restart for the reconnect test, removing
any test data, publishing a catalog entry, and tagging a release.

### 18.13 Live check on this server

| Check | Expected |
| --- | --- |
| Control Panel → Hardware after steps 3–4 | Browser sessions: every requirement met (Google Chrome 158, pasta, Xvfb, PulseAudio, GStreamer parts); the RAST Browser switch off until the maintainer turns it on |
| An administrator and another account open RAST Browser | each gets its own session; `ps` shows Chrome under `rast-ses-browser-u<id>`, the stream under `rast-ses-browser-s<n>`, pasta under `rast-ses-browser-n<n>`; each profile 0700 and its owner's |
| YouTube | a video plays with sound in the window on the maintainer's Mac, through the Tunnel (W) and over Tailscale (R) |
| Gmail and Google sign-in | the maintainer signs in; the inbox loads; after a window reload and after a RAST restart the account is still signed in (cookies in the profile) |
| Latency, as §2.4 | S2 typing and S3 scroll with the spike's probe page from this server (loopback) and from the Mac (P1): W·NVENC typing p95 ≤ 50 ms on loopback, software ≤ 80 ms; scroll fps and bitrate recorded beside §2.4's rows |
| Idle and hidden | hidden window: stream unit about 1 % of a core, 0 fps; the NVIDIA GPU sleeps again after the session ends |
| Downloads, uploads, clipboard, IME, Mac shortcuts | as tasks 21–23 say; a Japanese or Chinese IME composes into a text field |
| Network rules | task 6's script passes against the live session |
| Grant taken back; administrator End | the session ends at once with `revoked` / `ended-by-admin`; the window says so |
| Logs | `journalctl -u 'rast-session-*' -u rast-app-browser` and the activity log hold none of the visited domains |

### 18.14 Security notes for the reviewer

Hard rules and where they hold:

| Rule | Enforced by |
| --- | --- |
| Chrome keeps its sandbox; `--no-sandbox` never appears | RAST's own browser program builds the flags from a fixed list (`chrome.rs`), tested against the forbidden list; packages pass no flag. `NoNewPrivileges` removes the setuid fallback, so Chrome either sandboxes with user namespaces or refuses to start. The program checks `Seccomp: 2`, `NoNewPrivs: 1` and own user namespaces on every renderer and ends the session on a miss |
| A dedicated unprivileged user | Browser user per app and account, stream user per slot, net user per slot; empty capability sets in the browser and stream units; markers checked on adoption. pasta's net user holds `CAP_SYS_ADMIN` in the host's user namespace while pasta runs, because joining a netns that belongs to it needs that capability; `RestrictNamespaces`, a `SystemCallFilter` and `ProtectProc=invisible` on the net unit limit what it reaches, and `CAP_NET_ADMIN` is gone once pasta is set up (§18.7) |
| Per-session netns refusing loopback, private ranges, link-local with cloud metadata, RAST's ports | Three walls (§18.6): nftables in the netns, `IPAddressDeny` on the browser unit, `IPAddressDeny` on pasta's unit. The host's addresses with their prefixes are in every set, so RAST's ports on any address are covered. pasta forwards no port and maps no host address. Fail closed on odd addresses, a failed ruleset or a differing read-back. Per-group private ranges are phase 5 and default off |
| Profiles at `<RAST_APP_DATA>/accounts/<id>/profile`, 0700, never shared | §18.5: one browser user per account; the helper's `O_NOFOLLOW` walk with empty-check and descriptor `fchown`; the program's check after the bind; the package user reads nothing inside |
| No URLs in logs | Chrome's, Xvfb's and PulseAudio's stderr to `/dev/null`; the browser program, the helper and RAST log session ids, uids and codes only; the CDP relay logs no message; pasta runs `--quiet`; navigation travels in WebSocket bodies; the package logs no URL, title or search (reviewed in gate B) |
| Session start and stop, downloads, grant changes in the activity log | `hardware.session.start` / `.end`, `browser.download`, `hardware.grant` / `.revoke` (§18.3) |
| RAST Web stays until phase 5; the app is RAST Browser | the catalog keeps `rast-web`; the new entry is `rast-browser` |
| A new host API version, nothing weakened | host API 13 only adds; `rast.service` keeps `PrivateDevices`, `NoNewPrivileges`, `RestrictNamespaces`, its address families and `MemoryMax=1G`; package units keep their properties and gain one bind, only for apps declaring sessions |

§9 rows:

- Own resolver: public resolvers in a bound `resolv.conf`; the host's stub
  is loopback and refused; `hosts` bound with localhost only.
- Allow-listed `/run`: `TemporaryFileSystem=/run` plus the session's binds;
  also `/var`, `/srv`, `/mnt`, `/media`, `/opt` and `ProtectHome=tmpfs`;
  RAST's data, storage and known secret folders inaccessible.
- Abstract sockets: the browser unit's netns hides the host's; the stream
  unit reaches X by path and checks `SO_PEERCRED`.
- Three users: browser, stream, package (plus pasta's); sockets between them
  check `SO_PEERCRED` on both ends (the package checks `peers`).
- Secrets out of argv: the X cookie is made inside the unit and written to a
  0640 file; the session units get no RAST token; TURN credentials arrive in
  phase 5; `ProtectProc=invisible` on both session units.
- Managed policy bound read-only with `TemporaryFileSystem=/etc/opt` (or
  `/etc/chromium`).
- Devices: `PrivateDevices=yes`; the stream unit gets only the nodes the
  helper found for the lease's device key, never a path from RAST or the
  package; V4L2 refused until its keys are stable.
- Limits per unit (§18.7); 4 sessions per server, 2 starts at once, a
  3 GiB memory floor.
- ICE: remote candidates on loopback, link-local, multicast or the host's
  addresses dropped, and `IPAddressDeny` on the stream unit; no TCP
  listener (`SocketBindDeny`). The stream unit denies each host address
  alone, without its prefix, so R reaches clients on the server's own LAN
  (decided 2026-12-07); the package's server unit already shares the host
  network, so this adds no reach a package lacks today.
- Routes and the WebSocket pass RAST's sign-in, CSRF and access checks
  (phase 3's pass-through); attach only by the owning account.

Also for the reviewer:

- The package is trusted with the sessions it starts: through CDP it can
  read and act on every page of a running session. The grant is off by
  default, administrators only, audited, bound to app and package id, and
  says this in plain words. RAST checks the account's access at the start
  and every 60 s, and starts sessions only for accounts that may open the
  app.
- The helper takes RAST's computed values only: checked types, the stream
  path from the signed manifest checked again, device keys matched against
  its own sysfs read, elements from a fixed list.
- `downloads/` is writable by the package's group (it deletes moved files);
  the package already controls the browser through CDP, so this adds
  nothing. The helper removes session folders without following links.
- XShm by descriptor lets the X server write into the stream's capture
  buffer: pixels only, parsed by nothing.
- A host address that appears during a session is denied within 10 s; the
  ranges already cover private, CGNAT, Docker and Tailscale addresses. The
  server's public address behind a router is reached as any internet
  visitor reaches it: RAST's sign-in.
- Bounds: 4 sessions; 2 starts; 4 waiters and 64 ended entries per app for
  10 minutes; 4 open uploads per app, 8 MiB per chunk; CDP messages 16 MiB;
  clipboard 1 MiB; cursor images 128 × 128; downloads 4 GiB; uploads 2 GiB
  per chooser.
- Follow-up (phase 5, with Forget): an account-level "clear site data /
  reset browser profile" action, for a profile a site has pushed over 8 GiB
  or 400 000 entries (the start then refuses with `disk` until it is
  cleared; today an administrator removes the folder).
- Known limits (gate A, recorded not fixed):
  - `--expand-environment=no` on `systemd-run` needs systemd 254 or newer;
    older systemd refuses the unit (the start fails with `unit_failed`).
  - An IPv6 LAN /64 outside the host's /56 that is reached only through the
    default route stays reachable (no route and no address names it).
  - The browser users and the profiles of deleted accounts are kept until
    phase 5's Forget; the `userStamp` stops a new account from adopting
    them.
  - `sys::names` (the package-ownership walk in `apps.rs`) still reads a
    whole listing: a capped read there would leave a name's owner unchanged.
    The session walks (removal, measuring, the sweep) use `names_capped`
    (65 536 names a listing, read again after the first are gone).
  - pasta holds `CAP_SYS_ADMIN` in the host's user namespace while it runs
    (joining a netns that belongs to it needs that). What it reaches is
    limited by pasta's own seccomp filter and sandbox and by the net unit's
    `RestrictNamespaces`, `SystemCallFilter` and `ProtectProc=invisible`;
    `IPAddressDeny` (wall 3) still binds its host-side sockets. Each slot's
    pasta and holder run as the slot's own net user, so the kernel's uid
    check keeps one session's pasta out of another session's holder, pasta
    and netns (I3). A netns inside a user namespace of the net user would
    leave pasta no capability on the host; that design is for phase 5.
  - Upload routes check `acting_user` as the existing `/v1/files` routes
    do (I6).
  - `/dev/shm` of the stream unit is private now, but the profile and
    the rest of the browser unit's own writable paths are not `NoExec`
    (I8, remaining paths).
  - The 4 GiB / 8 GiB / free-space limits are RAST's: the helper measures
    at most every 60 s per session, so a session can pass a limit for up to
    a minute. A tree too big to measure (400 000 entries or depth 64) counts
    as over the limit.
  - The `profile.owner` marker lives in the account folder the package
    owns; it is root-owned and the helper checks owner and size, but the
    package user can remove or replace the folder around it, which the
    helper then refuses.
- No new crate, port, `rast.toml` key or table in RAST. The package adds
  `gstreamer-rs` and `x11rb` (third-party notices regenerated).

### 18.15 Risks

- **Google sign-in.** Google refuses sign-ins from browsers it thinks are
  automated. RAST sends no `--enable-automation`, the package enables no
  `Runtime` domain on pages and injects nothing, and Chrome keeps its own
  user agent; Xvfb and the server's address remain signals. Task 19 checks
  early; §18.16 #3 holds the fallbacks.
- **pasta across versions and profiles.** Flags and the AppArmor path are
  checked in task 6; older pastas without a flag refuse starts.
- **PulseAudio's pipe sink** with a full FIFO may block Chrome's playback;
  the stream program drains it always, and task 21 checks.
- **Xvfb resizing** in place may be missing; task 24 falls back to
  letterboxing and a restart.
- **Memory.** Four sessions at their limits take 16 GB; the 3 GiB floor and
  the cap keep RAST and the server responsive.
- **System uids.** One per account that uses the browser, plus 9 per app
  (the package user, 4 stream users and 4 net users); the system uid range
  holds several hundred.
- **Deploys end sessions** (`BindsTo` on the app's server); tabs return at
  the next start.
- **Chrome updates under a running session** (§14): new sessions take the
  new version; "Restart to update" is phase 5.
- **Backups.** Profiles owned by browser users are unreadable to `rast`;
  phase 5 decides whether Backup Center takes them.
- **Desktop icons** left by the removed Chrome-based Browser (app id
  `browser`) open RAST Browser once it is installed.

### 18.16 Open questions

| # | Question | Options, recommended first |
| --- | --- | --- |
| 1 | Transport order | (a) W first and R as an upgrade inside phase 4, as §1 and §12 decided on 2026-12-05: W is the path through Cloudflare Tunnel and shows the first frame at once; R takes over on LAN and Tailscale when it measures better. (b) The plan's ladder: WebRTC UDP first, then TURN, then W |
| 2 | Installing pasta on prod | (a) The Install row in Control Panel → Hardware after the helper restart, clicked by the maintainer (`passt` from Ubuntu universe, libc only). (b) `apt install passt` by the maintainer. (c) veth + host nftables instead: no new package, but forwarding, NAT and rules in the host's own firewall |
| 3 | Google sign-in under CDP | (a) Smoke check at first light (task 19) with the maintainer's account; if Google refuses, the package detaches CDP from tabs on Google's sign-in pages and follows them from `Target.targetInfoChanged` only. (b) The same check; if it refuses, a sign-in mode that restarts Chrome without the CDP pipe for the sign-in, then normally. (c) Document the refusal and sign in elsewhere |
| 4 | The preview on prod | (a) Installed by hand as RAST Web's previews were, with a database backup and the maintainer's OK. (b) A prerelease entry in the signed catalog (every administrator sees it as a preview). (c) Wait for phase 5's release |
| 5 | Where the stream program is named | (a) The signed manifest (`app.server.sessions.stream`), checked at install and by the helper. (b) Each `POST /v1/sessions` |
| 6 | The browser unit's program | (a) RAST's own (`rast session browser`): flags, policy, Xvfb, PulseAudio and the CDP relay are reviewed once in core and the sandbox rule holds for every package. (b) The package's executable with RAST checking its flags, as §4 first said |
| 7 | Stream users | (a) Static slot users per app (uids known before start, folders made for them). (b) `DynamicUser` (uids known only after start, so folder owners need a second step) |
| 8 | Idle stop | (a) A fixed 30 minutes after the last window left, in phase 4 (package constant); the setting in phase 5. (b) All in phase 5; until then sessions run until closed, ended by an administrator or a restart |
| 9 | Profile location | (a) The hard rule's `<RAST_APP_DATA>/accounts/<id>/profile`, guarded by the helper's walk and the program's check (§18.5). (b) A root-owned `<data_dir>/apps/<app>/profiles/<id>` outside the package's folder: simpler checks, a different path from the hard rule |
| 10 | Sound on systems with PipeWire only | (a) PulseAudio in phase 4; PipeWire's own server in phase 5; until then those sessions run without sound and say so. (b) Both now |
| 11 | TURN | (a) Phase 5 with administrator settings (no TURN service is set up yet). (b) Phase 4 with a package-side settings file |

**Answers (2026-12-07).** The maintainer chose (a) for 1, 2, 4 and 8; the
others follow the recommendation (a). So: W first and R as an upgrade
inside phase 4; `passt` through the Install row on Control Panel →
Hardware; the preview installed by hand with a database backup; a fixed
30-minute idle stop now and its setting in phase 5; the stream program
named in the signed manifest; RAST's own browser program; static stream
slot users; the hard rule's profile path; PulseAudio now; TURN in phase 5;
the Google sign-in smoke check at first light with the CDP detach as the
fallback.
