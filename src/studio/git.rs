//! Web apps from a Git repository: its address, branch and deploy key.
//!
//! RAST never runs Git itself: a container of the app fetches the branch
//! (`Request::Git`), with the deploy key in its environment only.

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use ring::{rand::SecureRandom, signature::KeyPair};

use crate::error::{AppError, AppResult};

/// The most minutes between two looks at a repository.
pub const MAX_POLL_MINUTES: i64 = 24 * 60;
/// The PEM label of an OpenSSH private key, put together so that secret
/// scanners do not take this code for a key.
const PEM_LABEL: &str = concat!("OPENSSH ", "PRIVATE KEY");

/// A repository's address: `https://host/path`, `ssh://user@host/path` or
/// `user@host:path`. No password in it, no local files, nothing Git would
/// take as an option or another transport.
pub fn clean_url(raw: &str) -> AppResult<String> {
    let text = raw.trim();
    let refuse = || {
        AppError::bad_request(
            "give the repository's address, such as https://github.com/you/app.git or git@github.com:you/app.git",
        )
    };
    if text.is_empty()
        || text.len() > 512
        || text.starts_with('-')
        || !text.bytes().all(|b| b.is_ascii_graphic())
        || text.contains(['\\', '"', '\'', '`', '$', ';', '|', '&', '<', '>'])
    {
        return Err(refuse());
    }
    let (host, path) = if let Some(rest) = text.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/').ok_or_else(refuse)?;
        if authority.contains('@') {
            return Err(AppError::bad_request(
                "leave the user name and password out of the address; a private repository uses the deploy key",
            ));
        }
        (authority, path)
    } else if let Some(rest) = text.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/').ok_or_else(refuse)?;
        let host = match authority.split_once('@') {
            Some((user, host)) if plain_user(user) => host,
            Some(_) => return Err(refuse()),
            None => authority,
        };
        (host, path)
    } else if text.contains("://") {
        return Err(refuse());
    } else {
        // scp-like: user@host:path.
        let (authority, path) = text.split_once(':').ok_or_else(refuse)?;
        let (user, host) = authority.split_once('@').ok_or_else(refuse)?;
        if !plain_user(user) {
            return Err(refuse());
        }
        (host, path)
    };
    let host_name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            ""
        }
    });
    let host_ok = !host_name.is_empty()
        && host_name.contains('.')
        && host_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !host_name.starts_with(['.', '-']);
    let path_ok = !path.trim_matches('/').is_empty()
        && !path.split('/').any(|part| part == "..")
        && !path.contains("::");
    if !host_ok || !path_ok {
        return Err(refuse());
    }
    Ok(text.to_string())
}

fn plain_user(user: &str) -> bool {
    !user.is_empty()
        && user.len() <= 64
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Whether Git reaches the address over SSH, so it needs a key.
pub fn over_ssh(url: &str) -> bool {
    !url.starts_with("https://")
}

/// A branch name as Git takes it, without anything a command line or a
/// refspec would read otherwise.
pub fn clean_branch(raw: &str) -> AppResult<String> {
    let text = raw.trim();
    let text = text.strip_prefix("refs/heads/").unwrap_or(text);
    let ok = !text.is_empty()
        && text.len() <= 200
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && !text.starts_with(['-', '/', '.'])
        && !text.ends_with(['/', '.'])
        && !text.ends_with(".lock")
        && !text.contains("..")
        && !text.contains("//")
        && !text.contains("/.");
    if !ok {
        return Err(AppError::bad_request(
            "the branch is a name such as main or release/2.0",
        ));
    }
    Ok(text.to_string())
}

/// A new Ed25519 deploy key: the private key in OpenSSH's format, and the
/// public key's line for GitHub, GitLab and the like.
pub fn new_key(comment: &str) -> AppResult<(String, String)> {
    let rng = ring::rand::SystemRandom::new();
    let mut seed = [0u8; 32];
    rng.fill(&mut seed)
        .map_err(|_| AppError::internal("cannot make a key"))?;
    let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&seed)
        .map_err(|_| AppError::internal("cannot make a key"))?;
    let public: [u8; 32] = pair
        .public_key()
        .as_ref()
        .try_into()
        .map_err(|_| AppError::internal("cannot make a key"))?;
    let comment: String = comment
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(64)
        .collect();
    let mut check = [0u8; 4];
    rng.fill(&mut check)
        .map_err(|_| AppError::internal("cannot make a key"))?;
    Ok((
        private_key(&seed, &public, &comment, check),
        format!("ssh-ed25519 {} {comment}", B64.encode(public_blob(&public))),
    ))
}

fn put(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn public_blob(public: &[u8; 32]) -> Vec<u8> {
    let mut blob = Vec::new();
    put(&mut blob, b"ssh-ed25519");
    put(&mut blob, public);
    blob
}

/// OpenSSH's `openssh-key-v1` format, without a passphrase.
fn private_key(seed: &[u8; 32], public: &[u8; 32], comment: &str, check: [u8; 4]) -> String {
    let mut secret = Vec::new();
    secret.extend_from_slice(&check);
    secret.extend_from_slice(&check);
    put(&mut secret, b"ssh-ed25519");
    put(&mut secret, public);
    let mut both = seed.to_vec();
    both.extend_from_slice(public);
    put(&mut secret, &both);
    put(&mut secret, comment.as_bytes());
    let mut pad = 1u8;
    while secret.len() % 8 != 0 {
        secret.push(pad);
        pad += 1;
    }
    let mut key = b"openssh-key-v1\0".to_vec();
    put(&mut key, b"none");
    put(&mut key, b"none");
    put(&mut key, b"");
    key.extend_from_slice(&1u32.to_be_bytes());
    put(&mut key, &public_blob(public));
    put(&mut key, &secret);
    let encoded = B64.encode(key);
    let mut pem = format!("-----BEGIN {PEM_LABEL}-----\n");
    for line in encoded.as_bytes().chunks(70) {
        pem.push_str(std::str::from_utf8(line).unwrap_or_default());
        pem.push('\n');
    }
    pem.push_str(&format!("-----END {PEM_LABEL}-----\n"));
    pem
}

/// A commit's name as Git prints it.
pub fn is_commit(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_addresses_are_checked() {
        for good in [
            "https://github.com/you/app.git",
            "https://gitlab.example.test/group/sub/app",
            "git@github.com:you/app.git",
            "ssh://git@git.example.test:2222/you/app.git",
            " https://github.com/you/app ",
        ] {
            assert!(clean_url(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "github.com/you/app",
            "file:///etc",
            "/srv/repo.git",
            "ext::sh -c touch% /tmp/x",
            "https://user:token@github.com/you/app.git",
            "https://github.com/",
            "https://localhost/you/app",
            "git@github.com:../../etc",
            "-uhttps://github.com/you/app",
            "https://github.com/you/app;rm",
            "git@-oProxyCommand=x:you/app",
            "ssh://-oProxyCommand=x/you/app",
            "https://github.com/you/a\npp",
        ] {
            assert!(clean_url(bad).is_err(), "{bad:?}");
        }
        assert!(over_ssh("git@github.com:you/app.git"));
        assert!(!over_ssh("https://github.com/you/app.git"));
    }

    #[test]
    fn branches_are_names() {
        assert_eq!(clean_branch(" main ").unwrap(), "main");
        assert_eq!(
            clean_branch("refs/heads/release/2.0").unwrap(),
            "release/2.0"
        );
        for bad in [
            "",
            "-f",
            "a..b",
            "a b",
            "a:b",
            "+main",
            "main.lock",
            "a//b",
            "/main",
            "a/.b",
            "a~1",
            "a^",
            "@{1}",
            "main/",
        ] {
            assert!(clean_branch(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_deploy_key_is_in_openssh_format() {
        let (private, public) = new_key("rast-shop").unwrap();
        let mut parts = public.split(' ');
        assert_eq!(parts.next(), Some("ssh-ed25519"));
        let blob = B64.decode(parts.next().unwrap()).unwrap();
        assert_eq!(parts.next(), Some("rast-shop"));
        assert_eq!(&blob[..15], b"\0\0\0\x0bssh-ed25519");
        let body: String = private
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        let key = B64.decode(body).unwrap();
        assert!(key.starts_with(b"openssh-key-v1\0"));
        // The public key inside it is the one given out.
        let at = key.windows(blob.len()).position(|w| w == blob.as_slice());
        assert!(at.is_some());
        assert!(private.starts_with(&format!("-----BEGIN {PEM_LABEL}-----\n")));
        assert!(private.ends_with(&format!("-----END {PEM_LABEL}-----\n")));
        let (_, other) = new_key("rast-shop").unwrap();
        assert_ne!(public, other);
    }
}
