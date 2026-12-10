# Handoff RAST Browser: lanjut dari `main`

Diperbarui 2026-12-10. Semua pekerjaan fase 4 sampai task 23 sudah ada di `main` kedua repo. Dokumen ini cukup untuk melanjutkan dari clone baru di perangkat mana pun, tanpa riwayat percakapan sebelumnya.

Rencana lengkapnya ada di [BROWSER-DESIGN.md](BROWSER-DESIGN.md) §18:

- daftar task: §18.11
- rollout: §18.12
- uji langsung: §18.13
- catatan untuk reviewer keamanan: §18.14

## Mulai di perangkat baru

1. **Clone kedua repo berdampingan.** Skrip paket menerima path checkout RAST sebagai argumen.

   ```bash
   git clone https://github.com/Enricko/RAST.git
   git clone https://github.com/Enricko/rast-packages.git
   gh auth login        # untuk PR dan CI
   ```

2. **Siapkan toolchain.**
   - Rust mengikuti `rust-toolchain.toml` (1.99.1); rustup memasangnya sendiri.
   - Node 22 untuk frontend RAST dan jendela paket.
   - Paket sistem yang dibutuhkan sama dengan yang dipasang CI di Ubuntu 24.04. Lihat `.github/workflows/rast-browser.yml` di rast-packages dan `.github/workflows/ci.yml` di RAST.

3. **Jalankan tes paket.**

   ```bash
   cd rast-packages/apps/rast-browser
   cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
   scripts/build.sh ../../../RAST --check      # jendela: tsc + ui-tests (path ke checkout RAST)
   python3 scripts/third-party.py --check       # setelah dependensi berubah
   ```

   Uji Chrome sungguhan untuk download dan pemilih file dijalankan manual, dan butuh Google Chrome:

   ```bash
   cd server && FILES_E2E_CHROME=/opt/google/chrome/chrome cargo test files_with_chrome -- --ignored --nocapture
   ```

4. **Kalimat pembuka untuk Claude di perangkat baru:**

   > Baca `docs/BROWSER-HANDOFF.md` dan `docs/BROWSER-DESIGN.md` §18 di RAST, lalu lanjutkan RAST Browser dari langkah berikutnya di handoff. Balas dalam bahasa Indonesia dengan kalimat positif.

5. **Deploy, pemasangan preview, dan uji langsung** hanya bisa dilakukan di server produksi (ROG, Ubuntu 26.04), lewat SSH. Di server ada `/home/lufria/CLAUDE.md` berisi berkas sistem yang tidak boleh diubah; ikuti isinya.

## Apa yang sudah di `main`

| Repo | PR | Isi |
| --- | --- | --- |
| RAST | #19–#24 | Peluncur sesi browser (host API 13), pasta, unit stream, kebijakan Chrome (DevTools, clipboard) |
| RAST | #25 | `AllowFileSelectionDialogs: false` (paket menangkap semua pemilih file) dan dokumen ini |
| RAST | #26 | lettre 0.11.26 untuk lima advisory 2026-12-09 (injeksi perintah SMTP dan header) |
| RAST | #27 | `scripts/test-session-netns.sh`: pemeriksaan khusus root untuk sesi yang berjalan (task 6) |
| rast-packages | #7 | Paket `apps/rast-browser` 0.1.0 (task 15–23), workflow, entri katalog yang belum terbit |

Branch `feat/rast-browser` tetap ada di GitHub untuk menyimpan riwayat commit per task, karena PR #7 di-merge dengan squash. Pekerjaan baru dimulai dari branch baru di atas `main`.

Merge ke `main` tidak menerbitkan apa pun. Workflow paket hanya membuat release dari tag `rast-browser-v*`, dan katalog hanya mencantumkan versi yang sudah dirilis.

## Status task

| Task | Status |
| --- | --- |
| 15–19: scaffold, server, stream W, jendela, uji pertama | selesai |
| 20: WebRTC (R) | selesai |
| 21: suara | selesai |
| 22: clipboard dua arah | selesai, terpasang di produksi (preview.11) |
| 23: download dan upload | selesai, review keamanan APPROVE; menunggu pemasangan dan uji penerimaan |
| 24: sambung ulang, ambang W, ukuran layar | selesai di rast-packages PR #8, review keamanan APPROVE, CI lulus; menunggu merge, preview, dan uji penerimaan |
| 25: review keamanan gate B | APPROVE (2026-12-11), tanpa temuan high/medium; dua temuan low sudah diperbaiki di PR #8 |
| 26: dokumentasi paket | selesai di PR #8 (`README.md`, `PROTOCOL.md`, `CHANGELOG.md`) |
| 27: preview di produksi, uji langsung, rilis | belum |

### Task 23

- **Download:** Chrome menangani download sendiri (`Browser.setDownloadBehavior` `default`), sehingga `DownloadRestrictions` dan Safe Browsing berlaku.
  - File yang selesai hanya diambil bila `filePath` berada tepat di folder unduhan sesi. File itu lalu dipindah ke Home → Downloads (maksimal 4 GiB) dan dicatat di activity log.
  - Jendela menampilkan baris progres dengan tombol Stop dan "Show in File Station".
- **Upload:** pemilih file di halaman, termasuk di iframe situs lain, membuka dialog "This device" / "RAST files".
  - Batasnya 100 file dan 2 GiB per pemilihan, serta 4 GiB per sesi.
  - Upload hanya diterima dari jendela yang sedang menampilkan halaman.
- **Dialog halaman** (`alert`, `confirm`, `prompt`) tetap memakai dialog Chrome di gambar halaman.
- **Protokol:** `apps/rast-browser/PROTOCOL.md`, bagian "Downloads" dan "File choosers".
- **Saran review yang belum dikerjakan, tidak memblokir:** satu konstanta bersama untuk `/run/session/downloads` (`DownloadDirectory` di `src/sessions/chrome.rs` dan `downloadsInBrowser` di `src/sessions/service.rs`).

## Produksi saat handoff ini ditulis

- **RAST:** `82c620f` (#24). `main` sudah berisi #25, #26 dan #27, tetapi **belum di-deploy**.
- **Paket:** `rast-browser 0.1.0-preview.11`.
- **Masalah yang ditunda pemilik:**
  - Lag lewat R: saat ada packet loss, AIMD menurunkan bitrate sampai 0,5 Mbit/s, dan server memakai Wi-Fi.
  - Grant `sessions` untuk akun non-admin belum diberikan.

## Langkah berikutnya

1. **Di server, dengan persetujuan pemilik:**
   - deploy `main`;
   - restart helper, agar kebijakan `AllowFileSelectionDialogs` tertulis;
   - build dan pasang `0.1.0-preview.12` dari commit `main` rast-packages.

   Perintahnya ada di bagian "Perintah di server".
2. **Uji penerimaan task 23 oleh pemilik:**
   - download PDF dan file 200 MB;
   - lampiran Gmail dari perangkat dan dari RAST files.
3. **Task 24 (sudah dibangun 2026-12-11, branch `feat/rast-browser-task24`):**
   - WebSocket yang putus dibuka lagi seketika (lalu 0,25 s, berlipat sampai 8 s); socket yang diam di-ping setelah 1 s dan diputus setelah 3 s. Server mengirim keyframe ke jendela yang attach.
   - R diawasi lewat ping di kanal `input` setiap 0,5 s; bila pong berhenti 2 s, W mengambil alih dengan keyframe.
   - Ambang W mengikuti jitter ack (estimasi RFC 3550): 4× dan 8× jitter, 25–150 ms dan 60–300 ms.
   - Letterbox tetap; tombol "Fit to window" muncul bila selisih ≥ 16 px. Setelah konfirmasi, server menghentikan sesi lalu memulainya lagi dengan ukuran jendela (paling sering sekali per 5 s per akun, hanya dari viewer); jendela lain ikut (`ended` `resized`).
   - Bug lama ikut diperbaiki: "Start the browser" setelah sesi berakhir kini bekerja di socket yang sama.
   - Uji penerimaan di server: putuskan Tunnel atau jaringan Mac sebentar, halaman tampil lagi ≤ 2 s; ubah ukuran jendela lalu "Fit to window", tab kembali.

   Sudah dicek 2026-12-10: Xvfb 21.1.22 (Ubuntu 26.04) tidak bisa mengubah ukuran di tempat. RandR hanya punya satu mode, `--newmode`/`--addmode` tidak tersimpan, dan `RRSetCrtcConfig` menolak ukuran lain. Jadi "Fit to window" mengakhiri sesi lalu memulainya lagi dengan `width`/`height` jendela (`POST /v1/sessions` sudah menerimanya, maksimal 3840 × 2160 dan ukuran lease). Tab dipulihkan oleh `RestoreOnStartup` 1. Perubahan ini cukup di paket, RAST tidak perlu diubah.
4. **Task 25 (selesai):** gate B APPROVE. `install-preview.sh` kini membongkar paket sebagai pengguna `rast`, dan rilis manual workflow hanya dari `main`.
5. **Task 26 (selesai):** `README.md`, `PROTOCOL.md`, dan `CHANGELOG.md` paket diperbarui.
6. **Task 27:**
   - preview di produksi dan uji langsung (§18.12 langkah 5–8, §18.13);
   - tag `rast-browser-v0.1.0` dan terbitkan di katalog, hanya dengan persetujuan pemilik.

## Perintah di server

Semua perintah dijalankan sebagai `lufria`. File milik root di repo, di `target/`, atau di `.git` akan merusak `deploy-build.sh` dan `git fetch`. Untuk build berat, jalankan satu per satu dengan `nice -n 10 ionice -c3`.

```bash
export TMPDIR=/home/lufria/.cache/rast-tmp
cd /home/lufria/rast-packages/apps/rast-browser
(cd stream && PKG_CONFIG_PATH=/home/lufria/.cache/gst-sysroot/pkgconfig cargo test -q)
scripts/build.sh /home/lufria/RAST --check

# Build preview
PKG_CONFIG_PATH=/home/lufria/.cache/gst-sysroot/pkgconfig \
  scripts/package.sh /home/lufria/RAST ~/.cache/rast-tmp/rast-browser-preview/build<N>
```

Langkah yang perlu persetujuan pemilik:

```bash
# Deploy RAST (sebagai lufria; backup database dibuat otomatis)
cd /home/lufria/RAST && git switch main && git pull && ~/rast-automation/deploy-build.sh "<catatan>"

# Kebijakan Chrome ditulis oleh helper; deploy-build tidak me-restart helper.
# Restart hanya saat tidak ada shell root yang terbuka:
cat /sys/fs/cgroup/system.slice/rast-terminal.service/cgroup.procs   # harus 1 proses
sudo systemctl restart rast-terminal

# Pasang preview (sebagai root)
cd / && rast backup --scope db,config --note "before rast-browser 0.1.0-preview.<N>"
/home/lufria/rast-packages/apps/rast-browser/scripts/install-preview.sh \
  ~/.cache/rast-tmp/rast-browser-preview/build<N>/rast-browser-0.1.0-linux-x86_64.tar.gz \
  0.1.0-preview.<N> <commit rast-packages yang sudah di-push>
systemctl restart rast
curl -s http://127.0.0.1:8720/healthz; systemctl is-active rast-app-browser
```

## Aturan kerja

- **Minta persetujuan pemilik dulu untuk:**
  - merge PR, deploy, restart helper, memasang preview;
  - tag, rilis, atau penerbitan katalog;
  - perubahan firewall, instalasi paket `-dev`;
  - menghapus apa pun, termasuk folder uji.

  Pertanyaan persetujuan ditulis di paragraf terakhir dan menyebut setiap tindakan beserta targetnya.
- **Keamanan:**
  - jangan pernah memakai `--no-sandbox`;
  - jangan ubah file AppArmor di `/etc`; eksperimen dijalankan di mount namespace privat (tmpfs di atas `/etc/opt` saja);
  - log tidak boleh memuat URL, nama atau path file, isi clipboard, SDP/ICE, atau kredensial;
  - token tidak boleh muncul di argv;
  - pemeriksaan keamanan tidak boleh dilemahkan.
- **Alur per task:** rencana → kode dan tes → APPROVE dari security-reviewer → dokumentasi → commit dan push → build preview → minta izin pasang → pemilik menguji.
- **Agen:** jalankan satu per satu, tanpa worktree (ukuran `target/` dan kuota `/tmp`).
- **PR:** merge dengan squash setelah CI lulus. Kalau `gh pr update-branch` tidak berlaku, merge `origin/main` ke branch secara lokal. Kalau `gh pr edit` gagal, pakai `gh api` PATCH.
- **Balasan ke pemilik:** bahasa Indonesia, dengan kalimat positif (sebutkan apa yang dibangun atau ditawarkan).
- **Sebelum melanjutkan,** cek `git log` dan status produksi: sesi lain bisa saja bekerja di checkout yang sama di server.

## Catatan teknis (Chrome 158)

- **Pemilih file:** `Page.fileChooserOpened` hanya muncul bila `Page.enable` dan `Page.setInterceptFileChooserDialog` aktif di session tersebut.
  - Iframe situs lain butuh `Target.setAutoAttach` dengan filter `[{type: "iframe"}, {exclude: true}]`, lalu langkah yang sama di session iframe itu.
  - Intersepsi tetap jalan dengan `AllowFileSelectionDialogs: false` dan setelah navigasi lintas situs.
- **Download:** `allow` dan `allowAndName` melewati `DownloadRestrictions` dan Safe Browsing. Dengan `default`, event `completed` membawa `filePath`, dan download yang diblokir berakhir `canceled`.
- **Kebijakan Chrome** ditulis oleh helper (`src/terminal/sessions.rs`), jadi setiap perubahan kebijakan butuh restart `rast-terminal`.
