//! What an install is judged by afterwards: the success check per package
//! manager and the fallback marker of a refusal that NVIDIA's own download
//! can answer (`docs/BROWSER-DESIGN.md` §17.18.6).

use crate::hardware::distro::Manager;

use super::{
    scripts::{FALLBACK_MARKER, PLAN_OK},
    Install,
};

/// The helper `run` command that tells whether `install` is there: dpkg's
/// status for apt, `rpm -q` (NVIDIA: `<package>-<version>`) for dnf and
/// zypper, `pacman -Q` for pacman. `None` for an install that fails
/// [`Install::is_valid`]. The command runs through the root helper, not
/// systemd-run, so its quoting is the shell's alone.
pub fn check_command(install: &Install) -> Option<String> {
    if !install.is_valid() {
        return None;
    }
    let package = &install.package;
    Some(match install.manager {
        Manager::Apt => {
            format!("dpkg-query -W -f='${{db:Status-Abbrev}}' {package} 2>/dev/null")
        }
        Manager::Dnf | Manager::Zypper => match &install.version {
            Some(version) => format!("rpm -q {package}-{version} 2>/dev/null"),
            None => format!("rpm -q {package} 2>/dev/null"),
        },
        Manager::Pacman => format!("pacman -Q {package} 2>/dev/null"),
    })
}

/// Whether the check's answer says the package is installed: apt prints
/// `ii`, the others succeed.
pub fn is_installed(manager: Manager, exit_code: Option<i32>, stdout: &str) -> bool {
    match manager {
        Manager::Apt => stdout.trim() == "ii",
        Manager::Dnf | Manager::Zypper | Manager::Pacman => exit_code == Some(0),
    }
}

/// The reason in the `RAST: nvidia-download <nonce> <reason>` line of the
/// unit's journal, when the install script asked for NVIDIA's download. The
/// job (§17.18.5) goes on with the download when this answers `Some`.
pub fn fallback_reason(journal: &str, nonce: &str) -> Option<String> {
    let prefix = format!("{FALLBACK_MARKER} {nonce} ");
    journal
        .lines()
        .rev()
        .filter_map(|line| line.trim().strip_prefix(&prefix))
        .map(|reason| reason.trim().to_string())
        .find(|reason| !reason.is_empty())
}

/// Whether a plan-only script's output says its guard passed.
pub fn plan_passed(output: &str) -> bool {
    output.lines().any(|line| line.trim() == PLAN_OK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::distro::Flavor;

    #[test]
    fn success_checks_per_manager() {
        let apt = Install::new(
            Manager::Apt,
            Flavor::Ubuntu,
            "gstreamer1.0-plugins-bad",
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            check_command(&apt).unwrap(),
            "dpkg-query -W -f='${db:Status-Abbrev}' gstreamer1.0-plugins-bad 2>/dev/null"
        );
        assert!(is_installed(Manager::Apt, Some(0), "ii "));
        assert!(!is_installed(Manager::Apt, Some(1), "un "));
        assert!(!is_installed(Manager::Apt, Some(0), ""));

        let dnf = Install::new(
            Manager::Dnf,
            Flavor::Fedora,
            "gstreamer1-plugin-openh264",
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            check_command(&dnf).unwrap(),
            "rpm -q gstreamer1-plugin-openh264 2>/dev/null"
        );
        let nv = Install::new(
            Manager::Dnf,
            Flavor::Fedora,
            "xorg-x11-drv-nvidia-cuda-libs",
            Some("620.73.04"),
            Some("/usr/lib64/libnvidia-ml.so.620.73.04"),
            true,
        )
        .unwrap();
        assert_eq!(
            check_command(&nv).unwrap(),
            "rpm -q xorg-x11-drv-nvidia-cuda-libs-620.73.04 2>/dev/null"
        );
        let suse = Install::new(
            Manager::Zypper,
            Flavor::Opensuse,
            "nvidia-video-G07",
            Some("595.112.07"),
            Some("/usr/lib64/libcuda.so.595.112.07"),
            true,
        )
        .unwrap();
        assert_eq!(
            check_command(&suse).unwrap(),
            "rpm -q nvidia-video-G07-595.112.07 2>/dev/null"
        );
        let arch = Install::new(
            Manager::Pacman,
            Flavor::Arch,
            "gst-plugin-va",
            None,
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            check_command(&arch).unwrap(),
            "pacman -Q gst-plugin-va 2>/dev/null"
        );
        for manager in [Manager::Dnf, Manager::Zypper, Manager::Pacman] {
            assert!(is_installed(manager, Some(0), ""));
            assert!(!is_installed(manager, Some(1), "ii"));
            assert!(!is_installed(manager, None, "ii"));
        }
        // A forged install has no check.
        let mut forged = apt.clone();
        forged.package = "bash;id".into();
        assert_eq!(check_command(&forged), None);
    }

    #[test]
    fn the_fallback_marker_names_its_reason() {
        let nonce = "0123456789abcdef";
        let journal = "Reading package lists...\n\
            RAST: nvidia-download 0123456789abcdef apt has no libnvidia-encode-595 at 595.112.07, the version of the loaded driver\n";
        assert_eq!(
            fallback_reason(journal, nonce).as_deref(),
            Some("apt has no libnvidia-encode-595 at 595.112.07, the version of the loaded driver")
        );
        // Another claim's nonce, a line that only mentions the marker, an
        // empty reason and ordinary errors answer nothing.
        assert_eq!(fallback_reason(journal, "fedcba9876543210"), None);
        assert_eq!(
            fallback_reason("see RAST: nvidia-download 0123456789abcdef x", nonce),
            None
        );
        assert_eq!(
            fallback_reason("RAST: nvidia-download 0123456789abcdef \n", nonce),
            None
        );
        assert_eq!(
            fallback_reason("E: Unable to locate package x\n", nonce),
            None
        );
        // The last marker line wins.
        let two = "RAST: nvidia-download 0123456789abcdef first\nRAST: nvidia-download 0123456789abcdef second\n";
        assert_eq!(fallback_reason(two, nonce).as_deref(), Some("second"));
    }

    #[test]
    fn a_plan_only_run_reports_its_guard() {
        assert!(plan_passed("Reading package lists...\nRAST: plan ok\n"));
        assert!(!plan_passed(
            "E: apt would remove installed packages; nothing was installed\n"
        ));
        assert!(!plan_passed("echo RAST: plan ok"));
    }
}
