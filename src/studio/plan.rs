//! How a project is built and run when it is deployed, from what is in its
//! folder. What an administrator set for the project always goes first.

use std::path::Path;

use serde_json::Value;

/// What a release is and how it runs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub kind: String,
    /// Run once in a container before it starts; empty: nothing to build.
    pub build: String,
    /// The server's command; empty: its files are served as they are.
    pub command: String,
    /// The folder with the pages of a project without a server; empty: the
    /// project's own (or, after a build, the one the build made).
    pub public_dir: String,
}

impl Plan {
    fn new(kind: &str, build: &str, command: &str, public_dir: &str) -> Self {
        Self {
            kind: kind.into(),
            build: build.into(),
            command: command.into(),
            public_dir: public_dir.into(),
        }
    }

    pub fn is_server(&self) -> bool {
        !self.command.is_empty()
    }
}

/// Where builds put their pages, the likeliest first.
const BUILT: &[&str] = &["dist", "build", "out", "public", "www"];

/// Start scripts that are development servers: their project is built and
/// its pages served instead.
const DEV_SERVERS: &[&str] = &[
    "vite",
    "react-scripts start",
    "astro dev",
    "webpack serve",
    "webpack-dev-server",
    "ng serve",
    "vue-cli-service serve",
    "parcel",
    "next dev",
];

fn read(dir: &Path, name: &str) -> String {
    let path = dir.join(name);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= 1024 * 1024 => {
            std::fs::read_to_string(path).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// The folder a finished build's pages are in.
pub fn built_dir(dir: &Path) -> Option<&'static str> {
    BUILT
        .iter()
        .copied()
        .find(|name| dir.join(name).join("index.html").is_file())
}

pub fn detect(dir: &Path) -> Plan {
    let has = |name: &str| dir.join(name).is_file();
    if has("package.json") {
        return node(dir);
    }
    if has("composer.json") || has("index.php") || has("public/index.php") {
        let build = if has("composer.json") {
            "composer install --no-dev --no-interaction --optimize-autoloader"
        } else {
            ""
        };
        let root = if has("public/index.php") {
            " -t public"
        } else {
            ""
        };
        return Plan::new("PHP", build, &format!("php -S 0.0.0.0:$PORT{root}"), "");
    }
    if [
        "requirements.txt",
        "app.py",
        "main.py",
        "server.py",
        "manage.py",
    ]
    .iter()
    .any(|name| has(name))
    {
        return python(dir);
    }
    if has("go.mod") {
        return Plan::new("Go", "go build -o .rast-app .", "./.rast-app", "");
    }
    if has("index.html") {
        return Plan::new("Static site", "", "", "");
    }
    Plan::new("Static site", "", "", built_dir(dir).unwrap_or_default())
}

fn node(dir: &Path) -> Plan {
    let package: Value = serde_json::from_str(&read(dir, "package.json")).unwrap_or_default();
    let script = |name: &str| {
        package
            .get("scripts")
            .and_then(|scripts| scripts.get(name))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let uses = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|group| package.get(group).is_some_and(|g| g.get(name).is_some()))
    };
    let lock = |name: &str| dir.join(name).is_file();
    let (install, run) = if lock("pnpm-lock.yaml") {
        (
            "npx --yes pnpm install --frozen-lockfile",
            "npx --yes pnpm run",
        )
    } else if lock("yarn.lock") {
        (
            "npx --yes yarn install --frozen-lockfile",
            "npx --yes yarn run",
        )
    } else if lock("package-lock.json") {
        ("npm ci", "npm run")
    } else {
        ("npm install", "npm run")
    };
    let mut build = install.to_string();
    if script("build").is_some() {
        build.push_str(&format!("\n{run} build"));
    }
    let start = script("start").filter(|text| !DEV_SERVERS.iter().any(|dev| text.contains(dev)));
    let kind = if uses("next") {
        "Next.js"
    } else if uses("astro") {
        "Astro"
    } else if uses("vite") {
        "Vite"
    } else if uses("react-scripts") {
        "React"
    } else {
        "Node.js"
    };
    let command = if start.is_some() {
        "npm start"
    } else if uses("next") {
        "npx next start -H 0.0.0.0 -p $PORT"
    } else if script("build").is_none() && dir.join("server.js").is_file() {
        "node server.js"
    } else if script("build").is_none() && dir.join("index.js").is_file() {
        "node index.js"
    } else {
        ""
    };
    Plan::new(kind, &build, command, "")
}

fn python(dir: &Path) -> Plan {
    let has = |name: &str| dir.join(name).is_file();
    let needs = read(dir, "requirements.txt").to_ascii_lowercase();
    let build = if has("requirements.txt") {
        "python3 -m venv .venv\n.venv/bin/pip install --no-cache-dir -r requirements.txt"
    } else {
        ""
    };
    let python = if build.is_empty() {
        "python3"
    } else {
        ".venv/bin/python"
    };
    let entry = ["app", "main", "server"]
        .into_iter()
        .find(|name| has(&format!("{name}.py")));
    let (kind, command) = if has("manage.py") {
        (
            "Django",
            format!("{python} manage.py runserver 0.0.0.0:$PORT --noreload"),
        )
    } else {
        match entry {
            Some(entry) if needs.contains("fastapi") || needs.contains("uvicorn") => (
                "FastAPI",
                format!("{python} -m uvicorn {entry}:app --host 0.0.0.0 --port $PORT"),
            ),
            Some(entry) if needs.contains("flask") => (
                "Flask",
                format!("{python} -m flask --app {entry} run --host 0.0.0.0 --port $PORT"),
            ),
            Some(entry) => ("Python", format!("{python} {entry}.py")),
            None => ("Python", String::new()),
        }
    };
    Plan::new(kind, build, &command, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> Plan {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        detect(dir.path())
    }

    #[test]
    fn plain_pages_are_served_as_they_are() {
        let plan = project(&[("index.html", "<p>hi")]);
        assert_eq!((plan.is_server(), plan.build.as_str()), (false, ""));
        assert_eq!(project(&[("dist/index.html", "x")]).public_dir, "dist");
    }

    #[test]
    fn node_projects_are_built_and_never_run_a_development_server() {
        let vite = project(&[
            ("package-lock.json", "{}"),
            (
                "package.json",
                r#"{"scripts":{"dev":"vite","build":"vite build","start":"vite"},"devDependencies":{"vite":"6"}}"#,
            ),
        ]);
        assert_eq!(vite.kind, "Vite");
        assert_eq!(vite.build, "npm ci\nnpm run build");
        assert!(!vite.is_server());

        let express = project(&[(
            "package.json",
            r#"{"scripts":{"start":"node server.js"},"dependencies":{"express":"5"}}"#,
        )]);
        assert_eq!(express.build, "npm install");
        assert_eq!(express.command, "npm start");

        let next = project(&[(
            "package.json",
            r#"{"scripts":{"build":"next build"},"dependencies":{"next":"16"}}"#,
        )]);
        assert!(next.command.contains("next start"));
    }

    #[test]
    fn other_languages_listen_where_rast_looks() {
        for files in [
            vec![("index.php", "<?php")],
            vec![("requirements.txt", "fastapi\nuvicorn"), ("main.py", "")],
            vec![("requirements.txt", "Flask==3"), ("app.py", "")],
            vec![("manage.py", "")],
        ] {
            let plan = project(&files);
            assert!(plan.command.contains("0.0.0.0"), "{plan:?}");
            assert!(plan.command.contains("$PORT"), "{plan:?}");
        }
        let laravel = project(&[("composer.json", "{}"), ("public/index.php", "")]);
        assert!(laravel.command.ends_with("-t public"));
        assert!(laravel.build.starts_with("composer install"));
        assert_eq!(project(&[("go.mod", "module x")]).command, "./.rast-app");
    }
}
