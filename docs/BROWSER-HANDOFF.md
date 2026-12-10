# Handoff RAST Browser — Task 23

Status: **WIP, belum lulus review independen**. Dua branch ini berpasangan:

| Repo | Branch / commit |
| --- | --- |
| RAST | [`fix/session-file-dialogs`](https://github.com/Enricko/RAST/tree/fix/session-file-dialogs); kebijakan Chrome dan dokumen ini |
| rast-packages | [`feat/rast-browser`](https://github.com/Enricko/rast-packages/tree/feat/rast-browser), commit [`bd29457041f1`](https://github.com/Enricko/rast-packages/commit/bd29457041f169d924209121f3face10106aad68) |

Rencana: [BROWSER-DESIGN.md](BROWSER-DESIGN.md), §18.11–18.13.

## Progres

- Task 22 (clipboard teks dua arah) sudah di-commit: RAST `82c620f` (PR #24) dan paket `6d48eeb`. `0.1.0-preview.11` adalah pemasangan terakhir yang tercatat; status produksi tidak diperiksa ulang di handoff ini.
- Task 23: unduhan masuk ke **Home → Downloads**, dengan progres dan akses via File Station. Upload dapat berasal dari **This device** atau **RAST files**. RAST mematikan pemilih file bawaan Chrome (`AllowFileSelectionDialogs: false`); paket tetap menangani pemilih file.
- Pengujian sebelumnya: 115 tes server, 79 tes stream, dan 16 tes kebijakan RAST lulus. Smoke test dengan Chrome 158 lulus untuk intersepsi pemilih file, upload, dan download. Tes tersebut tidak dijalankan ulang saat commit ini.
- Hasil review keamanan independen dan uji penerimaan manual belum tercatat. Build `0.1.0-preview.12` belum terkonfirmasi, dan belum ada pemasangan yang tercatat.

## Lanjut dari sini

1. Review kedua diff, selesaikan temuan, dan jalankan ulang tes yang terdampak. Uji penerimaan Task 23 mencakup unduhan PDF dan file 200 MB serta lampiran Gmail dari perangkat dan RAST files.
2. Setelah review lulus, buka PR kebijakan, build `0.1.0-preview.12` dan minta persetujuan sebelum merge, deploy, atau pemasangan.
3. Task 24: pemulihan koneksi dan perilaku resize/Fit to window.
4. Task 25–27: review keamanan paket (Gate B), dokumentasi paket, lalu preview dan uji langsung sesuai rencana.
