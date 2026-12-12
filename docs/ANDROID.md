# Android Emulator

**Android Emulator** is an App Center package (`android-emulator`, app id
`android`): an Android phone in a RAST window, one per administrator. What the
package does, with VS Code and RAST AI, is in
[apps/android-emulator](https://github.com/Enricko/rast-packages/tree/main/apps/android-emulator).

It runs the way [VS Code](VSCODE.md#how-it-works) does (`src/codeserver/program.rs`
holds what differs): RAST's Docker worker starts the package's program in a
container with the person's home folder, no capabilities and a read-only
system, and RAST serves its Unix socket to that person only. The differences:

- **Administrators only.** No grant opens it to other accounts.
- The container gets `/dev/kvm` and its group, and no other device. A server
  without KVM says so in the window.
- 5 GB of memory, 6 CPUs, at most 2 phones on at once.
- Google's emulator is downloaded by the person, from Google, once they
  accepted Google's licence in the window; RAST ships nothing of it.

VS Code's containers have `ANDROID_HOME`, `ADB_SERVER_SOCKET` and `adb` on
`PATH`, so `adb`, Gradle and Flutter find the person's phone through a socket
file in their home folder.

The phone turns off 30 minutes after its last window closed, also while VS
Code's *Keep running* is on.

## API

Administrators only.

| Method | Path | What |
| --- | --- | --- |
| GET | `/api/android/status` | `{installed, version}` |
| POST | `/api/android/start` | `{state:"running", version, url, home}`, or `{state:"preparing", message}` (try again). Audited as `android.start` |
| POST | `/api/android/stop` | turn the caller's phone off → `{}` |
| any | `/api/android/phone/…` | the caller's phone program, WebSockets included |
