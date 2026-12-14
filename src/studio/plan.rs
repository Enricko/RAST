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
    /// What it is built and run in: empty for RAST's own image with App
    /// Center's runtimes, [`DOCKERFILE`] for the image the project's
    /// Dockerfile makes, else one of [`LANGUAGE_IMAGES`].
    pub image: String,
}

/// The image is made from the project's own Dockerfile.
pub const DOCKERFILE: &str = "dockerfile";
pub const RUBY: &str = "ruby:3.3-bookworm";
pub const MAVEN: &str = "maven:3-eclipse-temurin-21";
pub const JDK: &str = "eclipse-temurin:21-jdk";
pub const DOTNET: &str = "mcr.microsoft.com/dotnet/sdk:8.0";
pub const BUN: &str = "oven/bun:1-debian";
pub const DENO: &str = "denoland/deno:debian";
/// The official images of languages that App Center has no runtime for. The
/// worker runs no other.
pub const LANGUAGE_IMAGES: &[&str] = &[RUBY, MAVEN, JDK, DOTNET, BUN, DENO];

impl Plan {
    fn new(kind: &str, build: &str, command: &str, public_dir: &str) -> Self {
        Self {
            kind: kind.into(),
            build: build.into(),
            command: command.into(),
            public_dir: public_dir.into(),
            image: String::new(),
        }
    }

    fn in_image(mut self, image: &str) -> Self {
        self.image = image.into();
        self
    }

    /// A server: it has a start command, or its image says how it starts.
    pub fn is_server(&self) -> bool {
        !self.command.is_empty() || self.image == DOCKERFILE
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
    detect_with(dir, true)
}

/// What the folder is, with its Dockerfile or without it (rast.toml's
/// `dockerfile = false`).
pub fn detect_with(dir: &Path, dockerfile: bool) -> Plan {
    let has = |name: &str| dir.join(name).is_file();
    if dockerfile && has("Dockerfile") {
        return Plan::new("Dockerfile", "", "", "").in_image(DOCKERFILE);
    }
    if let Some(plan) = ruby(dir)
        .or_else(|| java(dir))
        .or_else(|| dotnet(dir))
        .or_else(|| deno(dir))
        .or_else(|| bun(dir))
    {
        return plan;
    }
    let node = has("package.json").then(|| node(dir));
    // A server in another language may use Node.js for its pages only
    // (Laravel's `npm run build`): build those first, then the server.
    let server = rust(dir).or_else(|| php(dir)).or_else(|| {
        let only_pages = node.as_ref().is_none_or(|node| !node.is_server());
        let other = only_pages.then(|| go(dir).or_else(|| python(dir)))?;
        other.filter(Plan::is_server)
    });
    match (server, node) {
        (Some(mut server), Some(node)) => {
            if node.build.lines().count() > 1 {
                server.build = [node.build.as_str(), server.build.as_str()]
                    .join("\n")
                    .trim()
                    .to_string();
            }
            server
        }
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) if has("index.html") => Plan::new("Static site", "", "", ""),
        (None, None) => Plan::new("Static site", "", "", built_dir(dir).unwrap_or_default()),
    }
}

/// Whether the folder has a program on Laravel for Rust.
pub fn is_laravel_rust(dir: &Path) -> bool {
    let manifest = read(dir, "Cargo.toml").parse::<toml::Table>();
    manifest.is_ok_and(|manifest| depends_on(&manifest, "laravel-rust"))
}

fn depends_on(manifest: &toml::Table, krate: &str) -> bool {
    manifest
        .get("dependencies")
        .and_then(|list| list.get(krate))
        .is_some()
}

/// A Rust program: the package's binary, as Cargo would run it.
fn rust(dir: &Path) -> Option<Plan> {
    let manifest: toml::Table = read(dir, "Cargo.toml").parse().ok()?;
    let package = manifest.get("package")?.as_table()?;
    let text = |value: Option<&toml::Value>| value.and_then(|v| v.as_str()).map(str::to_string);
    let first_bin = manifest
        .get("bin")
        .and_then(|bins| bins.as_array())
        .and_then(|bins| text(bins.first()?.get("name")));
    let main = dir.join("src/main.rs").is_file();
    let name = text(package.get("default-run"))
        .or(first_bin)
        .or_else(|| text(package.get("name")).filter(|_| main))?;
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let locked = if dir.join("Cargo.lock").is_file() {
        " --locked"
    } else {
        ""
    };
    // The target folder is kept between deploys: only what changed is
    // compiled again.
    let build = format!(
        "export CARGO_TARGET_DIR=/cache/target\ncargo build --release{locked} --bin {name}\ncp /cache/target/release/{name} .rast-app"
    );
    Some(if depends_on(&manifest, "laravel-rust") {
        Plan::new(
            "Laravel for Rust",
            &build,
            "./.rast-app serve --host 0.0.0.0 --port $PORT",
            "",
        )
    } else {
        Plan::new("Rust", &build, "./.rast-app", "")
    })
}

/// Ruby: Rails, or any Rack app.
fn ruby(dir: &Path) -> Option<Plan> {
    let has = |name: &str| dir.join(name).is_file();
    if !has("Gemfile") {
        return None;
    }
    let build = "bundle config set --local path vendor/bundle\nbundle config set --local without 'development test'\nbundle install";
    let (kind, command) = if has("bin/rails") {
        (
            "Rails",
            "bundle exec rails server -b 0.0.0.0 -p $PORT -e production",
        )
    } else if has("config.ru") {
        ("Ruby", "bundle exec rackup -o 0.0.0.0 -p $PORT")
    } else {
        ("Ruby", "")
    };
    Some(Plan::new(kind, build, command, "").in_image(RUBY))
}

/// Java with Maven or the Gradle wrapper: the jar the build makes.
fn java(dir: &Path) -> Option<Plan> {
    let has = |name: &str| dir.join(name).is_file();
    let run = |folder: &str| {
        format!(
            "exec java -Dserver.port=$PORT -jar \"$(ls {folder}/*.jar | grep -v -e '-plain\\.jar$' -e '\\.original$' | head -n 1)\""
        )
    };
    if has("pom.xml") {
        let build = if has("mvnw") {
            "sh ./mvnw -q -B -DskipTests package"
        } else {
            "mvn -q -B -DskipTests package"
        };
        return Some(Plan::new("Java (Maven)", build, &run("target"), "").in_image(MAVEN));
    }
    if (has("build.gradle") || has("build.gradle.kts")) && has("gradlew") {
        return Some(
            Plan::new(
                "Java (Gradle)",
                "sh ./gradlew --no-daemon -q build -x test",
                &run("build/libs"),
                "",
            )
            .in_image(JDK),
        );
    }
    None
}

/// .NET: the project file in the folder, published and run.
fn dotnet(dir: &Path) -> Option<Plan> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter_map(|name| name.strip_suffix(".csproj").map(str::to_string))
        .collect();
    names.sort();
    let name = names.into_iter().next()?;
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return None;
    }
    Some(
        Plan::new(
            ".NET",
            "dotnet publish -c Release -o .rast-out",
            &format!("ASPNETCORE_URLS=http://0.0.0.0:$PORT exec dotnet .rast-out/{name}.dll"),
            "",
        )
        .in_image(DOTNET),
    )
}

/// Deno: the `start` task, else `main.ts`.
fn deno(dir: &Path) -> Option<Plan> {
    let config = ["deno.json", "deno.jsonc"]
        .into_iter()
        .find(|name| dir.join(name).is_file())?;
    let text = read(dir, config);
    let command = if text.contains("\"start\"") {
        "deno task start".to_string()
    } else {
        let main = ["main.ts", "main.js", "server.ts", "mod.ts"]
            .into_iter()
            .find(|name| dir.join(name).is_file())?;
        format!("deno run -A {main}")
    };
    Some(
        Plan::new(
            "Deno",
            "export DENO_DIR=/cache/deno\ndeno install || true",
            &command,
            "",
        )
        .in_image(DENO),
    )
}

/// Bun: a project with Bun's lock file.
fn bun(dir: &Path) -> Option<Plan> {
    let has = |name: &str| dir.join(name).is_file();
    if !(has("bun.lockb") || has("bun.lock")) || !has("package.json") {
        return None;
    }
    let package: Value = serde_json::from_str(&read(dir, "package.json")).unwrap_or_default();
    let script = |name: &str| {
        package
            .get("scripts")
            .and_then(|scripts| scripts.get(name))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty())
    };
    let mut build = "bun install --frozen-lockfile".to_string();
    if script("build") {
        build.push_str("\nbun run build");
    }
    let command = if script("start") {
        "bun run start".to_string()
    } else {
        package
            .get("module")
            .or_else(|| package.get("main"))
            .and_then(Value::as_str)
            .filter(|main| dir.join(main).is_file() && !main.contains(['\'', '"', '$', '`']))
            .map(|main| format!("bun {main}"))
            .unwrap_or_default()
    };
    let mut plan = Plan::new("Bun", &build, &command, "").in_image(BUN);
    if command.is_empty() {
        plan.public_dir = built_dir(dir).unwrap_or_default().into();
    }
    Some(plan)
}

fn php(dir: &Path) -> Option<Plan> {
    let has = |name: &str| dir.join(name).is_file();
    if !(has("composer.json") || has("index.php") || has("public/index.php")) {
        return None;
    }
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
    let kind = if has("artisan") { "Laravel" } else { "PHP" };
    let command = format!("php -S 0.0.0.0:$PORT{root}");
    Some(Plan::new(kind, build, &command, ""))
}

fn go(dir: &Path) -> Option<Plan> {
    dir.join("go.mod")
        .is_file()
        .then(|| Plan::new("Go", "go build -o .rast-app .", "./.rast-app", ""))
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
        ("npm ci --include=dev", "npm run")
    } else {
        ("npm install --include=dev", "npm run")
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

fn python(dir: &Path) -> Option<Plan> {
    let has = |name: &str| dir.join(name).is_file();
    if ![
        "requirements.txt",
        "app.py",
        "main.py",
        "server.py",
        "manage.py",
    ]
    .iter()
    .any(|name| has(name))
    {
        return None;
    }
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
    Some(Plan::new(kind, build, &command, ""))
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
        assert_eq!(vite.build, "npm ci --include=dev\nnpm run build");
        assert!(!vite.is_server());

        let express = project(&[(
            "package.json",
            r#"{"scripts":{"start":"node server.js"},"dependencies":{"express":"5"}}"#,
        )]);
        assert_eq!(express.build, "npm install --include=dev");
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

    const PAGES: (&str, &str) = (
        "package.json",
        r#"{"scripts":{"build":"vite build"},"devDependencies":{"vite":"7"}}"#,
    );

    #[test]
    fn rust_programs_are_built_and_run() {
        let plain = project(&[
            ("Cargo.toml", "[package]\nname = \"shop-api\""),
            ("src/main.rs", ""),
        ]);
        assert_eq!(
            (plain.kind.as_str(), plain.command.as_str()),
            ("Rust", "./.rast-app")
        );
        assert!(plain.build.contains("cargo build --release --bin shop-api"));
        let laravel = project(&[
            (
                "Cargo.toml",
                "[package]\nname = \"x\"\n[lib]\nname = \"app\"\n[dependencies]\nlaravel-rust = \"0.2\"",
            ),
            ("Cargo.lock", ""),
            ("src/main.rs", ""),
            ("package-lock.json", "{}"),
            PAGES,
        ]);
        assert!(laravel
            .command
            .contains("serve --host 0.0.0.0 --port $PORT"));
        assert!(laravel
            .build
            .starts_with("npm ci --include=dev\nnpm run build\n"));
        assert!(laravel.build.contains("--locked --bin x\n"));
        let chosen = project(&[(
            "Cargo.toml",
            "[package]\nname = \"x\"\ndefault-run = \"web\"\n[[bin]]\nname = \"cli\"",
        )]);
        assert!(chosen.build.contains("--bin web\n"));
        // A library, a workspace, or a name that is no plain name: not run.
        for manifest in [
            "[package]\nname = \"lib\"",
            "[workspace]\nmembers = [\"a\"]",
            "[package]\nname = \"x\"\ndefault-run = \"a; rm\"",
        ] {
            assert!(
                !project(&[("Cargo.toml", manifest)]).is_server(),
                "{manifest}"
            );
        }
    }

    #[test]
    fn a_dockerfile_goes_before_everything_unless_it_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Dockerfile"), "FROM nginx").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"start":"node a.js"}}"#,
        )
        .unwrap();
        let boxed = detect(dir.path());
        assert_eq!(
            (boxed.kind.as_str(), boxed.image.as_str()),
            ("Dockerfile", DOCKERFILE)
        );
        assert!(boxed.is_server() && boxed.command.is_empty() && boxed.build.is_empty());
        let usual = detect_with(dir.path(), false);
        assert_eq!(
            (usual.command.as_str(), usual.image.as_str()),
            ("npm start", "")
        );
    }

    #[test]
    fn languages_without_a_runtime_of_app_center_run_in_their_official_image() {
        let rails = project(&[("Gemfile", ""), ("bin/rails", "")]);
        assert_eq!((rails.kind.as_str(), rails.image.as_str()), ("Rails", RUBY));
        assert!(rails.command.contains("-p $PORT") && rails.build.contains("bundle install"));
        let rack = project(&[("Gemfile", ""), ("config.ru", "")]);
        assert!(rack.command.contains("rackup -o 0.0.0.0 -p $PORT"));

        let maven = project(&[("pom.xml", "<project/>")]);
        assert_eq!(maven.image, MAVEN);
        assert!(maven.command.contains("-Dserver.port=$PORT") && maven.command.contains("target/"));
        let gradle = project(&[("build.gradle.kts", ""), ("gradlew", "")]);
        assert_eq!(gradle.image, JDK);
        assert!(gradle.command.contains("build/libs/"));
        // Gradle without its wrapper is not built: no image has Gradle.
        assert_eq!(project(&[("build.gradle", "")]).image, "");

        let dotnet = project(&[("Shop.Api.csproj", "<Project/>")]);
        assert_eq!(dotnet.image, DOTNET);
        assert!(dotnet.command.ends_with("dotnet .rast-out/Shop.Api.dll"));
        assert!(dotnet.command.contains("0.0.0.0:$PORT"));

        let deno = project(&[("deno.json", r#"{"tasks":{"start":"deno run -A main.ts"}}"#)]);
        assert_eq!(
            (deno.image.as_str(), deno.command.as_str()),
            (DENO, "deno task start")
        );
        let plain = project(&[("deno.json", "{}"), ("main.ts", "")]);
        assert_eq!(plain.command, "deno run -A main.ts");

        let bun = project(&[
            ("bun.lock", ""),
            ("package.json", r#"{"scripts":{"start":"bun server.ts"}}"#),
        ]);
        assert_eq!(
            (bun.image.as_str(), bun.command.as_str()),
            (BUN, "bun run start")
        );
        assert!(bun.build.starts_with("bun install --frozen-lockfile"));
        // Every image a plan names is one the worker runs.
        for plan in [rails, maven, gradle, dotnet, deno, bun] {
            assert!(LANGUAGE_IMAGES.contains(&plan.image.as_str()), "{plan:?}");
        }
    }

    #[test]
    fn a_servers_own_language_goes_before_the_tools_for_its_pages() {
        let laravel = project(&[
            ("composer.json", "{}"),
            ("artisan", ""),
            ("public/index.php", ""),
            PAGES,
        ]);
        assert_eq!(laravel.kind, "Laravel");
        assert!(laravel.command.starts_with("php "));
        assert!(laravel.build.contains("npm run build\ncomposer install"));
        let go = project(&[("go.mod", "module x"), PAGES]);
        assert_eq!(go.kind, "Go");
        assert!(go.build.starts_with("npm install"));
        // A Node.js server with a Python tool beside it stays Node.js.
        let node = project(&[
            ("package.json", r#"{"scripts":{"start":"node server.js"}}"#),
            ("requirements.txt", ""),
        ]);
        assert_eq!(node.command, "npm start");
        // Pages with a Python script that is no server stay pages.
        assert_eq!(project(&[("requirements.txt", ""), PAGES]).kind, "Vite");
    }
}
