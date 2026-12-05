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
for later phases. Phase 1 (hardware detection) is planned in §15.

## 1. Decision summary

```
device: RAST window                      server
───────────────────                      ───────────────────────────────────────────────
tabs, address bar ── HTTPS / WSS ──────► rast.service: sign-in, CSRF, access checks
canvas ◄──────── W: H.264 frames ─────── │  /api/<prefix>/ → rast-browser server program
                                         │  (WebSocket pass-through, host API 12)
                                         │      │ sessions, signalling, CDP control
                                         │      ▼ root helper starts two units per session
<video> ◄─────── R: WebRTC (UDP) ─────── stream unit: host netns, leased encoder
input ─── data channel or WebSocket ───► │  XDamage-gated capture → H.264 → W or R
                                         │  XTest keys and mouse
                                         ▼  X socket (peer uid checked)
                                         browser unit: own netns + nftables, render lease
                                            Xvfb + Chrome/Chromium deb, sandbox on, CDP pipe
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
| RAST core scope | Phase 3 adds a session launcher and WebSocket pass-through for packages (host API 12). Phases 1–2 probe devices through the root helper (§4, §12). |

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
| browser unit, per session | Xvfb + Chrome (sandbox on) + CDP pipe relay | its own user | own netns, deny list, own resolver | the leased render node | `MemoryHigh=1.5G`, `MemoryMax=2G`, `TasksMax=1024`, `CPUWeight=50` |
| stream unit, per session | capture, encode, XTest input, WebRTC; audio in phase 4 | a second user | host netns (reaches LAN and Tailscale clients); loopback, link-local, multicast and the host's own addresses denied (§9) | the leased encoder | `TasksMax=512`, `MemoryMax=2G` in the spike (never hit; §11) |

Between the units, all in a runtime folder only the session's users reach:

- **X display:** Xvfb's socket file, bound at `/tmp/.X11-unix` in both
  units; no TCP. The stream unit checks the X server's peer uid
  (`SO_PEERCRED`) after connecting.
- **CDP:** Chrome speaks CDP over `--remote-debugging-pipe` only. A relay in
  the browser unit offers it on a 0600 Unix socket and accepts only the
  package server's and the stream unit's uids.
- **Frames for W:** the stream unit hands H.264 access units to the package
  server over a Unix socket; the package server writes them to the
  WebSocket.
- **Audio (phase 4):** a per-session PulseAudio (or PipeWire) null sink
  whose socket lives in the same folder.

**Host API 12** (phase 3) adds, besides the plan's hardware leases:

- **Session launcher.** A permission the administrator grants per package
  (shown with what it allows: units, the host network for the stream unit,
  devices); packages without it start no sessions. RAST's root helper
  starts a session's two units from templates in RAST, never from
  properties the package passes. The
  package names which of its own executables run in each unit; RAST computes
  the user, netns and deny list, profile folder, limits and devices from the
  account, the group's settings and the session's leases. One session per
  account; leases end with the session; revoking the app's grant stops its
  sessions. Session start and stop go to the activity log.
- **Lease kinds:** `video-encode` (plan) and `render` (Chrome's GPU
  drawing). The browser unit gets the render node, the stream unit the
  encoder.
- **WebSocket pass-through** under `apiPrefix`, checked like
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
| Downloads | `Browser.setDownloadBehavior` (`allowAndName`) into a per-session folder; on `Browser.downloadProgress` done, the package server copies the file into Home → Downloads through the host API (quota, File Station events) with 706fbc1's checks (`O_NOFOLLOW`, one link, owned by the session's user), then deletes it |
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
| Phase 3: hardware leases | Leases (`video-encode`, `render`) + session launcher + WebSocket pass-through, all in host API 12 | `rast.service`'s hardening forces per-session units; the proxy drops WebSocket upgrades |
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
| Uploads under policy | The spike sets `AllowFileSelectionDialogs: false` | Check that `Page.setInterceptFileChooserDialog` still fires with it | 4 |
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
- `LD_LIBRARY_PATH` is never set. Phase 0's extracted-library workaround is
  not repeated: a missing or mismatched library is reported, with a hint.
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
  absolute path, without a shell. `LD_LIBRARY_PATH` is never set; GStreamer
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
