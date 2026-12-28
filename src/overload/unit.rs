//! `rast-overload.service`: a transient unit that the root helper starts from
//! a fixed script. It is gone after a reboot and when protection is off;
//! nothing is written to `/etc`.

use base64::{engine::general_purpose::STANDARD, Engine};

use super::types::{HANDOVER_FILE, ORDERS_FILE, RUN_DIR, STATE_FILE, UNIT};
use crate::security::firewall::sh_quote;

/// What the start script answers in its last line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The guard runs with the orders.
    Runs,
    /// This server has no cgroup v2 with memory, or no systemd.
    Unsupported,
}

/// The unit's settings. It may read the server's processes, write cgroup
/// files and its own folder, and signal; it has no network, no devices and
/// no other files. It gets no share of its own of the processor or the disk:
/// that would switch those controllers on for the whole server.
const PROPERTIES: &[&str] = &[
    "Description=RAST overload protection",
    "Restart=always",
    "RestartSec=1s",
    "TimeoutStopSec=10s",
    "StartLimitIntervalSec=0",
    "LimitMEMLOCK=infinity",
    "LimitCORE=0",
    "OOMScoreAdjust=-1000",
    "Nice=-10",
    "TasksMax=8",
    "UMask=0027",
    "NoNewPrivileges=yes",
    "CapabilityBoundingSet=CAP_KILL CAP_SYS_NICE",
    "ProtectSystem=strict",
    "ReadWritePaths=/run/rast-overload",
    "ProtectHome=yes",
    "PrivateTmp=yes",
    "PrivateDevices=yes",
    "PrivateNetwork=yes",
    "IPAddressDeny=any",
    "RestrictAddressFamilies=AF_UNIX",
    "ProtectKernelTunables=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectClock=yes",
    "ProtectHostname=yes",
    "RestrictNamespaces=yes",
    "RestrictRealtime=yes",
    "RestrictSUIDSGID=yes",
    "LockPersonality=yes",
    "MemoryDenyWriteExecute=yes",
    "SystemCallArchitectures=native",
    "SystemCallFilter=@system-service",
    "SystemCallErrorNumber=EPERM",
];

/// The drop-in for a terminal helper whose unit is from before.
const OOM_FILE: &str = "50-rast-oom.conf";

/// Writes the orders, and starts the guard unless this build of it runs
/// already. An older one hands its limits over.
pub fn start_script(binary: &str, build: &str, gid: u32, orders: &[u8]) -> String {
    let properties: String = PROPERTIES
        .iter()
        .map(|property| format!(" -p {}", sh_quote(property)))
        .collect();
    let (binary, build) = (sh_quote(binary), sh_quote(build));
    let orders = STANDARD.encode(orders);
    format!(
        r#"export LC_ALL=C
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
D={RUN_DIR}
U={UNIT}.service
if ! grep -qw memory /sys/fs/cgroup/cgroup.controllers 2>/dev/null || ! [ -d /run/systemd/system ] || ! command -v systemd-run >/dev/null; then
  echo unsupported
  exit 0
fi
# The kernel ends one program: everybody else's terminal stays open. Units
# written since say so themselves.
T=rast-terminal.service
if systemctl show -p LoadState -p OOMPolicy "$T" 2>/dev/null | sort | tr '\n' ' ' | grep -q '^LoadState=loaded OOMPolicy=stop '; then
  (umask 022; mkdir -p "/run/systemd/system/$T.d" && printf '[Service]\nOOMPolicy=continue\n' >"/run/systemd/system/$T.d/{OOM_FILE}") && systemctl daemon-reload
fi
umask 027
mkdir -p "$D" && chown root:{gid} "$D" && chmod 2750 "$D" || exit 1
printf %s '{orders}' | base64 -d >"$D/{ORDERS_FILE}.new" && mv -f "$D/{ORDERS_FILE}.new" "$D/{ORDERS_FILE}" || exit 1
now=$(systemctl show --value -p ActiveState "$U" 2>/dev/null)
# One that wrote nothing for minutes hangs: it is replaced.
alive=$(find "$D/{STATE_FILE}" -mmin -4 2>/dev/null)
if [ "$now" = active ] && [ -n "$alive" ] && [ "$(cat "$D/build" 2>/dev/null)" = {build} ]; then
  systemctl kill -s HUP "$U" && echo runs && exit 0
fi
if [ "$now" != inactive ]; then
  : >"$D/{HANDOVER_FILE}"
  systemctl stop "$U" 2>/dev/null
fi
systemctl reset-failed "$U" 2>/dev/null
systemd-run --quiet --collect --unit={UNIT} --service-type=exec{properties} -- {binary} overload guard || exit 1
printf %s {build} >"$D/build"
echo runs
"#
    )
}

/// Ends the guard; it lifts every limit first.
pub fn stop_script() -> String {
    format!(
        "PATH=/usr/sbin:/usr/bin:/sbin:/bin\n\
         rm -f {RUN_DIR}/{HANDOVER_FILE}\n\
         systemctl stop {UNIT}.service 2>/dev/null\n\
         rm -rf {RUN_DIR}\n\
         echo stopped\n"
    )
}

/// Reads the start script's output.
pub fn answer(output: &str) -> Option<Answer> {
    match output.trim().lines().last()? {
        "runs" => Some(Answer::Runs),
        "unsupported" => Some(Answer::Unsupported),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scripts_are_whole_and_quote_what_they_get() {
        let orders = br#"{"never":["it's $(id) `id`.service"]}"#;
        let script = start_script("/usr/local/bin/rast", "0.1 (it's)", 991, orders);
        assert!(!script.contains("$(id)"), "orders travel as base64");
        assert!(script.contains("chown root:991"));
        for script in [script, stop_script()] {
            let checked = std::process::Command::new("sh")
                .args(["-n", "-c", &script])
                .output()
                .unwrap();
            assert!(checked.status.success(), "{checked:?}\n{script}");
        }
        assert_eq!(answer("x\nruns\n"), Some(Answer::Runs));
        assert_eq!(answer("unsupported"), Some(Answer::Unsupported));
        assert_eq!(answer(""), None);
        assert_eq!(answer("failed"), None);
    }
}
