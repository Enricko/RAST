//! Who a program is: from its place in the cgroup tree to a name that
//! outlives its restarts, and to one that people know.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::types::Orders;
use crate::state::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    /// A systemd unit: `mysql.service`.
    Service,
    /// A Docker container, by its name.
    Container,
    /// A web app RAST runs, by its id: every release is another container.
    Webapp,
    /// Everything an account of the server runs, by its uid.
    Account,
}

/// A program as a choice about it is kept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Program {
    pub sort: Sort,
    pub name: String,
}

/// Containers' ids and names.
pub type Containers = HashMap<String, String>;

/// The Docker container a part of a path stands for: `docker-<id>.scope`, or
/// `<id>` where Docker makes the folders itself.
fn container_id(part: &str) -> Option<&str> {
    let id = part
        .strip_prefix("docker-")
        .and_then(|rest| rest.strip_suffix(".scope"))
        .unwrap_or(part);
    (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

/// The app a container `rast-web-<app>-<release>` belongs to.
fn web_app_of(container: &str) -> Option<&str> {
    let (app, release) = container.strip_prefix("rast-web-")?.rsplit_once('-')?;
    (!app.is_empty() && release.bytes().all(|b| b.is_ascii_digit())).then_some(app)
}

/// The account a container belongs to, and the app that opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub account: i64,
    pub app: &'static str,
    pub app_id: &'static str,
}

impl Program {
    fn new(sort: Sort, name: &str) -> Self {
        Self {
            sort,
            name: name.to_string(),
        }
    }

    /// The program at `path` in the cgroup tree.
    pub fn at(path: &str, containers: &Containers) -> Self {
        if let Some(id) = path.split('/').find_map(container_id) {
            let name = containers.get(id).map_or(&id[..12], String::as_str);
            return match web_app_of(name) {
                Some(app) => Self::new(Sort::Webapp, app),
                None => Self::new(Sort::Container, name),
            };
        }
        let uid = path.split('/').find_map(|part| {
            let uid = part.strip_prefix("user-")?.strip_suffix(".slice")?;
            uid.parse::<u32>().ok().map(|_| uid)
        });
        if let Some(uid) = uid {
            return Self::new(Sort::Account, uid);
        }
        let parts = || path.split('/').filter(|part| !part.is_empty());
        let service = parts().rev().find(|part| part.ends_with(".service"));
        Self::new(
            Sort::Service,
            service.or(parts().next_back()).unwrap_or(path),
        )
    }

    /// Whether a choice about it can be kept: a name as it can stand in the
    /// tree.
    pub fn valid(&self) -> bool {
        Orders::name_ok(&self.name)
            && match self.sort {
                Sort::Account => self.name.parse::<u32>().is_ok(),
                _ => true,
            }
    }

    /// Its names in the cgroup tree now.
    pub fn in_tree(&self, containers: &Containers) -> Vec<String> {
        let of = |wanted: &dyn Fn(&str) -> bool| {
            containers
                .iter()
                .filter(|(_, name)| wanted(name))
                .flat_map(|(id, _)| [format!("docker-{id}.scope"), id.clone()])
                .collect()
        };
        match self.sort {
            Sort::Service => vec![self.name.clone()],
            Sort::Account => vec![format!("user-{}.slice", self.name)],
            Sort::Container => of(&|name| name == self.name),
            Sort::Webapp => of(&|name| web_app_of(name) == Some(self.name.as_str())),
        }
    }

    /// Whose it is, for a container that RAST runs for one account.
    pub fn owner(&self) -> Option<Owner> {
        if self.sort != Sort::Container {
            return None;
        }
        let account = |prefix: &str| self.name.strip_prefix(prefix)?.parse::<i64>().ok();
        let terminal = account(crate::sandbox::CONTAINER_PREFIX).map(|account| Owner {
            account,
            app: "Terminal",
            app_id: "terminal",
        });
        terminal.or_else(|| {
            crate::codeserver::ALL.iter().find_map(|program| {
                Some(Owner {
                    account: account(&format!("rast-{}-", program.id))?,
                    app: program.name,
                    app_id: program.app_id,
                })
            })
        })
    }

    /// The unit systemd can restart.
    pub fn unit(&self) -> Option<&str> {
        let name = self.name.as_str();
        let plain = name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.@:\\".contains(&b));
        (self.sort == Sort::Service
            && plain
            && !name.starts_with('-')
            && name.ends_with(".service"))
        .then_some(name)
    }

    /// The name people know it by.
    pub async fn label(&self, state: &AppState) -> String {
        match self.sort {
            Sort::Service => {
                let name = self.name.strip_suffix(".service").unwrap_or(&self.name);
                if name == "rast-terminal" {
                    return "Terminal".into();
                }
                let app = name.strip_prefix("rast-app-");
                match app.and_then(|id| state.apps.get(id)) {
                    Some(app) => app.name.clone(),
                    None => name.to_string(),
                }
            }
            Sort::Container => match self.owner() {
                Some(owner) => {
                    let name = username(state, owner.account).await;
                    let name = name.unwrap_or(format!("account {}", owner.account));
                    format!("{name}'s {}", owner.app)
                }
                None => self.name.clone(),
            },
            Sort::Webapp => {
                let name: Option<String> =
                    sqlx::query_scalar("SELECT name FROM sandbox_projects WHERE id = ?")
                        .bind(&self.name)
                        .fetch_optional(&state.db)
                        .await
                        .unwrap_or(None);
                name.filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "a web app".into())
            }
            Sort::Account => {
                let uid = self.name.parse().ok();
                let account = uid.and_then(crate::terminal::helper::passwd_by_uid);
                match account {
                    Some(account) => format!("{}'s programs", account.name),
                    None => format!("programs of uid {}", self.name),
                }
            }
        }
    }
}

async fn username(state: &AppState, id: i64) -> Option<String> {
    sqlx::query_scalar("SELECT username FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.db)
        .await
        .unwrap_or(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "ecc6957c08e05e8265609969e60eda08525f729144f1d20494abb53097b38ec0";

    #[test]
    fn an_accounts_container_is_theirs() {
        let owner = |name: &str| {
            let owner = Program::new(Sort::Container, name).owner()?;
            Some((owner.account, owner.app, owner.app_id))
        };
        assert_eq!(owner("rast-shell-12"), Some((12, "Terminal", "terminal")));
        assert_eq!(owner("rast-code-7"), Some((7, "VS Code", "vscode")));
        assert_eq!(owner("rast-editor-7"), Some((7, "RAST Code", "rast-code")));
        for name in ["rast-shell-", "rast-shell-x", "shop-12", "rast-web-ab-7"] {
            assert_eq!(owner(name), None, "{name}");
        }
    }

    #[test]
    fn a_path_names_its_program() {
        let containers = Containers::from([
            (ID.to_string(), "rast-web-ab-12-cd-7".to_string()),
            ("b".repeat(64), "game".to_string()),
        ]);
        let at = |path: &str| {
            let program = Program::at(path, &containers);
            assert!(program.valid(), "{path}");
            (program.sort, program.name)
        };
        let docker = format!("system.slice/docker-{ID}.scope");
        assert_eq!(at(&docker), (Sort::Webapp, "ab-12-cd".into()));
        let folders = format!("docker/{}", "b".repeat(64));
        assert_eq!(at(&folders), (Sort::Container, "game".into()));
        let unknown = format!("docker/{}", "c".repeat(64));
        assert_eq!(at(&unknown), (Sort::Container, "c".repeat(12)));
        for (path, sort, name) in [
            ("system.slice/mysql.service", Sort::Service, "mysql.service"),
            (
                "system.slice/system-postgresql.slice/postgresql@18-main.service",
                Sort::Service,
                "postgresql@18-main.service",
            ),
            (
                "user.slice/user-1000.slice/session-3.scope",
                Sort::Account,
                "1000",
            ),
            (
                "user.slice/user-1000.slice/user@1000.service",
                Sort::Account,
                "1000",
            ),
            (
                "machine.slice/machine-qemu.scope",
                Sort::Service,
                "machine-qemu.scope",
            ),
        ] {
            assert_eq!(at(path), (sort, name.to_string()));
        }
    }

    #[test]
    fn a_choice_finds_the_program_again() {
        let containers = Containers::from([
            (ID.to_string(), "rast-web-ab-12-cd-7".to_string()),
            ("b".repeat(64), "game".to_string()),
        ]);
        let names = |sort, name: &str| Program::new(sort, name).in_tree(&containers);
        assert_eq!(names(Sort::Service, "mysql.service"), ["mysql.service"]);
        assert_eq!(names(Sort::Account, "1000"), ["user-1000.slice"]);
        let game = "b".repeat(64);
        assert_eq!(
            names(Sort::Container, "game"),
            [format!("docker-{game}.scope"), game]
        );
        // The next release has another number and another container.
        assert_eq!(names(Sort::Webapp, "ab-12-cd").len(), 2);
        assert!(names(Sort::Webapp, "ab").is_empty());
    }

    #[test]
    fn only_units_are_restarted_by_name() {
        let unit = |name: &str| Program::new(Sort::Service, name).unit().map(str::to_string);
        assert!(unit("postgresql@18-main.service").is_some());
        for name in ["x.scope", "-M.service", "a b.service", "$(id).service"] {
            assert_eq!(unit(name), None, "{name}");
        }
        assert_eq!(Program::new(Sort::Container, "x.service").unit(), None);
        assert!(!Program::new(Sort::Account, "root").valid());
        assert!(!Program::new(Sort::Service, "../x.service").valid());
    }
}
