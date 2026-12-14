//! Web apps from a public Git repository: its address and branch.
//!
//! RAST never runs Git itself: a container of the app fetches the branch
//! (`Request::Git`).

use crate::error::{AppError, AppResult};

/// A public repository's address: `https://host/path`. No user or password
/// in it, and nothing Git would take as an option or another transport.
pub fn clean_url(raw: &str) -> AppResult<String> {
    let text = raw.trim();
    let refuse = || {
        AppError::bad_request(
            "give a public repository's https address, such as https://github.com/you/app.git",
        )
    };
    if text.len() > 512
        || !text.bytes().all(|b| b.is_ascii_graphic())
        || text.contains(['\\', '"', '\'', '`', '$', ';', '|', '&', '<', '>'])
    {
        return Err(refuse());
    }
    let rest = text.strip_prefix("https://").ok_or_else(refuse)?;
    let (host, path) = rest.split_once('/').ok_or_else(refuse)?;
    if host.contains('@') {
        return Err(AppError::bad_request(
            "leave the user name and password out of the address; the repository has to be public",
        ));
    }
    let host_name = host.rsplit_once(':').map_or(host, |(name, port)| {
        if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
            name
        } else {
            ""
        }
    });
    let host_ok = host_name.contains('.')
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
            "https://git.example.test:8443/you/app.git",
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
            "https://github.com/../../etc",
            "git@github.com:you/app.git",
            "ssh://git@git.example.test/you/app.git",
            "http://github.com/you/app.git",
            "-uhttps://github.com/you/app",
            "https://github.com/you/app;rm",
            "git@-oProxyCommand=x:you/app",
            "ssh://-oProxyCommand=x/you/app",
            "https://github.com/you/a\npp",
        ] {
            assert!(clean_url(bad).is_err(), "{bad:?}");
        }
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
}
