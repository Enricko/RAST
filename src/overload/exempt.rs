//! Programs a limit would harm more than help: the server's own base, the
//! ways in, and RAST.

/// RAST. `rast-terminal.service` is not here: administrators' shells and
/// RAST AI's commands run in it.
const RAST: &[&str] = &[
    "rast.service",
    "rast-worker.service",
    "rast-domains.service",
    "rast-overload.service",
    "rast-gpu-metrics.service",
];

/// The ways in, and what other programs run on.
const NEEDED: &[&str] = &[
    "ssh.service",
    "sshd.service",
    "dropbear.service",
    "tailscaled.service",
    "cloudflared.service",
    "NetworkManager.service",
    "ModemManager.service",
    "wpa_supplicant.service",
    "networkd-dispatcher.service",
    "networking.service",
    "connman.service",
    "ufw.service",
    "firewalld.service",
    "nftables.service",
    "docker.service",
    "containerd.service",
    "podman.service",
    "libvirtd.service",
    "multipathd.service",
    "iscsid.service",
];

/// Beginnings of names like that.
const NEEDED_FAMILIES: &[&str] = &["ssh@", "sshd@", "cloudflared-", "wg-quick@", "openvpn"];

/// The server's own housekeeping.
const HOUSEKEEPING: &[&str] = &[
    "init.scope",
    "dbus.service",
    "dbus-broker.service",
    "polkit.service",
    "udisks2.service",
    "zfs-zed.service",
    "chrony.service",
    "chronyd.service",
    "ntpd.service",
    "rsyslog.service",
    "cron.service",
    "crond.service",
    "snapd.service",
    "packagekit.service",
    "unattended-upgrades.service",
    "thermald.service",
    "irqbalance.service",
];

const HOUSEKEEPING_FAMILIES: &[&str] = &[
    "systemd-",
    "getty@",
    "serial-getty@",
    "netplan-",
    "lvm2-",
    "apt-daily",
    "fwupd",
];

/// Databases, by the names of their processes (15 letters at most): other
/// programs wait for them.
const DATABASES: &[&str] = &[
    "mysqld",
    "mariadbd",
    "postgres",
    "mongod",
    "redis-server",
    "valkey-server",
    "clickhouse-serv",
    "influxd",
    "etcd",
    "sqlservr",
    "cockroach",
    "beam.smp",
];

/// Virtual machines, by the beginnings of theirs.
const MACHINES: &[&str] = &[
    "qemu-system",
    "qemu-kvm",
    "firecracker",
    "cloud-hyperviso",
    "VBoxHeadless",
    "vmware-vmx",
];

/// Whether a process belongs to a database: it is neither paused nor slowed.
pub fn database(name: &str) -> bool {
    DATABASES.contains(&name)
}

/// Whether ending it may cost data: the kernel is never told to.
pub fn keeps_data(name: &str) -> bool {
    database(name) || MACHINES.iter().any(|machine| name.starts_with(machine))
}

fn named(path: &str, names: &[&str], families: &[&str]) -> bool {
    path.split('/').any(|name| {
        names.contains(&name)
            || (name.ends_with(".service") && families.iter().any(|f| name.starts_with(f)))
    })
}

/// Whether the program at `path` is never limited, whatever anyone chose.
pub fn always(path: &str) -> bool {
    named(path, RAST, &[]) || named(path, NEEDED, NEEDED_FAMILIES) || base(path)
}

/// Work nobody waits for: that it waits itself is no reason to slow another
/// program down.
pub fn housekeeping(path: &str) -> bool {
    named(path, HOUSEKEEPING, HOUSEKEEPING_FAMILIES)
}

/// The part of the housekeeping that must not be limited either. Jobs that
/// cron or a package update started can be.
fn base(path: &str) -> bool {
    housekeeping(path)
        && !named(
            path,
            &[
                "cron.service",
                "crond.service",
                "snapd.service",
                "packagekit.service",
                "unattended-upgrades.service",
            ],
            &["apt-daily", "fwupd"],
        )
}

#[cfg(test)]
mod tests {
    use super::{always, housekeeping};

    #[test]
    fn the_base_and_the_ways_in_are_left_alone() {
        for path in [
            "init.scope",
            "system.slice/rast.service",
            "system.slice/ssh.service",
            "system.slice/system-getty.slice/getty@tty1.service",
            "system.slice/systemd-journald.service",
            "system.slice/docker.service",
            "system.slice/cloudflared.service",
        ] {
            assert!(always(path), "{path}");
        }
        for path in [
            "system.slice/nginx.service",
            "system.slice/rast-terminal.service",
            "system.slice/rast-app-agent.service",
            "system.slice/docker-0123.scope",
            "user.slice/user-1000.slice/session-3.scope",
            "user.slice/user-1000.slice/user@1000.service",
            "system.slice/dockerish.service",
            "system.slice/systemd-something.scope",
            "system.slice/cron.service",
            "system.slice/apt-daily-upgrade.service",
        ] {
            assert!(!always(path), "{path}");
        }
        assert!(housekeeping("system.slice/systemd-journald.service"));
        assert!(housekeeping("system.slice/cron.service"));
        assert!(!housekeeping("system.slice/rast.service"));
        assert!(!housekeeping("system.slice/mysql.service"));
    }
}
