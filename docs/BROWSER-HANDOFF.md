# Handoff RAST Browser (fase 4, task 15–27)

Diperbarui 2026-12-10. Rencana lengkapnya ada di [BROWSER-DESIGN.md](BROWSER-DESIGN.md) §18:

- daftar task: §18.11
- rollout: §18.12
- uji langsung: §18.13
- catatan untuk reviewer keamanan: §18.14

Dokumen ini mencatat posisi pekerjaan saat ini. Dengan dokumen ini, sesi baru di perangkat mana pun bisa melanjutkan tanpa riwayat percakapan sebelumnya.

## Branch

| Repo | Branch | Isi | PR |
| --- | --- | --- | --- |
| RAST | `fix/session-file-dialogs` | Kebijakan Chrome `AllowFileSelectionDialogs: false` dan dokumen ini | [#25](https://github.com/Enricko/RAST/pull/25), menunggu persetujuan merge |
| RAST | `fix/lettre-advisories` | lettre 0.11.26 untuk lima advisory 2026-12-09 (termasuk injeksi perintah SMTP) yang membuat `cargo audit` gagal di semua branch | [#26](https://github.com/Enricko/RAST/pull/26); merge sebelum #25, lalu update branch #25 |
| RAST | `test/session-netns` | `scripts/test-session-netns.sh`, pemeriksaan khusus root untuk sesi yang sedang berjalan (task 6) | dibuka bersama PR paket (task 27) |
| rast-packages | `feat/rast-browser` | Paket `apps/rast-browser`, task 15–23 | dibuka di task 27 |

## Status task

| Task | Status | Commit paket |
| --- | --- | --- |
| 15–19: scaffold, server, stream W, jendela, uji pertama | selesai | `ef9de2a` … `96aedb2` |
| 20: WebRTC (R) | selesai | `af52b62`, perbaikan `09e2097` |
| 21: suara | selesai | `d1bd3e6` |
| 22: clipboard dua arah | selesai, terpasang di produksi | `6d48eeb`; RAST `82c620f` (#24) |
| 23: download dan upload | selesai, review keamanan APPROVE (2026-12-10); menunggu pemasangan dan uji penerimaan | `bd29457`, `899b5e9` |
| 24: fallback, sambung ulang, ukuran layar | belum | — |
| 25: review keamanan gate B | belum | — |
| 26: dokumentasi paket | belum | — |
| 27: preview di produksi dan uji langsung | belum | — |

### Task 23

- **Download:** masuk ke Home → Downloads, maksimal 4 GiB per file. Setiap download tampil sebagai baris di bawah halaman, dengan tombol Stop dan "Show in File Station", dan tercatat di activity log (`browser.download`).
- **Upload:** pemilih file di halaman, termasuk di iframe situs lain, membuka dialog "This device" / "RAST files". Batasnya 100 file dan 2 GiB per pemilihan, serta 4 GiB per sesi.
- **Dialog halaman** (`alert`, `confirm`, `prompt`) tetap memakai dialog Chrome yang tampil di gambar halaman.
- Detail protokolnya ada di `apps/rast-browser/PROTOCOL.md`, bagian "Downloads" dan "File choosers".
- **Tes:**
  - Server 115, stream 79, jendela 35, dan tes kebijakan RAST semuanya lulus.
  - `files_with_chrome` (Chrome 158 headless, dijalankan manual) juga lulus. Pemilih file tertangkap dengan `accept` + `multiple`, file dari perangkat sampai ke input, dan download pindah dengan isi yang sama persis.
- **Review keamanan:** APPROVE setelah dua perbaikan di `899b5e9`.
  - Download sekarang lewat penanganan Chrome sendiri (`Browser.setDownloadBehavior` `default`), sehingga `DownloadRestrictions` dan Safe Browsing berlaku. `allowAndName` melewati keduanya; reviewer membuktikannya di Chrome 158.
  - File yang selesai hanya diambil bila `filePath` berada tepat di folder unduhan sesi.
  - Upload hanya diterima dari jendela yang sedang menampilkan halaman (tidak dijeda).
  - Saran yang belum dikerjakan, tidak memblokir: satu konstanta bersama di RAST untuk `/run/session/downloads` (`DownloadDirectory` di `src/sessions/chrome.rs` dan `downloadsInBrowser` di `src/sessions/service.rs`). Kalau keduanya berbeda, download gagal secara aman.
- **Uji penerimaan oleh pemilik setelah preview.12 terpasang:**
  - download PDF dan file 200 MB;
  - lampiran Gmail dari perangkat dan dari RAST files.

## Produksi (server ROG ini)

- **RAST:** `82c620f` (#24), di-deploy 2026-12-09 02:41 UTC (backup `rast-20261209-024116`). Helper `rast-terminal` sudah di-restart dan melaporkan `session: 1`.
- **Paket:** `rast-browser 0.1.0-preview.11` (paket `6d48eeb`), di `/var/lib/rast/packages/runtimes/rast-browser/current`.
- **preview.12:** sudah di-build dari paket `899b5e9` tetapi belum dipasang, di `~/.cache/rast-tmp/rast-browser-preview/build12/rast-browser-0.1.0-linux-x86_64.tar.gz`. `install-preview.sh` sudah diuji kering pada database tiruan (skema produksi, tanpa data).
- **Masalah yang ditunda pemilik:**
  - Lag lewat R: saat ada packet loss, AIMD menurunkan bitrate sampai 0,5 Mbit/s, dan server memakai Wi-Fi.
  - Grant `sessions` untuk akun non-admin belum diberikan sampai task 23 selesai.

## Langkah berikutnya

1. Review task 23: selesai, APPROVE.
2. PR RAST #25: sudah dibuka. Cek "Secrets and dependency audit" baru lulus setelah #26 (lettre) di-merge dan branch #25 di-update dari `main`.
3. Dengan persetujuan pemilik:
   - merge #26 lalu #25, kemudian deploy (`deploy-build.sh`);
   - restart helper, agar kebijakan baru tertulis;
   - pasang preview.12: `install-preview.sh <archive build12> 0.1.0-preview.12 899b5e9`.
4. Pemilik menjalankan uji penerimaan task 23.
5. **Task 24:**
   - WebSocket yang putus tersambung lagi dalam 2 detik, dengan keyframe;
   - ambang W mengikuti jitter;
   - layar mengikuti ukuran jendela lewat letterbox ditambah "Fit to window".

   Sudah dicek 2026-12-10: Xvfb 21.1.22 (Ubuntu 26.04) tidak bisa mengubah ukuran di tempat. RandR hanya punya satu mode, `--newmode`/`--addmode` tidak tersimpan, dan `RRSetCrtcConfig` menolak ukuran lain. Jadi "Fit to window" mengakhiri sesi lalu memulainya lagi dengan `width`/`height` jendela (`POST /v1/sessions` sudah menerimanya, maksimal 3840 × 2160 dan ukuran lease). Tab dipulihkan oleh `RestoreOnStartup` 1. Perubahan ini cukup di paket, RAST tidak perlu diubah.
6. **Task 25:** review keamanan gate B oleh agen security-reviewer, dengan bekal §18.14.
7. **Task 26:** dokumentasi paket (`README.md`, `CHANGELOG.md`, `PROTOCOL.md`).
8. **Task 27:**
   - preview di produksi dan uji langsung (§18.12 langkah 5–8, §18.13);
   - PR untuk `feat/rast-browser` dan `test/session-netns`.

## Perintah di server

Semua perintah dijalankan sebagai `lufria`. File milik root di repo atau di `target/` akan merusak `deploy-build.sh` dan `git fetch`. Untuk build berat, jalankan satu per satu dengan `nice -n 10 ionice -c3`.

```bash
export TMPDIR=/home/lufria/.cache/rast-tmp
cd /home/lufria/rast-packages/apps/rast-browser

# Tes paket
(cd server && cargo fmt && cargo clippy --all-targets -q -- -D warnings && cargo test -q)
(cd stream && PKG_CONFIG_PATH=/home/lufria/.cache/gst-sysroot/pkgconfig cargo test -q)
scripts/build.sh /home/lufria/RAST --check      # jendela: tsc + ui-tests
python3 scripts/third-party.py --check           # setelah dependensi berubah
FILES_E2E_CHROME=/opt/google/chrome/chrome cargo test -q files_with_chrome -- --ignored --nocapture   # di server/

# Build preview
PKG_CONFIG_PATH=/home/lufria/.cache/gst-sysroot/pkgconfig \
  scripts/package.sh /home/lufria/RAST ~/.cache/rast-tmp/rast-browser-preview/build<N>
```

Langkah yang perlu persetujuan pemilik:

```bash
# Pasang preview (sebagai root)
cd / && rast backup --scope db,config --note "before rast-browser 0.1.0-preview.<N>"
/home/lufria/rast-packages/apps/rast-browser/scripts/install-preview.sh \
  ~/.cache/rast-tmp/rast-browser-preview/build<N>/rast-browser-0.1.0-linux-x86_64.tar.gz \
  0.1.0-preview.<N> <commit paket yang sudah di-push>
systemctl restart rast
curl -s http://127.0.0.1:8720/healthz; systemctl is-active rast-app-browser

# Deploy RAST setelah PR di-merge (sebagai lufria; backup database dibuat otomatis)
cd /home/lufria/RAST && git switch main && git pull && ~/rast-automation/deploy-build.sh "<catatan>"

# Kebijakan Chrome ditulis oleh helper: restart helper hanya saat tidak ada shell root yang terbuka
cat /sys/fs/cgroup/system.slice/rast-terminal.service/cgroup.procs   # harus 1 proses
systemctl restart rast-terminal
```

## Aturan kerja

- **Minta persetujuan pemilik dulu untuk:**
  - merge PR, deploy, restart helper, memasang preview;
  - perubahan firewall, instalasi paket `-dev`;
  - menghapus apa pun, termasuk folder uji di `~/.cache/rast-tmp`.

  Pertanyaan persetujuan ditulis di paragraf terakhir dan menyebut setiap tindakan beserta targetnya.
- **Di server**, ikuti `/home/lufria/CLAUDE.md` (berkas sistem yang tidak boleh diubah).
- **Keamanan:**
  - jangan pernah memakai `--no-sandbox`;
  - jangan ubah file AppArmor di `/etc`; eksperimen dijalankan di mount namespace privat;
  - log tidak boleh memuat URL, nama atau path file, isi clipboard, SDP/ICE, atau kredensial;
  - token tidak boleh muncul di argv;
  - pemeriksaan keamanan tidak boleh dilemahkan.
- **Alur per task:** rencana → kode dan tes → APPROVE dari security-reviewer → dokumentasi → commit dan push → build preview → minta izin pasang → pemilik menguji.
- **Agen:** jalankan satu per satu, tanpa worktree (ukuran `target/` dan kuota `/tmp`).
- **Balasan ke pemilik:** bahasa Indonesia, dengan kalimat positif (sebutkan apa yang dibangun atau ditawarkan).

## Bekerja dari perangkat lain

- **Kode dan tes unit** bisa dikerjakan di mana saja:
  - Rust mengikuti `rust-toolchain.toml`;
  - Node dibutuhkan untuk jendela;
  - checkout RAST dibutuhkan untuk `scripts/build.sh <RAST>`;
  - crate stream butuh pustaka dev GStreamer.
- **Deploy, pemasangan preview, dan uji langsung** hanya bisa dilakukan di server ini, lewat SSH.
- **Sebelum melanjutkan,** cek `git log` di kedua repo: sesi lain bisa saja bekerja di checkout yang sama.
