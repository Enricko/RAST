//! Images of web apps made from a text: what the web server and the worker
//! share of it, without Docker. A release's image is built from one
//! Dockerfile the package gives (RAST Deploy writes it, or takes the
//! project's), by a builder of RAST's own ([`crate::worker`], `builder.rs`).

use std::{collections::BTreeMap, net::Ipv6Addr};

use serde::{Deserialize, Serialize};

/// The program that builds images, in a container of RAST's own.
pub const BUILDKIT: &str =
    "moby/buildkit:v0.35.2@sha256:806a47f64ca083ba5729962932a9a5221cce2caf09948e20e671161835091f0c";
/// Railpack (MIT): it reads a project and says how to build and start it.
/// The same version everywhere, so a plan means the same.
pub const PLANNER_BASE: &str = "ghcr.io/railwayapp/railpack-frontend:v0.46.2@sha256:89ecf01c32063c9b554e775e6dd47e35bc27f8645edb00350d6ed1caf0585a0a";

/// The longest Dockerfile RAST builds.
pub const MAX_DOCKERFILE: usize = 256 * 1024;
/// The most a list of what stays out of a build may have.
const MAX_IGNORED: usize = 500;
const MAX_IGNORE_BYTES: usize = 32 * 1024;
const MAX_TARGET: usize = 128;

/// A Dockerfile's text as it is built; `Err` says why it is none.
pub fn clean_dockerfile(text: &str) -> Result<String, String> {
    if text.len() > MAX_DOCKERFILE {
        return Err(format!(
            "a Dockerfile may have at most {} KB",
            MAX_DOCKERFILE / 1024
        ));
    }
    if text.contains('\0') {
        return Err("a Dockerfile cannot contain a NUL character".into());
    }
    let from = text.lines().any(|line| {
        let mut words = line.split_whitespace();
        words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("from"))
            && words.next().is_some()
    });
    if !from {
        return Err("a Dockerfile needs a FROM line".into());
    }
    Ok(text.to_string())
}

/// The stage a build stops at; empty: the last one.
pub fn clean_target(target: &str) -> Result<String, String> {
    let target = target.trim();
    let plain = target
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if target.len() > MAX_TARGET || !plain || target.starts_with(['-', '.']) {
        return Err("give the name of a stage in the Dockerfile".into());
    }
    Ok(target.to_string())
}

/// The most versions a look is told of.
const MAX_VERSIONS: usize = 50;

/// The versions an app had before (`node@22.11.0`), for a look at what it is
/// now: it keeps those its project does not choose.
pub fn clean_versions(versions: &[String]) -> Result<(), String> {
    let plain = |one: &String| {
        let signs = |b: u8| b.is_ascii_alphanumeric() || b"@:._/+-".contains(&b);
        one.len() <= 128
            && one.bytes().all(signs)
            && one.starts_with(|c: char| c.is_ascii_alphanumeric())
            && one
                .split_once('@')
                .is_some_and(|(_, version)| !version.is_empty())
    };
    if versions.len() > MAX_VERSIONS || !versions.iter().all(plain) {
        return Err("give versions as name@version, such as node@22.11.0".into());
    }
    Ok(())
}

/// What stays out of a build, as the file the builder reads it from.
pub fn ignore_file(lines: &[String]) -> Result<String, String> {
    let bytes: usize = lines.iter().map(|line| line.len() + 1).sum();
    if lines.len() > MAX_IGNORED || bytes > MAX_IGNORE_BYTES {
        return Err("too many paths stay out of the build".into());
    }
    if lines.iter().any(|line| line.contains(['\n', '\r', '\0'])) {
        return Err("a path that stays out of the build is one line".into());
    }
    Ok(lines.iter().map(|line| format!("{line}\n")).collect())
}

/// An app's variables as a file a shell reads: a build gets them in one
/// secret file, which no layer of the image keeps.
pub fn variables_file(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(name, value)| format!("export {name}='{}'\n", value.replace('\'', "'\\''")))
        .collect()
}

/// A port a program in a container listens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listening {
    pub port: u16,
    /// From outside the container too, not only from inside it (127.0.0.1).
    pub everywhere: bool,
}

/// The TCP ports that `/proc/net/tcp` and `/proc/net/tcp6` say are listened
/// on, each once, by number.
pub fn listening(text: &str) -> Vec<Listening> {
    let mut found: BTreeMap<u16, bool> = BTreeMap::new();
    for line in text.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        // "0: 0100007F:1F90 00000000:0000 0A …": where, to whom, its state.
        let [_, local, _, "0A", ..] = words.as_slice() else {
            continue;
        };
        let Some((address, port)) = local.split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port, 16) else {
            continue;
        };
        let Some(everywhere) = reached_from_outside(address) else {
            continue;
        };
        *found.entry(port).or_default() |= everywhere;
    }
    found
        .into_iter()
        .map(|(port, everywhere)| Listening { port, everywhere })
        .collect()
}

/// Whether an address of `/proc/net/tcp` (32-bit words, each turned round)
/// is more than the container's own loopback; `None` for no address.
fn reached_from_outside(hex: &str) -> Option<bool> {
    let word = |text: &str| u32::from_str_radix(text, 16).ok().map(u32::swap_bytes);
    match hex.len() {
        8 => word(hex).map(|ip| ip >> 24 != 127),
        32 => {
            let mut bytes = [0u8; 16];
            for (at, part) in bytes.chunks_mut(4).enumerate() {
                part.copy_from_slice(&word(hex.get(at * 8..at * 8 + 8)?)?.to_be_bytes());
            }
            let ip = Ipv6Addr::from(bytes);
            Some(match ip.to_ipv4_mapped() {
                Some(ip) => !ip.is_loopback(),
                None => !ip.is_loopback(),
            })
        }
        _ => None,
    }
}

/// Ports that are never an app's pages: Erlang's name service, and the
/// debugger of Node.js.
const HELPERS: &[u16] = &[4369, 9229];
/// Linux gives a program that names no port one from here on.
const NOT_CHOSEN: u16 = 32768;

/// The port to use instead of `asked`, where nothing answers: the one other
/// port the app opens for its visitors. With more than one it is not guessed.
pub fn other_port(heard: &[Listening], asked: u16) -> Option<u16> {
    let mut open: Vec<u16> = heard
        .iter()
        .filter(|one| one.everywhere)
        .map(|one| one.port)
        .collect();
    if open.len() > 1 {
        open.retain(|port| *port < NOT_CHOSEN && !HELPERS.contains(port));
    }
    match open.as_slice() {
        [one] if *one != asked => Some(*one),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn variables_survive_the_shell() {
        let env = BTreeMap::from([
            ("A".to_string(), "it's $HOME `x` \"y\"".to_string()),
            ("KEY".to_string(), "-----BEGIN\nline two\n".to_string()),
        ]);
        let file = variables_file(&env);
        assert_eq!(
            file,
            "export A='it'\\''s $HOME `x` \"y\"'\nexport KEY='-----BEGIN\nline two\n'\n"
        );
        // sh reads them back exactly.
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("{file}printf %s \"$A|$KEY\"")])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "it's $HOME `x` \"y\"|-----BEGIN\nline two\n"
        );
    }

    #[test]
    fn the_ports_an_app_listens_on_are_found() {
        let text = "  sl  local_address rem_address   st tx_queue rx_queue\n\
            0: 00000000:1F40 00000000:0000 0A 00000000:00000000\n\
            1: 0100007F:0BB8 00000000:0000 0A 00000000:00000000\n\
            2: 0100007F:1F40 0100007F:D431 01 00000000:00000000\n\
            sl  local_address                         remote_address  st\n\
            0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 0\n\
            1: 00000000000000000000000001000000:0CEA 00000000000000000000000000000000:0000 0A 0\n\
            2: 0000000000000000FFFF00000100007F:0CEB 00000000000000000000000000000000:0000 0A 0\n";
        let all: Vec<(u16, bool)> = listening(text)
            .iter()
            .map(|one| (one.port, one.everywhere))
            .collect();
        assert_eq!(
            all,
            [
                (3000, false),
                (3306, false),
                (3307, false),
                (8000, true),
                (8080, true)
            ]
        );
        assert!(listening("cat: can't open '/proc/net/tcp'").is_empty());
    }

    #[test]
    fn a_port_open_both_ways_is_open() {
        // Node listens on :: and some add 127.0.0.1 beside it.
        let text = "0: 0100007F:1F40 00000000:0000 0A 0\n\
            1: 00000000000000000000000000000000:1F40 00000000000000000000000000000000:0000 0A 0\n";
        assert_eq!(
            listening(text),
            [Listening {
                port: 8000,
                everywhere: true
            }]
        );
    }

    #[test]
    fn one_other_open_port_is_taken_and_never_a_guess() {
        let at = |port, everywhere| Listening { port, everywhere };
        assert_eq!(
            other_port(&[at(8000, true), at(3306, false)], 8080),
            Some(8000)
        );
        assert_eq!(other_port(&[at(8080, true), at(9229, true)], 8080), None);
        assert_eq!(other_port(&[at(8000, true), at(9000, true)], 8080), None);
        assert_eq!(other_port(&[at(8000, false)], 8080), None);
        // An Elixir release beside its pages: Erlang's name service, and the
        // port its nodes would meet at. Node.js with its debugger.
        let elixir = [at(4000, true), at(4369, true), at(41873, true)];
        assert_eq!(other_port(&elixir, 8080), Some(4000));
        let node = [at(3000, true), at(9229, true)];
        assert_eq!(other_port(&node, 8080), Some(3000));
        // A high number of its own choice counts when it is the only one.
        assert_eq!(other_port(&[at(50051, true)], 8080), Some(50051));
        assert_eq!(other_port(&elixir[1..], 8080), None);
        assert_eq!(other_port(&[], 8080), None);
    }

    #[test]
    fn a_dockerfile_and_its_target_are_checked() {
        assert!(clean_dockerfile("# mine\nfrom scratch\n").is_ok());
        assert!(clean_dockerfile("ARG V=1\nFROM node:$V\n").is_ok());
        assert!(clean_dockerfile("RUN true\n").is_err());
        assert!(clean_dockerfile("FROM a\0").is_err());
        assert!(clean_dockerfile(&format!("FROM a\n#{}", "x".repeat(MAX_DOCKERFILE))).is_err());
        assert_eq!(clean_target(" rast-tests ").unwrap(), "rast-tests");
        assert_eq!(clean_target("").unwrap(), "");
        assert!(clean_target("--flag").is_err());
        assert!(clean_target("a b").is_err());
    }

    #[test]
    fn versions_are_names_with_a_version() {
        let all =
            |list: &[&str]| -> Vec<String> { list.iter().map(|one| one.to_string()).collect() };
        assert!(clean_versions(&all(&["node@22.11.0", "npm:prettier@3.1", "php@8.2.37"])).is_ok());
        for bad in ["node", "node@", "--env@1", "a b@1", "$(x)@1"] {
            assert!(clean_versions(&all(&[bad])).is_err(), "{bad}");
        }
        assert!(clean_versions(&all(&["a@1"; 51])).is_err());
    }

    #[test]
    fn what_stays_out_of_a_build_is_a_list_of_lines() {
        let lines = ["node_modules".to_string(), "!keep/this".to_string()];
        assert_eq!(ignore_file(&lines).unwrap(), "node_modules\n!keep/this\n");
        assert_eq!(ignore_file(&[]).unwrap(), "");
        assert!(ignore_file(&["a\nb".to_string()]).is_err());
        assert!(ignore_file(&vec!["x".to_string(); 501]).is_err());
    }
}
