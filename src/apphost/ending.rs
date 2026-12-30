//! Whether systemd is about to stop or restart RAST.
//!
//! What is bound to `rast.service` (the apps' units, the GPU metrics) stops
//! first, and only then does RAST get its SIGTERM. One slow unit among them
//! left RAST a second or two in which its apps were gone for no reason it
//! knew: it started them again, and then waited for them while it stopped.

use std::time::Duration;

/// Asked only when an app's unit is gone, so it may take a moment.
const LIMIT: Duration = Duration::from_secs(2);

/// Whether a job waits for the unit RAST runs in. `false` when RAST runs in
/// none, or systemd does not say.
pub(super) async fn soon() -> bool {
    let Ok(cgroup) = tokio::fs::read_to_string("/proc/self/cgroup").await else {
        return false;
    };
    let Some(unit) = unit_of(&cgroup) else {
        return false;
    };
    let asked = tokio::process::Command::new("systemctl")
        .args(["show", "--property=Job", "--value", "--", unit])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(LIMIT, asked).await {
        Ok(Ok(said)) => said.status.success() && is_job(&String::from_utf8_lossy(&said.stdout)),
        _ => false,
    }
}

/// The service of `0::/system.slice/rast.service`.
fn unit_of(cgroup: &str) -> Option<&str> {
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    path.split('/').find(|part| {
        part.ends_with(".service")
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_@".contains(&b))
    })
}

/// systemd numbers its jobs from 1; none is an empty line or 0.
fn is_job(said: &str) -> bool {
    said.trim().parse::<u32>().is_ok_and(|job| job > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_the_one_rast_runs_in() {
        assert_eq!(
            unit_of("0::/system.slice/rast.service\n"),
            Some("rast.service")
        );
        assert_eq!(
            unit_of("0::/system.slice/rast.service/part\n"),
            Some("rast.service")
        );
        assert_eq!(
            unit_of("0::/user.slice/user-0.slice/session-3.scope\n"),
            None
        );
        assert_eq!(unit_of("12:cpu:/x.service\n"), None);
        assert_eq!(unit_of(""), None);
    }

    #[test]
    fn only_a_number_is_a_job() {
        assert!(is_job("84512\n"));
        for none in ["", "\n", "0\n", "[not set]\n"] {
            assert!(!is_job(none), "{none:?}");
        }
    }
}
