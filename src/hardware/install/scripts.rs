//! The root script of an install, per package manager
//! (`docs/BROWSER-DESIGN.md` §17.18.6).
//!
//! Every script follows the same rules: it is built from validated tokens
//! only (names from the tables, a version equal to the loaded module, a
//! nonce of hex digits, a marker path); it refreshes, looks up the exact
//! version (NVIDIA libraries), simulates, checks the plan with a guard that
//! fails closed, and then runs the real install, which keeps every installed
//! package. The body sits inside `sh -c '…'`, so it holds
//!
//! * no single quote;
//! * no `${` and no `$$`: systemd-run expands `${NAME}` in the command line
//!   itself (an unknown name becomes empty) and turns `$$` into `$`;
//! * no backtick and no newline, and stays under 4096 bytes.
//!
//! Every refusal prints one `E: ` line. A refusal that NVIDIA's own download
//! can answer prints `RAST: nvidia-download <nonce> <reason>` and exits 3
//! instead (see [`super::checks::fallback_reason`]).

use crate::packages::components::unit_script;

use super::{unit_name, Install};
use crate::hardware::distro::Manager;

/// The most a script body may hold.
pub const MAX_SCRIPT_BYTES: usize = 4096;
/// What a plan-only script prints when its guard passed.
pub const PLAN_OK: &str = "RAST: plan ok";
/// What a refusal that NVIDIA's download can answer starts with.
pub const FALLBACK_MARKER: &str = "RAST: nvidia-download";
/// The exit status of such a refusal.
pub const FALLBACK_EXIT: i32 = 3;

const REFUSED_DRIVER: &str =
    "apt would also change the NVIDIA driver; install it at a time the server can restart";
const REFUSED_REMOVAL: &str = "apt would remove installed packages; nothing was installed";
const REFUSED_DNF: &str =
    "dnf would also update installed packages; update the server (dnf upgrade), then Install";
const REFUSED_ZYPPER: &str =
    "zypper would also change installed packages; update the server (zypper dup or up), then Install";
const REFUSED_PACMAN: &str =
    "pacman lists updates for this server; update it (pacman -Syu), then Install";
const BUSY_ZYPPER: &str = "zypper is busy; try again when the other package tool is done";
const BUSY_PACMAN: &str = "pacman is busy (/var/lib/pacman/db.lck)";
const NO_LISTS_PACMAN: &str =
    "pacman has no package lists yet; update the server (pacman -Syu), then Install";
/// Why NVIDIA's download takes over, in the words of the job.
const NO_OWNER: &str = "no package owns the loaded driver libraries";
const CHANGES_OTHERS: &str = "the plan would change other packages";

/// How far a script goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Refresh, look up, simulate, guard and install.
    Full,
    /// Look up, simulate and guard, then print [`PLAN_OK`]; no refresh, no
    /// install. For tests and the container runs.
    PlanOnly,
}

/// Sixteen lower-case hex digits.
pub fn valid_nonce(nonce: &str) -> bool {
    nonce.len() == 16
        && nonce
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// How a script refuses: `E:` and exit 1, or, for NVIDIA libraries that have
/// a fallback, the nvidia-download marker and exit 3.
struct Refuse<'a> {
    nonce: Option<&'a str>,
}

impl Refuse<'_> {
    /// The commands that print `text` and stop. `plain` is what a system
    /// without the fallback says; `fallback` what the job reads.
    fn say(&self, plain: &str, fallback: &str) -> String {
        match self.nonce {
            Some(nonce) => {
                format!("echo \"{FALLBACK_MARKER} {nonce} {fallback}\"; exit {FALLBACK_EXIT}")
            }
            None => format!("echo \"E: {plain}\"; exit 1"),
        }
    }
}

/// The script body (the part inside `sh -c '…'`) for `install`, `None` for
/// an install that fails [`Install::is_valid`] or a nonce that is not hex.
pub fn inner_script(install: &Install, nonce: &str, mode: Mode) -> Option<String> {
    if !install.is_valid() {
        return None;
    }
    let nonce_ok = !install.fallback_nvidia || valid_nonce(nonce);
    if !nonce_ok {
        return None;
    }
    let refuse = Refuse {
        nonce: install.fallback_nvidia.then_some(nonce),
    };
    let body = match install.manager {
        Manager::Apt => apt(install, &refuse, mode),
        Manager::Dnf => dnf(install, &refuse, mode),
        Manager::Zypper => zypper(install, &refuse, mode),
        Manager::Pacman => pacman(install, mode),
    };
    (body.len() < MAX_SCRIPT_BYTES).then_some(body)
}

/// The root script for `install`: the manager in a unit of its own (see
/// [`unit_script`]). `None` as for [`inner_script`].
pub fn start_script(install: &Install, nonce: &str, mode: Mode) -> Option<String> {
    let inner = inner_script(install, nonce, mode)?;
    Some(unit_script(
        &unit_name(install),
        "RAST: install video software",
        &inner,
    ))
}

/// The installed-system check of the loaded driver's owner, as root.
fn owner_check(install: &Install, command: &str, refuse: &Refuse) -> String {
    match &install.marker {
        Some(marker) => format!(
            "{command} {marker} >/dev/null 2>&1 || {{ {}; }}; ",
            refuse.say(NO_OWNER, NO_OWNER)
        ),
        None => String::new(),
    }
}

// ------------------------------------------------------------------ apt

fn apt(install: &Install, refuse: &Refuse, mode: Mode) -> String {
    let package = &install.package;
    let mut inner = String::new();
    if mode == Mode::Full {
        inner.push_str("apt-get update -q || true; ");
    }
    inner.push_str(&owner_check(install, "dpkg -S", refuse));
    let (target, guard, refusal) = match &install.version {
        Some(version) => {
            let missing = refuse.say(
                &format!("apt has no {package} at {version}, the version of the loaded driver"),
                &format!("apt has no {package} at {version}, the version of the loaded driver"),
            );
            inner.push_str(&format!(
                "ver=\"\"; for v in $(apt-cache madison {package} | cut -d\"|\" -f2 | tr -d \" \"); do \
                 u=$(printf \"%s\" \"$v\" | sed -e \"s/^[0-9]*://\" -e \"s/-[^-]*$//\"); \
                 if [ \"$u\" = \"{version}\" ]; then ver=\"$v\"; break; fi; done; \
                 if [ -z \"$ver\" ]; then {missing}; fi; "
            ));
            (
                format!("\"{package}=$ver\""),
                r#""^(Remv|Purg) |^Inst [^ ]+ \[""#,
                refuse.say(REFUSED_DRIVER, "apt would also change other packages"),
            )
        }
        None => (
            package.clone(),
            r#""^(Remv|Purg) ""#,
            refuse.say(REFUSED_REMOVAL, REFUSED_REMOVAL),
        ),
    };
    // The plan check fails closed: only grep's "no match" (1) goes on, so a
    // grep error stops the install too. printf, not echo: dash's echo reads
    // backslash escapes in apt's output. The real run adds --no-remove, so
    // a plan that changed while apt waited for the lock still removes nothing.
    inner.push_str(&format!(
        "sim=$(apt-get -s install --no-install-recommends {target} 2>&1) || \
         {{ echo \"E: apt could not plan the install of {package}\"; printf \"%s\\n\" \"$sim\" | grep \"^E:\" | tail -n 1; exit 1; }}; \
         printf \"%s\\n\" \"$sim\" | grep -Eq {guard}; \
         case $? in 1) ;; *) {refusal};; esac; "
    ));
    inner.push_str(&match mode {
        Mode::Full => format!(
            "exec apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 {target}"
        ),
        Mode::PlanOnly => format!("echo \"{PLAN_OK}\""),
    });
    inner
}

// ------------------------------------------------------------------ dnf

fn dnf(install: &Install, refuse: &Refuse, mode: Mode) -> String {
    let package = &install.package;
    let mut inner = String::new();
    if mode == Mode::Full {
        inner.push_str("dnf -q makecache || true; ");
    }
    inner.push_str(&owner_check(install, "rpm -qf", refuse));
    let target = match &install.version {
        Some(version) => {
            let missing = refuse.say(
                &format!("dnf has no {package} at {version}, the version of the loaded driver"),
                &format!("dnf has no {package} at {version}, the version of the loaded driver"),
            );
            inner.push_str(&format!(
                "out=$(dnf -q repoquery --available {package}-{version} 2>/dev/null); \
                 if [ -z \"$out\" ]; then {missing}; fi; "
            ));
            format!("{package}-{version}")
        }
        None => package.clone(),
    };
    let refusal = refuse.say(REFUSED_DNF, CHANGES_OTHERS);
    // dnf's simulation always exits 1 (recorded), so its output decides: a
    // `Transaction Summary` line is a plan, `Nothing to do.` an installed
    // package. Any header other than the ones that only add packages, and
    // any `replacing` line, refuses; so does a grep that failed.
    inner.push_str(&format!(
        "sim=$(dnf install --assumeno --setopt=install_weak_deps=False {target} 2>&1); \
         if printf \"%s\\n\" \"$sim\" | grep -q \"^Transaction Summary\"; then :; \
         elif printf \"%s\\n\" \"$sim\" | grep -q \"^Nothing to do\"; then echo \"RAST: {package} is installed already\"; exit 0; \
         else echo \"E: dnf could not plan the install of {package}\"; printf \"%s\\n\" \"$sim\" | grep -E \"^(No match for|Error:|Failed)\" | tail -n 1; exit 1; fi; \
         hdr=$(printf \"%s\\n\" \"$sim\" | grep -E \"^[A-Z][A-Za-z ]*:$|^ +replacing \"); \
         case $? in 0|1) ;; *) {refusal};; esac; \
         printf \"%s\\n\" \"$hdr\" | grep -Evq \"^(Updating and loading repositories|Installing|Installing dependencies|Installing weak dependencies|Transaction Summary):$|^$\"; \
         case $? in 1) ;; *) {refusal};; esac; "
    ));
    inner.push_str(&match mode {
        // Without --allowerasing dnf stops rather than erase.
        Mode::Full => {
            format!("exec dnf install -y --setopt=install_weak_deps=False {target}")
        }
        Mode::PlanOnly => format!("echo \"{PLAN_OK}\""),
    });
    inner
}

// --------------------------------------------------------------- zypper

fn zypper(install: &Install, refuse: &Refuse, mode: Mode) -> String {
    let package = &install.package;
    let mut inner = String::from("ZYPP_LOCK_TIMEOUT=600; export ZYPP_LOCK_TIMEOUT; ");
    if mode == Mode::Full {
        // New repository keys are not accepted (-n).
        inner.push_str("zypper -n -q refresh || true; ");
    }
    inner.push_str(&owner_check(install, "rpm -qf", refuse));
    // The click follows the page's NVIDIA license line.
    let (target, licenses, absent) = match &install.version {
        Some(version) => (
            format!("\"{package}={version}\""),
            " --auto-agree-with-licenses",
            refuse.say(
                &format!("zypper has no {package} at {version}, the version of the loaded driver"),
                &format!("zypper has no {package} at {version}, the version of the loaded driver"),
            ),
        ),
        None => (
            package.clone(),
            "",
            format!("echo \"E: zypper has no package {package}\"; exit 1"),
        ),
    };
    let refusal = refuse.say(REFUSED_ZYPPER, CHANGES_OTHERS);
    inner.push_str(&format!(
        "sim=$(zypper -n --no-refresh install --dry-run --no-recommends{licenses} {target} 2>&1); rc=$?; \
         case $rc in 0) ;; 104) {absent};; \
         7) echo \"E: {BUSY_ZYPPER}\"; exit 1;; \
         *) echo \"E: zypper could not plan the install of {package}\"; printf \"%s\\n\" \"$sim\" | tail -n 1; exit 1;; esac; \
         hdr=$(printf \"%s\\n\" \"$sim\" | grep \"^The following \"); \
         case $? in 0|1) ;; *) {refusal};; esac; \
         printf \"%s\\n\" \"$hdr\" | grep -Evq \"^The following ([0-9]+ )?NEW packages? (is|are) going to be installed:$|^The following .* will not be installed|^$\"; \
         case $? in 1) ;; *) {refusal};; esac; "
    ));
    inner.push_str(&match mode {
        // The plan just shown is the one that installs: no refresh between.
        Mode::Full => format!(
            "zypper -n --no-refresh install --no-recommends{licenses} {target}; rc=$?; \
             if [ $rc -eq 7 ]; then echo \"E: {BUSY_ZYPPER}\"; fi; exit $rc"
        ),
        Mode::PlanOnly => format!("echo \"{PLAN_OK}\""),
    });
    inner
}

// --------------------------------------------------------------- pacman

fn pacman(install: &Install, mode: Mode) -> String {
    let package = &install.package;
    // Never -Sy: a partial upgrade can break the system. A lock left by a
    // running pacman is waited for (2 s steps, up to 600 s).
    let mut inner = format!(
        "n=0; while [ -e /var/lib/pacman/db.lck ]; do n=$((n+1)); \
         if [ $n -gt 300 ]; then echo \"E: {BUSY_PACMAN}\"; exit 1; fi; sleep 2; done; \
         [ -e /var/lib/pacman/sync/core.db ] || {{ echo \"E: {NO_LISTS_PACMAN}\"; exit 1; }}; \
         upd=$(pacman -Qu 2>/dev/null); \
         if [ -n \"$upd\" ]; then echo \"E: {REFUSED_PACMAN}\"; exit 1; fi; "
    );
    // The plan lists what would be installed; a printed package that is
    // installed already would be upgraded, so it refuses.
    inner.push_str(&format!(
        "plan=$(pacman -S --needed --noconfirm --print-format \"%n %v\" {package} 2>&1) || \
         {{ echo \"E: pacman could not plan the install of {package}\"; printf \"%s\\n\" \"$plan\" | grep \"^error:\" | tail -n 1; exit 1; }}; \
         printf \"%s\\n\" \"$plan\" | while read -r name ver; do \
         [ -n \"$name\" ] || continue; \
         if pacman -Q \"$name\" >/dev/null 2>&1; then exit 3; fi; done; \
         if [ $? -ne 0 ]; then echo \"E: {REFUSED_PACMAN}\"; exit 1; fi; "
    ));
    inner.push_str(&match mode {
        Mode::Full => format!("exec pacman -S --needed --noconfirm --noprogressbar {package}"),
        Mode::PlanOnly => format!("echo \"{PLAN_OK}\""),
    });
    inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::{
        distro::Flavor,
        needs::{entries, listed_packages, NeedId},
    };

    const NONCE: &str = "0123456789abcdef";
    const MARKER: &str = "/usr/lib/x86_64-linux-gnu/libnvidia-ml.so.595.112.07";

    fn plain(manager: Manager, flavor: Flavor, package: &str) -> Install {
        Install::new(manager, flavor, package, None, None, false)
            .unwrap_or_else(|| panic!("{package}"))
    }

    fn nvidia(manager: Manager, flavor: Flavor, package: &str, fallback: bool) -> Install {
        Install::new(
            manager,
            flavor,
            package,
            Some("595.112.07"),
            Some(MARKER),
            fallback,
        )
        .unwrap_or_else(|| panic!("{package}"))
    }

    /// Every combination a script can be built for: every flavor, every
    /// table package, and the NVIDIA packages with and without a fallback.
    fn all_installs() -> Vec<Install> {
        let mut out = Vec::new();
        for (flavor, manager) in [
            (Flavor::Debian, Manager::Apt),
            (Flavor::Ubuntu, Manager::Apt),
            (Flavor::Fedora, Manager::Dnf),
            (Flavor::El, Manager::Dnf),
            (Flavor::Opensuse, Manager::Zypper),
            (Flavor::Arch, Manager::Pacman),
        ] {
            for package in listed_packages(flavor) {
                out.push(plain(manager, flavor, package));
            }
            let nvidia_names: &[&str] = match flavor {
                Flavor::Debian => &["libnvidia-encode1", "libnvcuvid1"],
                Flavor::Ubuntu => &["libnvidia-encode-595", "libnvidia-decode-595-server"],
                Flavor::Fedora | Flavor::El => &[
                    "xorg-x11-drv-nvidia-cuda-libs",
                    "xorg-x11-drv-nvidia-470xx-cuda-libs",
                    "nvidia-driver-cuda-libs",
                ],
                Flavor::Opensuse => &["nvidia-video-G07", "nvidia-video-G06"],
                Flavor::Arch => &[],
            };
            for name in nvidia_names {
                for fallback in [true, false] {
                    out.push(nvidia(manager, flavor, name, fallback));
                }
            }
        }
        out
    }

    #[test]
    fn tokens_come_from_the_tables() {
        // Names outside the tables, other managers' names and Debian names on
        // Ubuntu (and the reverse) build nothing.
        for (manager, flavor, package) in [
            (Manager::Apt, Flavor::Ubuntu, "bash"),
            (Manager::Apt, Flavor::Ubuntu, "gstreamer1.0-plugins-bad;id"),
            (Manager::Apt, Flavor::Ubuntu, "gstreamer1.0-plugins-bad "),
            (Manager::Apt, Flavor::Ubuntu, "-o"),
            (Manager::Apt, Flavor::Ubuntu, ""),
            (Manager::Apt, Flavor::Ubuntu, "i965-va-driver"),
            (Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595"),
            (Manager::Dnf, Flavor::Ubuntu, "gstreamer1.0-plugins-bad"),
            (Manager::Dnf, Flavor::Fedora, "gstreamer1.0-plugins-bad"),
            (
                Manager::Zypper,
                Flavor::Opensuse,
                "gstreamer1-plugins-bad-free",
            ),
            (Manager::Pacman, Flavor::Arch, "gst-plugin-va;id"),
        ] {
            assert!(
                Install::new(manager, flavor, package, None, None, false).is_none(),
                "{package}"
            );
        }
        for (flavor, manager, package, version, marker) in [
            // A version that is no version, or not the package's major.
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "595.1; reboot",
                MARKER,
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "595.$(id)",
                MARKER,
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-550",
                "595.112.07",
                MARKER,
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "",
                MARKER,
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "595..1",
                MARKER,
            ),
            // A marker that is no driver library path.
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "595.112.07",
                "/etc/passwd",
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "libnvidia-encode-595",
                "595.112.07",
                "/usr/lib/libcuda.so.595.112.07;id",
            ),
            // NVIDIA libraries never come from pacman, and a table package never has a version.
            (
                Flavor::Arch,
                Manager::Pacman,
                "nvidia-utils",
                "595.112.07",
                MARKER,
            ),
            (
                Flavor::Ubuntu,
                Manager::Apt,
                "gstreamer1.0-plugins-bad",
                "595.112.07",
                MARKER,
            ),
            // The manager must belong to the flavor.
            (
                Flavor::Ubuntu,
                Manager::Dnf,
                "libnvidia-encode-595",
                "595.112.07",
                MARKER,
            ),
        ] {
            assert!(
                Install::new(manager, flavor, package, Some(version), Some(marker), true).is_none(),
                "{package} {version} {marker}"
            );
        }
        // An NVIDIA install needs its marker.
        assert!(Install::new(
            Manager::Apt,
            Flavor::Ubuntu,
            "libnvidia-encode-595",
            Some("595.112.07"),
            None,
            true
        )
        .is_none());
        // A forged install builds no script.
        let mut forged = plain(Manager::Apt, Flavor::Ubuntu, "gstreamer1.0-plugins-bad");
        forged.package = "bash".into();
        assert!(inner_script(&forged, NONCE, Mode::Full).is_none());
        // Every table entry, and nothing else, passes.
        for flavor in [
            Flavor::Debian,
            Flavor::Ubuntu,
            Flavor::Fedora,
            Flavor::El,
            Flavor::Opensuse,
            Flavor::Arch,
        ] {
            for id in NeedId::ALL {
                for entry in entries(flavor, id) {
                    assert!(listed_packages(flavor).contains(&entry.package));
                }
            }
        }
        // A nonce that is not 16 hex digits.
        let nv = nvidia(Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595", true);
        for bad in [
            "",
            "0123456789ABCDEF",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789abcde;",
        ] {
            assert!(inner_script(&nv, bad, Mode::Full).is_none(), "{bad}");
        }
        // Without a fallback the nonce is not used.
        let nv = nvidia(Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595", false);
        assert!(inner_script(&nv, "", Mode::Full).is_some());
    }

    #[test]
    fn every_script_holds_no_quote_brace_or_double_dollar() {
        let installs = all_installs();
        assert!(installs.len() > 60, "{}", installs.len());
        for install in installs {
            for mode in [Mode::Full, Mode::PlanOnly] {
                let inner =
                    inner_script(&install, NONCE, mode).unwrap_or_else(|| panic!("{install:?}"));
                for forbidden in ["'", "${", "$$", "`", "\n", "\r"] {
                    assert!(!inner.contains(forbidden), "{forbidden:?} in {inner}");
                }
                assert!(inner.len() < MAX_SCRIPT_BYTES, "{}", inner.len());
                assert!(inner.is_ascii(), "{inner}");
                // The whole line: one quoted description and one `sh -c` body.
                let script = start_script(&install, NONCE, mode).unwrap();
                assert_eq!(script.matches('\'').count(), 4, "{script}");
                let body = script.split("/bin/sh -c '").nth(1).unwrap();
                assert_eq!(body.trim_end_matches('\''), inner);
                assert!(script.starts_with("exec systemd-run "), "{script}");
                assert!(
                    script.contains(&format!("--unit=rast-component-hw-{} ", install.package)),
                    "{script}"
                );
                assert!(!script.contains('\n'));
                // Quotes balance, so the body cannot end early.
                assert_eq!(inner.matches('"').count() % 2, 0, "{inner}");
                // Every refusal is an `E:` line or the fallback marker, and
                // every script says what it checks before it installs.
                if mode == Mode::Full {
                    assert!(inner.contains(" install "), "{inner}");
                } else {
                    assert!(inner.ends_with(&format!("echo \"{PLAN_OK}\"")), "{inner}");
                }
            }
        }
    }

    #[test]
    fn plan_only_stops_after_the_guard() {
        for install in all_installs() {
            let full = inner_script(&install, NONCE, Mode::Full).unwrap();
            let plan = inner_script(&install, NONCE, Mode::PlanOnly).unwrap();
            let done = format!("echo \"{PLAN_OK}\"");
            assert!(plan.ends_with(&done), "{plan}");
            assert!(!full.contains(PLAN_OK));
            // No refresh and no real install in the plan.
            for refresh in ["apt-get update", "dnf -q makecache", "zypper -n -q refresh"] {
                assert!(!plan.contains(refresh), "{plan}");
            }
            for real in ["exec apt-get install", "exec dnf install", "exec pacman -S"] {
                assert!(!plan.contains(real), "{plan}");
            }
            assert!(
                !plan.contains("zypper -n --no-refresh install --no-recommends"),
                "{plan}"
            );
            // The plan is the full script from the lookup to the guard.
            let until_guard = &plan[..plan.len() - done.len()];
            let without_refresh = full
                .replace("apt-get update -q || true; ", "")
                .replace("dnf -q makecache || true; ", "")
                .replace("zypper -n -q refresh || true; ", "");
            assert!(without_refresh.starts_with(until_guard), "{full}\n{plan}");
        }
    }

    #[test]
    fn the_apt_path_keeps_todays_script_byte_for_byte() {
        // The live (verified under systemd-run) script for a plain package.
        let install = plain(Manager::Apt, Flavor::Ubuntu, "gstreamer1.0-plugins-good");
        let want = concat!(
            "apt-get update -q || true; ",
            "sim=$(apt-get -s install --no-install-recommends gstreamer1.0-plugins-good 2>&1) || ",
            "{ echo \"E: apt could not plan the install of gstreamer1.0-plugins-good\"; ",
            "printf \"%s\\n\" \"$sim\" | grep \"^E:\" | tail -n 1; exit 1; }; ",
            "printf \"%s\\n\" \"$sim\" | grep -Eq \"^(Remv|Purg) \"; ",
            "case $? in 1) ;; *) echo \"E: apt would remove installed packages; nothing was installed\"; exit 1;; esac; ",
            "exec apt-get install -y -q --no-install-recommends --no-remove -o DPkg::Lock::Timeout=600 gstreamer1.0-plugins-good"
        );
        assert_eq!(inner_script(&install, NONCE, Mode::Full).unwrap(), want);
        let script = start_script(&install, NONCE, Mode::Full).unwrap();
        assert!(script.starts_with("exec systemd-run "), "{script}");
        assert!(
            script.contains("--unit=rast-component-hw-gstreamer1.0-plugins-good "),
            "{script}"
        );
        assert!(
            script.ends_with(&format!("-- /bin/sh -c '{want}'")),
            "{script}"
        );
        assert!(script.contains("--description='RAST: install video software'"));
    }

    #[test]
    fn an_apt_nvidia_script_pins_the_loaded_version() {
        // Without a fallback: today's refusal wording and exit 1.
        let install = nvidia(Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595", false);
        let script = inner_script(&install, NONCE, Mode::Full).unwrap();
        assert!(
            script.contains("apt-cache madison libnvidia-encode-595"),
            "{script}"
        );
        assert!(script.contains(r#"[ "$u" = "595.112.07" ]"#), "{script}");
        assert!(
            script.contains(r#"sed -e "s/^[0-9]*://" -e "s/-[^-]*$//""#),
            "{script}"
        );
        assert!(
            script.contains(
                r#"apt-get -s install --no-install-recommends "libnvidia-encode-595=$ver""#
            ),
            "{script}"
        );
        assert!(
            script.contains(r#"grep -Eq "^(Remv|Purg) |^Inst [^ ]+ \[""#),
            "{script}"
        );
        assert!(
            script.contains(&format!("echo \"E: {REFUSED_DRIVER}\"; exit 1;;")),
            "{script}"
        );
        assert!(
            script.contains("echo \"E: apt has no libnvidia-encode-595 at 595.112.07, the version of the loaded driver\"; exit 1; fi;"),
            "{script}"
        );
        // The owner is checked again, as root, before anything else.
        assert!(
            script.contains(&format!(
                "dpkg -S {MARKER} >/dev/null 2>&1 || {{ echo \"E: {NO_OWNER}\"; exit 1; }}; "
            )),
            "{script}"
        );
        let simulate = script.find("apt-get -s install").unwrap();
        let guard = script.find(REFUSED_DRIVER).unwrap();
        let real = script.find("exec apt-get install").unwrap();
        assert!(simulate < guard && guard < real, "{script}");
        assert!(
            script.ends_with(r#"-o DPkg::Lock::Timeout=600 "libnvidia-encode-595=$ver""#),
            "{script}"
        );
    }

    #[test]
    fn nvidia_scripts_check_the_owner_then_fall_back() {
        let marker_line =
            |reason: &str| format!("echo \"RAST: nvidia-download {NONCE} {reason}\"; exit 3");
        let cases = [
            (
                Manager::Apt,
                Flavor::Ubuntu,
                "libnvidia-encode-595",
                "dpkg -S",
            ),
            (Manager::Apt, Flavor::Debian, "libnvidia-encode1", "dpkg -S"),
            (
                Manager::Dnf,
                Flavor::Fedora,
                "xorg-x11-drv-nvidia-cuda-libs",
                "rpm -qf",
            ),
            (
                Manager::Dnf,
                Flavor::El,
                "nvidia-driver-cuda-libs",
                "rpm -qf",
            ),
            (
                Manager::Zypper,
                Flavor::Opensuse,
                "nvidia-video-G07",
                "rpm -qf",
            ),
        ];
        for (manager, flavor, package, owner) in cases {
            let install = nvidia(manager, flavor, package, true);
            let script = inner_script(&install, NONCE, Mode::Full).unwrap();
            // The owner check comes first among the checks, and prints the marker.
            let check = format!(
                "{owner} {MARKER} >/dev/null 2>&1 || {{ {}; }}; ",
                marker_line(NO_OWNER)
            );
            assert!(script.contains(&check), "{package}: {script}");
            let owner_at = script.find(&check).unwrap();
            let simulate = script
                .find("install --")
                .or_else(|| script.find("-s install"))
                .unwrap();
            assert!(owner_at < simulate, "{script}");
            // No version, no plan and a plan with other changes all fall back.
            let no_version = marker_line(&format!(
                "{} has no {package} at 595.112.07, the version of the loaded driver",
                manager.as_str()
            ));
            assert!(script.contains(&no_version), "{package}: {script}");
            if manager == Manager::Apt {
                assert!(
                    script.contains(&marker_line("apt would also change other packages")),
                    "{script}"
                );
            } else {
                assert!(script.contains(&marker_line(CHANGES_OTHERS)), "{script}");
            }
            // The fallback leaves no `E:` refusal for those cases.
            assert!(
                !script.contains(REFUSED_DRIVER)
                    && !script.contains(REFUSED_DNF)
                    && !script.contains(REFUSED_ZYPPER)
            );
            // The version is pinned in the target.
            let pinned = match manager {
                Manager::Apt => format!("\"{package}=$ver\""),
                Manager::Dnf => format!("{package}-595.112.07"),
                Manager::Zypper => format!("\"{package}=595.112.07\""),
                Manager::Pacman => unreachable!(),
            };
            assert!(script.contains(&pinned), "{script}");
        }
        // The version lookup per manager.
        let dnf = inner_script(
            &nvidia(
                Manager::Dnf,
                Flavor::Fedora,
                "xorg-x11-drv-nvidia-cuda-libs",
                true,
            ),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        assert!(
            dnf.contains("dnf -q repoquery --available xorg-x11-drv-nvidia-cuda-libs-595.112.07"),
            "{dnf}"
        );
        let zypper = inner_script(
            &nvidia(Manager::Zypper, Flavor::Opensuse, "nvidia-video-G07", true),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        assert!(
            zypper.contains("104) echo \"RAST: nvidia-download"),
            "{zypper}"
        );
        // Only zypper's NVIDIA packages agree to the license.
        assert!(
            zypper.matches("--auto-agree-with-licenses").count() == 2,
            "{zypper}"
        );
        let plain_zypper = inner_script(
            &plain(Manager::Zypper, Flavor::Opensuse, "gstreamer-plugins-bad"),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        assert!(
            !plain_zypper.contains("--auto-agree-with-licenses"),
            "{plain_zypper}"
        );
        // A plain package never prints the marker, even when given a nonce.
        for install in all_installs().iter().filter(|i| i.version.is_none()) {
            let script = inner_script(install, NONCE, Mode::Full).unwrap();
            assert!(!script.contains(FALLBACK_MARKER), "{script}");
            assert!(!script.contains(NONCE), "{script}");
        }
    }

    #[test]
    fn each_manager_snapshot() {
        let dnf = inner_script(
            &plain(Manager::Dnf, Flavor::Fedora, "gstreamer1-plugin-openh264"),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        let want = concat!(
            "dnf -q makecache || true; ",
            "sim=$(dnf install --assumeno --setopt=install_weak_deps=False gstreamer1-plugin-openh264 2>&1); ",
            "if printf \"%s\\n\" \"$sim\" | grep -q \"^Transaction Summary\"; then :; ",
            "elif printf \"%s\\n\" \"$sim\" | grep -q \"^Nothing to do\"; then echo \"RAST: gstreamer1-plugin-openh264 is installed already\"; exit 0; ",
            "else echo \"E: dnf could not plan the install of gstreamer1-plugin-openh264\"; printf \"%s\\n\" \"$sim\" | grep -E \"^(No match for|Error:|Failed)\" | tail -n 1; exit 1; fi; ",
            "hdr=$(printf \"%s\\n\" \"$sim\" | grep -E \"^[A-Z][A-Za-z ]*:$|^ +replacing \"); ",
            "case $? in 0|1) ;; *) echo \"E: dnf would also update installed packages; update the server (dnf upgrade), then Install\"; exit 1;; esac; ",
            "printf \"%s\\n\" \"$hdr\" | grep -Evq \"^(Updating and loading repositories|Installing|Installing dependencies|Installing weak dependencies|Transaction Summary):$|^$\"; ",
            "case $? in 1) ;; *) echo \"E: dnf would also update installed packages; update the server (dnf upgrade), then Install\"; exit 1;; esac; ",
            "exec dnf install -y --setopt=install_weak_deps=False gstreamer1-plugin-openh264"
        );
        assert_eq!(dnf, want);

        let zypper = inner_script(
            &plain(Manager::Zypper, Flavor::Opensuse, "gstreamer-plugins-bad"),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        let want = concat!(
            "ZYPP_LOCK_TIMEOUT=600; export ZYPP_LOCK_TIMEOUT; ",
            "zypper -n -q refresh || true; ",
            "sim=$(zypper -n --no-refresh install --dry-run --no-recommends gstreamer-plugins-bad 2>&1); rc=$?; ",
            "case $rc in 0) ;; 104) echo \"E: zypper has no package gstreamer-plugins-bad\"; exit 1;; ",
            "7) echo \"E: zypper is busy; try again when the other package tool is done\"; exit 1;; ",
            "*) echo \"E: zypper could not plan the install of gstreamer-plugins-bad\"; printf \"%s\\n\" \"$sim\" | tail -n 1; exit 1;; esac; ",
            "hdr=$(printf \"%s\\n\" \"$sim\" | grep \"^The following \"); ",
            "case $? in 0|1) ;; *) echo \"E: zypper would also change installed packages; update the server (zypper dup or up), then Install\"; exit 1;; esac; ",
            "printf \"%s\\n\" \"$hdr\" | grep -Evq \"^The following ([0-9]+ )?NEW packages? (is|are) going to be installed:$|^The following .* will not be installed|^$\"; ",
            "case $? in 1) ;; *) echo \"E: zypper would also change installed packages; update the server (zypper dup or up), then Install\"; exit 1;; esac; ",
            "zypper -n --no-refresh install --no-recommends gstreamer-plugins-bad; rc=$?; ",
            "if [ $rc -eq 7 ]; then echo \"E: zypper is busy; try again when the other package tool is done\"; fi; exit $rc"
        );
        assert_eq!(zypper, want);

        let pacman = inner_script(
            &plain(Manager::Pacman, Flavor::Arch, "gst-plugin-va"),
            NONCE,
            Mode::Full,
        )
        .unwrap();
        let want = concat!(
            "n=0; while [ -e /var/lib/pacman/db.lck ]; do n=$((n+1)); ",
            "if [ $n -gt 300 ]; then echo \"E: pacman is busy (/var/lib/pacman/db.lck)\"; exit 1; fi; sleep 2; done; ",
            "[ -e /var/lib/pacman/sync/core.db ] || { echo \"E: pacman has no package lists yet; update the server (pacman -Syu), then Install\"; exit 1; }; ",
            "upd=$(pacman -Qu 2>/dev/null); ",
            "if [ -n \"$upd\" ]; then echo \"E: pacman lists updates for this server; update it (pacman -Syu), then Install\"; exit 1; fi; ",
            "plan=$(pacman -S --needed --noconfirm --print-format \"%n %v\" gst-plugin-va 2>&1) || ",
            "{ echo \"E: pacman could not plan the install of gst-plugin-va\"; printf \"%s\\n\" \"$plan\" | grep \"^error:\" | tail -n 1; exit 1; }; ",
            "printf \"%s\\n\" \"$plan\" | while read -r name ver; do ",
            "[ -n \"$name\" ] || continue; ",
            "if pacman -Q \"$name\" >/dev/null 2>&1; then exit 3; fi; done; ",
            "if [ $? -ne 0 ]; then echo \"E: pacman lists updates for this server; update it (pacman -Syu), then Install\"; exit 1; fi; ",
            "exec pacman -S --needed --noconfirm --noprogressbar gst-plugin-va"
        );
        assert_eq!(pacman, want);
        // Pacman never refreshes the package lists.
        assert!(!pacman.contains("pacman -Sy ") && !pacman.contains("--refresh"));
    }

    // ---- the guards, run with /bin/sh on recorded output ----------------
    //
    // The package tools are stubs that print recorded text; the scripts run
    // as written, so exit statuses and messages are the real ones. (Task 5
    // moves the recordings to tests/fixtures/install.)

    /// Stub package tools in a temporary folder at the front of `PATH`.
    struct Rig {
        dir: tempfile::TempDir,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().expect("tempdir"),
            }
        }

        fn path(&self, name: &str) -> String {
            self.dir.path().join(name).display().to_string()
        }

        /// An executable `name` that runs `body` with `sh`.
        fn stub(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let path = self.dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A tool that prints `text` and exits with `rc`.
        fn prints(&self, name: &str, text: &str, rc: i32) {
            let file = self.path(&format!("{name}.out"));
            std::fs::write(&file, text).unwrap();
            self.stub(name, &format!("cat {file}; exit {rc}"));
        }

        /// A tool that only exits with `rc`.
        fn exits(&self, name: &str, rc: i32) {
            self.stub(name, &format!("exit {rc}"));
        }

        /// Runs `script` and returns its exit status and output.
        fn run(&self, script: &str) -> (i32, String) {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.dir.path().display()),
                )
                .output()
                .expect("sh");
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.code().unwrap_or(-1), text)
        }
    }

    fn plan_of(install: &Install) -> String {
        inner_script(install, NONCE, Mode::PlanOnly).unwrap()
    }

    const NV: &str = "595.112.07";

    #[test]
    fn guards_on_recorded_output() {
        // ---- apt (recorded, Debian 12)
        let apt = plain(Manager::Apt, Flavor::Debian, "gstreamer1.0-plugins-bad");
        let new = "Inst libssl3 (3.0.22-1~deb12u2 Debian-Security:12/oldstable-security [amd64])\n\
                   Inst dmsetup (2:1.02.185-2 Debian:12.15/oldstable [amd64]) []\n";
        let rig = Rig::new();
        rig.prints("apt-get", new, 0);
        let (rc, out) = rig.run(&plan_of(&apt));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        // A removal refuses with the E: line of §17.17.
        let rig = Rig::new();
        rig.prints("apt-get", "Remv libfoo [1.0]\nInst bar (2 x)\n", 0);
        let (rc, out) = rig.run(&plan_of(&apt));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: apt would remove installed packages"),
            "{out}"
        );
        // No installation candidate (non-free off): apt's E: line comes through.
        let rig = Rig::new();
        rig.prints(
            "apt-get",
            "E: Package 'intel-media-va-driver-non-free' has no installation candidate\n",
            100,
        );
        let (rc, out) = rig.run(&plan_of(&apt));
        assert_eq!(rc, 1);
        assert!(out.contains("E: apt could not plan the install"), "{out}");
        assert!(out.contains("has no installation candidate"), "{out}");
        // A grep that fails (here: no grep at all would be exit 127) refuses.
        // NVIDIA, apt: new packages pass, an upgrade or removal falls back.
        let nv = nvidia(Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595", true);
        let marker = |reason: &str| format!("RAST: nvidia-download {NONCE} {reason}");
        let rig = Rig::new();
        rig.exits("dpkg", 0);
        rig.prints(
            "apt-cache",
            "libnvidia-encode-595 | 595.112.07-0ubuntu1 | http://archive.ubuntu.com/ubuntu resolute/restricted amd64 Packages\n",
            0,
        );
        rig.prints("apt-get", new, 0);
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        rig.prints(
            "apt-get",
            "Inst libssl3 [3.0.21-1] (3.0.22-1 Debian-Security [amd64])\n",
            0,
        );
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT, "{out}");
        assert!(
            out.contains(&marker("apt would also change other packages")),
            "{out}"
        );
        rig.prints("apt-get", "Remv libfoo [1.0]\n", 0);
        assert_eq!(rig.run(&plan_of(&nv)).0, FALLBACK_EXIT);
        // No package at the loaded version, and no owner.
        rig.prints(
            "apt-cache",
            "libnvidia-encode-595 | 595.99.01-0ubuntu1 | x\n",
            0,
        );
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT);
        assert!(
            out.contains(&marker(
                "apt has no libnvidia-encode-595 at 595.112.07, the version of the loaded driver"
            )),
            "{out}"
        );
        rig.exits("dpkg", 1);
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT);
        assert!(out.contains(&marker(NO_OWNER)), "{out}");
        // Without a fallback the same refusals are `E:` lines.
        let nv_plain = nvidia(Manager::Apt, Flavor::Ubuntu, "libnvidia-encode-595", false);
        let (rc, out) = rig.run(&plan_of(&nv_plain));
        assert_eq!(rc, 1);
        assert!(
            out.contains(&format!("E: {NO_OWNER}")) && !out.contains(FALLBACK_MARKER),
            "{out}"
        );

        // ---- dnf 5.4.6, Fedora 44 (recorded)
        let dnf = plain(Manager::Dnf, Flavor::Fedora, "gstreamer1-plugins-bad-free");
        let install_only = "Updating and loading repositories:\nRepositories loaded.\n\
            Package                           Arch   Version                      Repository                 Size\n\
            Installing:\n gstreamer1-plugins-bad-free      x86_64 0:1.28.9-1.fc44              updates                10.2 MiB\n\
            Installing dependencies:\n abseil-cpp                       x86_64 0:20260107.1-1.fc44          fedora                  2.6 MiB\n\
            \nTransaction Summary:\n Installing:       146 packages\n\nOperation aborted by the user.\n";
        let rig = Rig::new();
        rig.exits("rpm", 0);
        rig.prints("dnf", install_only, 1);
        let (rc, out) = rig.run(&plan_of(&dnf));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        // An update with `replacing` refuses.
        let upgrade = "Updating and loading repositories:\nRepositories loaded.\n\
            Package                           Arch   Version                      Repository                 Size\n\
            Upgrading:\n expat                            x86_64 0:2.9.0-1.fc44               updates               349.6 KiB\n\
            \x20  replacing expat                x86_64 0:2.7.3-2.fc44               fedora                316.8 KiB\n\
            Installing:\n gstreamer1-plugins-bad-free      x86_64 0:1.28.9-1.fc44              updates                10.2 MiB\n\
            Installing dependencies:\n\nTransaction Summary:\n Installing:       146 packages\n Upgrading:          1 package\n Replacing:          1 package\n\nOperation aborted by the user.\n";
        rig.prints("dnf", upgrade, 1);
        let (rc, out) = rig.run(&plan_of(&dnf));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: dnf would also update installed packages"),
            "{out}"
        );
        // `replacing` alone (no Upgrading header) refuses too.
        rig.prints(
            "dnf",
            &install_only.replace(
                "Installing dependencies:",
                "   replacing x y\nInstalling dependencies:",
            ),
            1,
        );
        assert_eq!(rig.run(&plan_of(&dnf)).0, 1);
        // A failed resolve names dnf's own line.
        rig.prints(
            "dnf",
            "Updating and loading repositories:\nRepositories loaded.\nFailed to resolve the transaction:\nNo match for argument: gstreamer1-plugins-ugly\nYou can try to add to command line:\n  --skip-unavailable to skip unavailable packages\n",
            1,
        );
        let (rc, out) = rig.run(&plan_of(&dnf));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: dnf could not plan the install of gstreamer1-plugins-bad-free"),
            "{out}"
        );
        assert!(
            out.contains("No match for argument: gstreamer1-plugins-ugly"),
            "{out}"
        );
        // Already installed.
        rig.prints(
            "dnf",
            "Updating and loading repositories:\nRepositories loaded.\nNothing to do.\n",
            0,
        );
        let (rc, out) = rig.run(&plan_of(&dnf));
        assert_eq!(rc, 0);
        assert!(
            out.contains("is installed already") && !out.contains(PLAN_OK),
            "{out}"
        );
        // dnf 4.14, Rocky 9.9: install only, then a removal.
        let dnf4 = "Last metadata expiration check: 0:00:04 ago on Sun Dec  6 20:43:51 2026.\nDependencies resolved.\n\
            ================================================================================\n Package                   Arch     Version                   Repository   Size\n\
            ================================================================================\nInstalling:\n gstreamer1-plugins-good  x86_64   1.22.12-1.el9  appstream  1.9 M\nInstalling dependencies:\n abc  x86_64 1 appstream 1 k\n\n\
            Transaction Summary\n================================================================================\nInstall  78 Packages\n\nTotal download size: 65 M\nInstalled size: 265 M\nOperation aborted.\n";
        let el = plain(Manager::Dnf, Flavor::El, "gstreamer1-plugins-good");
        rig.prints("dnf", dnf4, 1);
        let (rc, out) = rig.run(&plan_of(&el));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        rig.prints(
            "dnf",
            &dnf4.replace(
                "Installing:\n",
                "Removing:\n foo x86_64 1 @System 1 k\nInstalling:\n",
            ),
            1,
        );
        assert_eq!(rig.run(&plan_of(&el)).0, 1);
        rig.prints("dnf", &dnf4.replace("Installing:\n", "Upgrading:\n foo x86_64 1 appstream 1 k\n   replacing  foo.x86_64 0 @System\nInstalling:\n"), 1);
        assert_eq!(rig.run(&plan_of(&el)).0, 1);
        // NVIDIA, dnf: an exact version, additions only; else the fallback.
        let nv = nvidia(
            Manager::Dnf,
            Flavor::Fedora,
            "xorg-x11-drv-nvidia-cuda-libs",
            true,
        );
        let rig = Rig::new();
        rig.exits("rpm", 0);
        rig.stub(
            "dnf",
            &format!(
                "case \"$*\" in *repoquery*) echo \"xorg-x11-drv-nvidia-cuda-libs-3:{NV}-1.fc44.x86_64\"; exit 0;; esac; cat {}; exit 1",
                {
                    let f = rig.path("sim.out");
                    std::fs::write(&f, install_only).unwrap();
                    f
                }
            ),
        );
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        rig.stub("dnf", "case \"$*\" in *repoquery*) exit 0;; esac; exit 1");
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT, "{out}");
        assert!(out.contains(&marker("dnf has no xorg-x11-drv-nvidia-cuda-libs at 595.112.07, the version of the loaded driver")), "{out}");
        rig.exits("rpm", 1);
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT);
        assert!(out.contains(&marker(NO_OWNER)), "{out}");

        // ---- zypper 1.14.102, Tumbleweed (recorded)
        let zypper = plain(Manager::Zypper, Flavor::Opensuse, "gstreamer-plugins-bad");
        let rig = Rig::new();
        let new_only = "Loading repository data...\nReading installed packages...\nResolving package dependencies...\n\n\
            The following 295 NEW packages are going to be installed:\n  Mesa Mesa-dri gstreamer-plugins-bad libopenh264-8\n\n\
            295 new packages to install.\n\nBackend:  classic_rpmtrans --dry-run\n";
        rig.prints("zypper", new_only, 0);
        let (rc, out) = rig.run(&plan_of(&zypper));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        for (change, line) in [
            (
                "upgraded",
                "The following package is going to be upgraded:\n  libfoo\n",
            ),
            (
                "removed",
                "The following package is going to be REMOVED:\n  libbar\n",
            ),
            (
                "downgraded",
                "The following 2 packages are going to be downgraded:\n  a b\n",
            ),
        ] {
            rig.prints("zypper", &format!("{new_only}\n{line}"), 0);
            let (rc, out) = rig.run(&plan_of(&zypper));
            assert_eq!(rc, 1, "{change}: {out}");
            assert!(
                out.contains("E: zypper would also change installed packages"),
                "{change}: {out}"
            );
        }
        // The recorded "No provider" answer, and a busy zypper.
        rig.prints("zypper", "Loading repository data...\nReading installed packages...\nNo provider of 'gstreamer-plugins-ugly-codecs' found.\n", 104);
        let (rc, out) = rig.run(&plan_of(&zypper));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: zypper has no package gstreamer-plugins-bad"),
            "{out}"
        );
        rig.prints(
            "zypper",
            "System management is locked by the application with pid 1.\n",
            7,
        );
        let (rc, out) = rig.run(&plan_of(&zypper));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: zypper is busy; try again when the other package tool is done"),
            "{out}"
        );
        rig.prints("zypper", "Repository problem\n", 106);
        let (rc, out) = rig.run(&plan_of(&zypper));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: zypper could not plan the install of gstreamer-plugins-bad"),
            "{out}"
        );
        // NVIDIA, zypper: 104 is the fallback, and the license flag is set.
        let nv = nvidia(Manager::Zypper, Flavor::Opensuse, "nvidia-video-G07", true);
        let rig = Rig::new();
        rig.exits("rpm", 0);
        rig.stub(
            "zypper",
            &format!(
                "case \"$*\" in *--auto-agree-with-licenses*nvidia-video-G07=595.112.07*) cat {};; *) exit 9;; esac",
                {
                    let f = rig.path("z.out");
                    std::fs::write(&f, new_only).unwrap();
                    f
                }
            ),
        );
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        rig.prints(
            "zypper",
            "No provider of 'nvidia-video-G07=595.112.07' found.\n",
            104,
        );
        let (rc, out) = rig.run(&plan_of(&nv));
        assert_eq!(rc, FALLBACK_EXIT);
        assert!(
            out.contains(&marker(
                "zypper has no nvidia-video-G07 at 595.112.07, the version of the loaded driver"
            )),
            "{out}"
        );

        // ---- pacman 7.1.0, Arch (recorded)
        let pacman = plain(Manager::Pacman, Flavor::Arch, "gst-plugin-va");
        let rig = Rig::new();
        let script = |rig: &Rig| {
            plan_of(&pacman)
                .replace("/var/lib/pacman/db.lck", &rig.path("db.lck"))
                .replace("/var/lib/pacman/sync/core.db", &rig.path("core.db"))
        };
        // Before any sync: the package lists are missing.
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!(rc, 1);
        assert!(out.contains("E: pacman has no package lists yet"), "{out}");
        std::fs::write(rig.path("core.db"), "").unwrap();
        // Nothing to update, the plan names new packages only.
        let plan_text = "libunwind 1.8.3-1\ngst-plugin-va 1.28.2-1\n";
        rig.prints("pacman-plan", plan_text, 0);
        rig.stub(
            "pacman",
            &format!(
                "case \"$1\" in -Qu) exit 1;; -Q) exit 1;; -S) cat {}; exit 0;; esac; exit 9",
                rig.path("pacman-plan.out")
            ),
        );
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        // Updates waiting: refused, with pacman's own advice.
        rig.stub(
            "pacman",
            "case \"$1\" in -Qu) echo \"archlinux-keyring 20260909-1 -> 20261204-1\"; exit 0;; *) exit 9;; esac",
        );
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!(rc, 1);
        assert!(
            out.contains(
                "E: pacman lists updates for this server; update it (pacman -Syu), then Install"
            ),
            "{out}"
        );
        // A printed target that is installed already would be upgraded.
        rig.stub(
            "pacman",
            &format!(
                "case \"$1\" in -Qu) exit 1;; -Q) [ \"$2\" = libunwind ] && exit 0; exit 1;; -S) cat {}; exit 0;; esac; exit 9",
                rig.path("pacman-plan.out")
            ),
        );
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!(rc, 1);
        assert!(out.contains("E: pacman lists updates"), "{out}");
        // Target not found.
        rig.stub(
            "pacman",
            "case \"$1\" in -Qu) exit 1;; -S) echo \"error: target not found: gst-plugin-va\"; exit 1;; esac; exit 9",
        );
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!(rc, 1);
        assert!(
            out.contains("E: pacman could not plan the install of gst-plugin-va"),
            "{out}"
        );
        assert!(
            out.contains("error: target not found: gst-plugin-va"),
            "{out}"
        );
        // Everything installed already: pacman prints nothing, the plan passes.
        rig.stub(
            "pacman",
            "case \"$1\" in -Qu) exit 1;; -S) exit 0;; esac; exit 9",
        );
        let (rc, out) = rig.run(&script(&rig));
        assert_eq!((rc, out.trim()), (0, PLAN_OK), "{out}");
        // A lock left behind is waited for, then reported (shortened here).
        std::fs::write(rig.path("db.lck"), "").unwrap();
        let waiting = script(&rig)
            .replace("-gt 300", "-gt 1")
            .replace("sleep 2", "sleep 0");
        let (rc, out) = rig.run(&waiting);
        assert_eq!(rc, 1);
        assert!(out.contains("E: pacman is busy ("), "{out}");
    }
}
