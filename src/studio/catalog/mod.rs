//! Curated Web App Catalog for RAST's app engine (Host API 19,
//! [`crate::apphost::host_engine`]).
//!
//! Each template lives in `templates/<id>.toml` and is compiled into the
//! binary so RAST Deploy (and any other package granted `engine`) can offer
//! one-click setups for self-hosted apps (9Router, WordPress, Ghost, n8n, …)
//! running inside RAST's sandboxed Web Apps engine: non-root, single exposed
//! port routed through RAST's proxy and domains, persistent `/data` storage,
//! and optional RAST-managed MySQL over `/run/mysqld/mysqld.sock`.
//!
//! Installing a template is a normal engine step (`POST
//! /v1/engine/apps/{id}/releases/{n}/template`): RAST validates the form
//! values, generates server-side secrets, unpacks the template's `Dockerfile`
//! and helper files into the release's folder, and returns the rendered
//! environment, secret keys, database requirement, health path and memory
//! recommendation for the package to pass to its regular `image` → `run` →
//! `live` steps.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::OnceLock,
};

use serde::{Deserialize, Serialize};

use crate::{
    docker::catalog::{generate_secret_with, SecretFormat, MAX_PASSWORD_LEN, MIN_PASSWORD_LEN},
    studio::containers,
};

/// Template sources compiled into the binary. Add a new web app template by
/// dropping a TOML file next to the others and listing it here; unit tests
/// verify every entry.
const SOURCES: &[(&str, &str)] = &[
    ("9router", include_str!("templates/9router.toml")),
    ("wordpress", include_str!("templates/wordpress.toml")),
    ("ghost", include_str!("templates/ghost.toml")),
    ("n8n", include_str!("templates/n8n.toml")),
    ("open-webui", include_str!("templates/open-webui.toml")),
    ("pocketbase", include_str!("templates/pocketbase.toml")),
    ("vaultwarden", include_str!("templates/vaultwarden.toml")),
    ("flowise", include_str!("templates/flowise.toml")),
    ("directus", include_str!("templates/directus.toml")),
    ("matomo", include_str!("templates/matomo.toml")),
    ("strapi", include_str!("templates/strapi.toml")),
    ("uptime-kuma", include_str!("templates/uptime-kuma.toml")),
    ("gitea", include_str!("templates/gitea.toml")),
];

/// Upper bound for free-text field values.
const MAX_TEXT_LEN: usize = 200;

/// Database environment variables injected by [`crate::studio::mysql`] when
/// `database = "mysql"` is active. Templates with `database = "mysql"` may
/// reference these as `${NAME}` in `[env]` so `host_engine::with_database`
/// fills them in at `run` time.
pub const MYSQL_ENV_KEYS: &[&str] = &[
    "DB_CONNECTION",
    "DB_HOST",
    "DB_PORT",
    "DB_SOCKET",
    "DB_DATABASE",
    "DB_USERNAME",
    "DB_PASSWORD",
    "DATABASE_URL",
];

/// Database engine a template requires from RAST's app engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseKind {
    Mysql,
}

impl DatabaseKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DatabaseKind::Mysql => "mysql",
        }
    }
}

/// How a form field is chosen and validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    /// Free text (one line).
    Text,
    /// An email address (e.g. initial admin email).
    Email,
    /// A login name: letters, digits, `.`, `_` and `-`.
    Username,
    /// A password the user sets and sees (stored encrypted by RAST Deploy).
    Password,
    /// Generated on the server, never shown in the form.
    Secret,
    /// An IANA time zone name such as `Asia/Jakarta`.
    Timezone,
}

impl FieldKind {
    /// Values of these kinds are encrypted and masked by the caller.
    pub fn is_secret(self) -> bool {
        matches!(self, FieldKind::Password | FieldKind::Secret)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Field {
    /// Key referenced in `[env]` as `${KEY}`.
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub help: String,
    /// Optional UI prefill hint: `timezone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill: Option<String>,
    /// Encoding for generated `secret` fields. Omitted from the JSON API.
    #[serde(default, skip_serializing)]
    pub format: Option<SecretFormat>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerfileSource {
    text: String,
}

/// An extra file unpacked next to `Dockerfile` inside the release's folder.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateFile {
    pub path: String,
    #[serde(default)]
    pub executable: bool,
    pub content: String,
}

/// One Web App Catalog entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub description: String,
    pub website: String,
    /// Tile colour (`#rrggbb`) and two-letter monogram.
    pub color: String,
    pub monogram: String,
    /// Upstream base image named in the Dockerfile's `FROM` line.
    pub image: String,
    /// Optional RAST-managed database required by this template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<DatabaseKind>,
    /// Recommended memory limit in MiB (advisory for the package).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u64>,
    /// HTTP health-check path (empty: any HTTP response on `/`).
    #[serde(default)]
    pub health_path: String,
    /// Path appended to the app's URL for the "Open" button.
    #[serde(default = "default_open_path")]
    pub open_path: String,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub fields: Vec<Field>,
    /// Environment map rendered for `POST .../run`.
    #[serde(default, skip_serializing)]
    pub env: BTreeMap<String, String>,
    #[serde(rename(serialize = "dockerfile"))]
    dockerfile: DockerfileSource,
    /// Helper files written alongside `Dockerfile` into the release's `app/`.
    #[serde(default, skip_serializing)]
    pub files: Vec<TemplateFile>,
}

fn default_open_path() -> String {
    "/".to_string()
}

impl Template {
    /// The `Dockerfile` text unpacked into the release's `app/` directory.
    pub fn dockerfile(&self) -> &str {
        self.dockerfile.text.trim_start_matches('\n')
    }

    /// JSON shape served by `GET /v1/engine/catalog` and `GET /v1/engine/catalog/{id}`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "dockerfile".into(),
                serde_json::Value::String(self.dockerfile().to_string()),
            );
        }
        value
    }
}

/// Parsed public base URL used to fill `{{BASE_URL}}` and related placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl {
    /// Normalized URL without trailing slash (e.g. `https://app.example.com`).
    pub url: String,
    /// Host with optional non-default port (e.g. `app.example.com` or `127.0.0.1:8720`).
    pub host: String,
    /// `http` or `https`.
    pub scheme: String,
    /// Path prefix without trailing slash (e.g. `""` or `"/app/my-app"`).
    pub path: String,
}

impl BaseUrl {
    /// Parse and validate an `http://` or `https://` base URL.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().trim_end_matches('/');
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            return Err("baseUrl must be an http:// or https:// address".into());
        }
        if trimmed.len() > 512 {
            return Err("baseUrl is too long".into());
        }
        let (scheme, rest) = if let Some(rest) = trimmed.strip_prefix("https://") {
            ("https", rest)
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            ("http", rest)
        } else {
            return Err("baseUrl must start with http:// or https://".into());
        };
        if rest.contains('?') || rest.contains('#') || rest.contains('@') {
            return Err("baseUrl cannot contain credentials, query strings or fragments".into());
        }
        let (host, path) = match rest.find('/') {
            Some(index) => (&rest[..index], &rest[index..]),
            None => (rest, ""),
        };
        if host.is_empty()
            || host.len() > 253
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        {
            return Err(format!("baseUrl has an invalid host '{host}'"));
        }
        let path = path.trim_end_matches('/');
        if !path.is_empty()
            && !path
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.' | '~'))
        {
            return Err("baseUrl has an invalid path".into());
        }
        Ok(Self {
            url: format!("{scheme}://{host}{path}"),
            host: host.to_string(),
            scheme: scheme.to_string(),
            path: path.to_string(),
        })
    }
}

/// Output of rendering a template for a release.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub env: BTreeMap<String, String>,
    /// Environment variable keys whose values contain user passwords or
    /// generated secrets, so RAST Deploy keeps them encrypted and masked.
    pub secret_keys: Vec<String>,
}

/// All web app templates, parsed once at first access.
pub fn templates() -> &'static [Template] {
    static CATALOG: OnceLock<Vec<Template>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        SOURCES
            .iter()
            .filter_map(|(id, source)| match parse(id, source) {
                Ok(template) => Some(template),
                Err(error) => {
                    tracing::error!(template = %id, %error, "skipping broken web app catalog template");
                    None
                }
            })
            .collect()
    })
}

pub fn find(id: &str) -> Option<&'static Template> {
    templates().iter().find(|template| template.id == id)
}

fn parse(id: &str, source: &str) -> Result<Template, String> {
    let template: Template = toml::from_str(source).map_err(|e| e.to_string())?;
    if template.id != id {
        return Err(format!(
            "template id '{}' does not match '{id}'",
            template.id
        ));
    }
    Ok(template)
}

/// Validate form values, generate server-side secrets, and render the
/// environment map for `POST /v1/engine/apps/{id}/releases/{n}/run`.
pub fn render(
    template: &Template,
    values: &BTreeMap<String, String>,
    base: &BaseUrl,
    slug: &str,
) -> Result<Rendered, String> {
    let known: BTreeSet<&str> = template.fields.iter().map(|f| f.key.as_str()).collect();
    if let Some(unknown) = values.keys().find(|key| !known.contains(key.as_str())) {
        return Err(format!("{} has no setting called {unknown}", template.name));
    }

    let mut resolved: BTreeMap<&str, String> = BTreeMap::new();
    let mut secret_fields: BTreeSet<&str> = BTreeSet::new();
    for field in &template.fields {
        let value = if field.kind == FieldKind::Secret {
            generate_secret_with(field.format.unwrap_or_default())
        } else {
            let given = values.get(&field.key).map(String::as_str).unwrap_or("");
            let raw = if given.trim().is_empty() {
                field.default.as_str()
            } else {
                given
            };
            check_value(field, raw)?
        };
        if field.kind.is_secret() {
            secret_fields.insert(field.key.as_str());
        }
        resolved.insert(field.key.as_str(), value);
    }

    let mut env = BTreeMap::new();
    let mut secret_keys = Vec::new();
    for (env_key, raw_template) in &template.env {
        let mut rendered = raw_template
            .replace("{{BASE_URL}}", &base.url)
            .replace("{{BASE_HOST}}", &base.host)
            .replace("{{BASE_SCHEME}}", &base.scheme)
            .replace("{{BASE_PATH}}", &base.path)
            .replace("{{APP_SLUG}}", slug);
        let mut touches_secret = false;
        for (field_key, field_val) in &resolved {
            let token = format!("${{{field_key}}}");
            if rendered.contains(&token) {
                rendered = rendered.replace(&token, field_val);
                if secret_fields.contains(field_key) {
                    touches_secret = true;
                }
            }
        }
        if template.database == Some(DatabaseKind::Mysql)
            && (rendered.contains("${DB_PASSWORD}") || rendered.contains("${DATABASE_URL}"))
        {
            touches_secret = true;
        }
        if touches_secret {
            secret_keys.push(env_key.clone());
        }
        env.insert(env_key.clone(), rendered);
    }
    containers::check_env(&env)?;
    Ok(Rendered { env, secret_keys })
}

/// Write `Dockerfile` and any template helper files into `dest` (the release's
/// `app/` directory). Creates `dest` and subdirectories as needed, refusing
/// any path traversal or symlink.
pub fn stage_into(template: &Template, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|e| format!("cannot prepare the release folder: {e}"))?;
    write_new_file(&dest.join("Dockerfile"), template.dockerfile(), false)?;
    for file in &template.files {
        let rel = clean_relative_path(&file.path)?;
        let target = dest.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot prepare folder for '{}': {e}", file.path))?;
        }
        write_new_file(
            &target,
            file.content.trim_start_matches('\n'),
            file.executable,
        )?;
    }
    Ok(())
}

fn write_new_file(path: &Path, content: &str, executable: bool) -> Result<(), String> {
    use std::io::Write as _;
    let mode = if executable { 0o755 } else { 0o644 };
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("cannot write '{}': {e}", path.display()))?;
    file.write_all(content.as_bytes())
        .map_err(|e| format!("cannot write '{}': {e}", path.display()))?;
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|e| format!("cannot set permissions on '{}': {e}", path.display()))?;
    Ok(())
}

fn clean_relative_path(raw: &str) -> Result<std::path::PathBuf, String> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.contains('\\')
        || raw.contains('\0')
        || raw == "Dockerfile"
    {
        return Err(format!("invalid template file path '{raw}'"));
    }
    let mut out = std::path::PathBuf::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("invalid template file path '{raw}'"));
        }
        out.push(part);
    }
    Ok(out)
}

/// Validate and normalise one user-entered value.
pub fn check_value(field: &Field, raw: &str) -> Result<String, String> {
    let label = &field.label;
    if raw.chars().any(char::is_control) {
        return Err(format!("{label} must be one line of text"));
    }
    match field.kind {
        FieldKind::Text => {
            let value = raw.trim();
            if value.is_empty() {
                return Err(format!("{label} is required"));
            }
            if value.chars().count() > MAX_TEXT_LEN {
                return Err(format!("{label} must be at most {MAX_TEXT_LEN} characters"));
            }
            Ok(value.to_string())
        }
        FieldKind::Email => {
            let value = raw.trim();
            let valid = value.len() <= 254
                && !value.chars().any(char::is_whitespace)
                && matches!(
                    value.split_once('@'),
                    Some((local, domain))
                        if !local.is_empty()
                            && !domain.is_empty()
                            && !domain.contains('@')
                            && domain.contains('.')
                            && !domain.starts_with('.')
                            && !domain.ends_with('.')
                );
            if !valid {
                return Err(format!(
                    "{label} must be a valid email address such as admin@example.com"
                ));
            }
            Ok(value.to_string())
        }
        FieldKind::Username => {
            let value = raw.trim();
            let mut chars = value.chars();
            let first_ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric());
            if !first_ok
                || value.len() > 64
                || !value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err(format!(
                    "{label} must start with a letter or digit and use only letters, digits, '.', '_' and '-' (64 at most)"
                ));
            }
            Ok(value.to_string())
        }
        FieldKind::Password => {
            let count = raw.chars().count();
            if count < MIN_PASSWORD_LEN {
                return Err(format!(
                    "{label} must be at least {MIN_PASSWORD_LEN} characters"
                ));
            }
            if count > MAX_PASSWORD_LEN {
                return Err(format!(
                    "{label} must be at most {MAX_PASSWORD_LEN} characters"
                ));
            }
            Ok(raw.to_string())
        }
        FieldKind::Timezone => {
            let value = raw.trim();
            let ok = !value.is_empty()
                && value.len() <= 64
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '+' | '-'));
            if !ok {
                return Err(format!(
                    "{label} must be a time zone name such as Europe/Berlin"
                ));
            }
            Ok(value.to_string())
        }
        FieldKind::Secret => Ok(generate_secret_with(field.format.unwrap_or_default())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio;

    /// Built-in URL placeholders templates may reference as `{{NAME}}` in `[env]`.
    const URL_PLACEHOLDERS: &[&str] = &[
        "BASE_URL",
        "BASE_HOST",
        "BASE_SCHEME",
        "BASE_PATH",
        "APP_SLUG",
    ];

    /// `${KEY}` references across all `[env]` values.
    fn referenced_env_keys(env: &BTreeMap<String, String>) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for value in env.values() {
            let mut rest = value.as_str();
            while let Some(start) = rest.find("${") {
                let after = &rest[start + 2..];
                let end = after
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(after.len());
                if end > 0 && after[end..].starts_with('}') {
                    keys.insert(after[..end].to_string());
                }
                rest = &after[end..];
            }
        }
        keys
    }

    /// `{{KEY}}` URL placeholders across all `[env]` values.
    fn referenced_url_keys(env: &BTreeMap<String, String>) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for value in env.values() {
            let mut rest = value.as_str();
            while let Some(start) = rest.find("{{") {
                let after = &rest[start + 2..];
                if let Some(end) = after.find("}}") {
                    keys.insert(after[..end].to_string());
                    rest = &after[end + 2..];
                } else {
                    break;
                }
            }
        }
        keys
    }

    /// Non-privileged TCP ports declared via `EXPOSE` in a `Dockerfile`.
    fn exposed_ports(dockerfile: &str) -> Vec<u16> {
        let mut ports = Vec::new();
        for line in dockerfile.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed
                .strip_prefix("EXPOSE ")
                .or_else(|| trimmed.strip_prefix("expose "))
            else {
                continue;
            };
            for token in rest.split_whitespace() {
                let token = token.strip_suffix("/tcp").unwrap_or(token);
                if let Ok(port) = token.parse::<u16>() {
                    ports.push(port);
                }
            }
        }
        ports
    }

    /// The `FROM` base image reference in a `Dockerfile`.
    fn from_image(dockerfile: &str) -> Option<String> {
        for line in dockerfile.lines() {
            let trimmed = line.trim();
            let Some(rest) = trimmed
                .strip_prefix("FROM ")
                .or_else(|| trimmed.strip_prefix("from "))
            else {
                continue;
            };
            let image = rest
                .split_whitespace()
                .find(|token| !token.starts_with("--"))?;
            return Some(image.to_string());
        }
        None
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn sample_base() -> BaseUrl {
        BaseUrl::parse("https://app.example.test").unwrap()
    }

    #[test]
    fn every_template_parses() {
        assert_eq!(templates().len(), SOURCES.len());
        for (id, source) in SOURCES {
            parse(id, source).unwrap_or_else(|e| panic!("{id}: {e}"));
        }
    }

    #[test]
    fn ids_are_unique_and_slug_shaped() {
        let mut seen = BTreeSet::new();
        for template in templates() {
            assert!(
                seen.insert(template.id.clone()),
                "duplicate {}",
                template.id
            );
            assert!(
                template
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{}",
                template.id
            );
            assert!(
                template.open_path.starts_with('/'),
                "{}: openPath must start with /",
                template.id
            );
            studio::clean_health_path(&template.health_path)
                .unwrap_or_else(|e| panic!("{}: bad healthPath: {e:?}", template.id));
        }
    }

    #[test]
    fn dockerfiles_expose_one_unprivileged_port_and_match_image() {
        for template in templates() {
            assert!(
                template.image.contains(':') && !template.image.ends_with(':'),
                "{}: pin a tag for {}",
                template.id,
                template.image
            );
            let from = from_image(template.dockerfile())
                .unwrap_or_else(|| panic!("{}: Dockerfile missing FROM", template.id));
            assert_eq!(
                from, template.image,
                "{}: image must match Dockerfile FROM",
                template.id
            );
            let ports = exposed_ports(template.dockerfile());
            assert_eq!(
                ports.len(),
                1,
                "{}: Dockerfile must declare exactly one EXPOSE port (found {:?})",
                template.id,
                ports
            );
            assert!(
                ports[0] >= 1024,
                "{}: EXPOSE {} must be >= 1024 for non-root containers",
                template.id,
                ports[0]
            );
        }
    }

    #[test]
    fn env_fields_files_and_placeholders_agree() {
        for template in templates() {
            for key in template.env.keys() {
                assert!(
                    containers::valid_env_name(key),
                    "{}: env key '{key}' is forbidden by webapps engine",
                    template.id
                );
            }

            let fields: BTreeSet<String> = template.fields.iter().map(|f| f.key.clone()).collect();
            assert_eq!(
                fields.len(),
                template.fields.len(),
                "{}: duplicate field",
                template.id
            );
            let referenced = referenced_env_keys(&template.env);
            let mysql_allowed: BTreeSet<String> = if template.database == Some(DatabaseKind::Mysql)
            {
                MYSQL_ENV_KEYS.iter().map(|s| (*s).to_string()).collect()
            } else {
                BTreeSet::new()
            };
            for used in &referenced {
                assert!(
                    fields.contains(used) || mysql_allowed.contains(used),
                    "{}: env references unknown ${{{used}}}",
                    template.id
                );
            }
            for declared in &fields {
                assert!(
                    referenced.contains(declared),
                    "{}: field '{declared}' is not referenced in [env]",
                    template.id
                );
            }

            for placeholder in referenced_url_keys(&template.env) {
                assert!(
                    URL_PLACEHOLDERS.contains(&placeholder.as_str()),
                    "{}: unknown URL placeholder '{{{{{placeholder}}}}}'",
                    template.id
                );
            }

            for field in &template.fields {
                assert!(
                    field
                        .key
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                    "{}: key {}",
                    template.id,
                    field.key
                );
                if !field.kind.is_secret() {
                    assert!(
                        !field.default.is_empty() || field.prefill.is_some(),
                        "{}: {} has no default or prefill",
                        template.id,
                        field.key
                    );
                }
                if let Some(prefill) = &field.prefill {
                    assert_eq!(prefill, "timezone", "{}: unknown prefill", template.id);
                }
                if field.format.is_some() {
                    assert_eq!(
                        field.kind,
                        FieldKind::Secret,
                        "{}: {} sets format on non-secret field",
                        template.id,
                        field.key
                    );
                }
            }

            let mut file_paths = BTreeSet::new();
            for file in &template.files {
                clean_relative_path(&file.path).unwrap_or_else(|e| panic!("{}: {e}", template.id));
                assert!(
                    file_paths.insert(file.path.clone()),
                    "{}: duplicate file '{}'",
                    template.id,
                    file.path
                );
                assert!(
                    template.dockerfile().contains(&file.path),
                    "{}: file '{}' is not copied by Dockerfile",
                    template.id,
                    file.path
                );
            }
        }
    }

    #[test]
    fn every_template_renders_and_stages_cleanly() {
        let base = sample_base();
        let tmp = tempfile::tempdir().unwrap();
        for template in templates() {
            let mut form = BTreeMap::new();
            for field in &template.fields {
                if field.kind == FieldKind::Password {
                    form.insert(field.key.clone(), "correct horse battery".to_string());
                }
            }
            let rendered = render(template, &form, &base, &template.id)
                .unwrap_or_else(|e| panic!("{}: {e}", template.id));
            containers::check_env(&rendered.env)
                .unwrap_or_else(|e| panic!("{}: check_env failed: {e}", template.id));
            let dir = tmp.path().join(&template.id);
            stage_into(template, &dir).unwrap_or_else(|e| panic!("{}: {e}", template.id));
            assert!(dir.join("Dockerfile").is_file());
            for file in &template.files {
                let path = dir.join(&file.path);
                assert!(path.is_file(), "{}: missing {}", template.id, file.path);
                let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, if file.executable { 0o755 } else { 0o644 });
            }
        }
    }

    #[test]
    fn base_url_parsing_normalises_and_rejects_bad_urls() {
        let domain = BaseUrl::parse("https://blog.example.test/").unwrap();
        assert_eq!(domain.url, "https://blog.example.test");
        assert_eq!(domain.host, "blog.example.test");
        assert_eq!(domain.scheme, "https");
        assert_eq!(domain.path, "");

        let subpath = BaseUrl::parse("http://127.0.0.1:8720/app/my-blog/").unwrap();
        assert_eq!(subpath.url, "http://127.0.0.1:8720/app/my-blog");
        assert_eq!(subpath.host, "127.0.0.1:8720");
        assert_eq!(subpath.scheme, "http");
        assert_eq!(subpath.path, "/app/my-blog");

        assert!(BaseUrl::parse("ftp://example.test").is_err());
        assert!(BaseUrl::parse("https://user:pass@example.test").is_err());
        assert!(BaseUrl::parse("https://example.test?a=1").is_err());
        assert!(BaseUrl::parse("https://bad host.test").is_err());
        assert!(BaseUrl::parse("").is_err());
    }

    #[test]
    fn render_handles_nine_router_and_wordpress_correctly() {
        let base = BaseUrl::parse("https://router.example.test").unwrap();
        let router = find("9router").unwrap();
        let rendered = render(
            router,
            &values(&[("INITIAL_PASSWORD", "correct horse")]),
            &base,
            "my-router",
        )
        .unwrap();
        assert_eq!(rendered.env["INITIAL_PASSWORD"], "correct horse");
        assert_eq!(rendered.env["JWT_SECRET"].len(), 32);
        assert!(rendered
            .secret_keys
            .contains(&"INITIAL_PASSWORD".to_string()));
        assert!(rendered.secret_keys.contains(&"JWT_SECRET".to_string()));

        let wp = find("wordpress").unwrap();
        assert_eq!(wp.database, Some(DatabaseKind::Mysql));
        let rendered = render(wp, &BTreeMap::new(), &base, "my-blog").unwrap();
        assert_eq!(rendered.env["WORDPRESS_DB_HOST"], "localhost:${DB_SOCKET}");
        assert_eq!(rendered.env["WORDPRESS_DB_NAME"], "${DB_DATABASE}");
        assert!(rendered
            .secret_keys
            .contains(&"WORDPRESS_DB_PASSWORD".to_string()));
        assert!(rendered
            .secret_keys
            .contains(&"WORDPRESS_AUTH_KEY".to_string()));
    }

    #[test]
    fn render_ignores_secret_input_and_rejects_bad_values() {
        let base = sample_base();
        let router = find("9router").unwrap();
        let rendered = render(
            router,
            &values(&[
                ("INITIAL_PASSWORD", "long enough"),
                ("JWT_SECRET", "attacker-chosen"),
            ]),
            &base,
            "router",
        )
        .unwrap();
        assert_ne!(rendered.env["JWT_SECRET"], "attacker-chosen");
        assert!(render(router, &BTreeMap::new(), &base, "router").is_err());
        assert!(render(
            router,
            &values(&[("INITIAL_PASSWORD", "short")]),
            &base,
            "router"
        )
        .is_err());

        let directus = find("directus").unwrap();
        assert!(render(
            directus,
            &values(&[
                ("ADMIN_EMAIL", "not-an-email"),
                ("ADMIN_PASSWORD", "long enough"),
            ]),
            &base,
            "cms"
        )
        .is_err());
    }

    /// `chmod -R` copies every file it visits into a new layer, even those
    /// that stay as they are: minutes of disk work for a large app.
    #[test]
    fn dockerfiles_make_only_the_files_readable_that_need_it() {
        for (id, _) in SOURCES {
            let json = find(id).unwrap().to_json();
            let dockerfile = json["dockerfile"].as_str().unwrap();
            assert!(!dockerfile.contains("chmod -R a+rX"), "{id}");
        }
    }

    #[test]
    fn json_omits_internal_fields_and_includes_dockerfile() {
        let wp = find("wordpress").unwrap().to_json();
        assert!(wp["dockerfile"].as_str().unwrap().starts_with("FROM "));
        assert_eq!(wp["database"], "mysql");
        assert!(wp.get("env").is_none());
        assert!(wp.get("files").is_none());
        for field in wp["fields"].as_array().unwrap() {
            assert!(field.get("format").is_none());
        }
    }
}
