//! One-click app catalog: curated Compose templates for well-known self-hosted
//! apps (Nextcloud, Jellyfin, …).
//!
//! Each template lives in `templates/<id>.toml` and is compiled into the
//! binary, so the catalog works offline and cannot be changed by anyone who
//! can write to the data directory. A template is an ordinary Compose file
//! that reads its settings with `${KEY}` interpolation, plus a list of fields
//! that say how each key is filled in:
//!
//! * `port`, `text`, `username`, `hosts`, `timezone` and `password` come from
//!   the install form and are checked here;
//! * `secret` values (database passwords, signing keys) are generated on the
//!   server and never shown.
//!
//! Installing renders those values into the app's `.env` file (the same file
//! a hand-written Compose app uses) and then goes through the normal deploy
//! path, so the worker validates catalog apps with exactly the same sandbox
//! policy as any other managed app. Nothing in this module widens that policy:
//! templates only use named volumes and published ports.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rand::{distr::Alphanumeric, Rng};
use serde::{Deserialize, Serialize};

/// Template sources, compiled into the binary. Add a new app by dropping a
/// TOML file next to the others and listing it here; the tests check every
/// entry.
const SOURCES: &[(&str, &str)] = &[
    ("9router", include_str!("templates/9router.toml")),
    ("nextcloud", include_str!("templates/nextcloud.toml")),
    ("jellyfin", include_str!("templates/jellyfin.toml")),
    ("wordpress", include_str!("templates/wordpress.toml")),
    ("n8n", include_str!("templates/n8n.toml")),
    ("open-webui", include_str!("templates/open-webui.toml")),
    ("ollama", include_str!("templates/ollama.toml")),
    ("litellm", include_str!("templates/litellm.toml")),
    ("flowise", include_str!("templates/flowise.toml")),
    ("vaultwarden", include_str!("templates/vaultwarden.toml")),
    ("ghost", include_str!("templates/ghost.toml")),
    ("pocketbase", include_str!("templates/pocketbase.toml")),
    ("directus", include_str!("templates/directus.toml")),
    ("strapi", include_str!("templates/strapi.toml")),
    ("umami", include_str!("templates/umami.toml")),
    ("plausible", include_str!("templates/plausible.toml")),
    ("matomo", include_str!("templates/matomo.toml")),
    ("gitea", include_str!("templates/gitea.toml")),
    ("uptime-kuma", include_str!("templates/uptime-kuma.toml")),
    ("syncthing", include_str!("templates/syncthing.toml")),
    ("navidrome", include_str!("templates/navidrome.toml")),
    (
        "paperless-ngx",
        include_str!("templates/paperless-ngx.toml"),
    ),
    ("grafana", include_str!("templates/grafana.toml")),
    ("stirling-pdf", include_str!("templates/stirling-pdf.toml")),
];

/// Length of generated secrets (alphanumeric, ~190 bits).
pub const SECRET_LEN: usize = 32;
/// Password bounds for `password` fields.
pub const MIN_PASSWORD_LEN: usize = 8;
pub const MAX_PASSWORD_LEN: usize = 128;
/// Upper bound for free-text values.
const MAX_TEXT_LEN: usize = 200;
/// Most addresses a `hosts` field accepts.
const MAX_HOSTS: usize = 10;

/// How a field's value is chosen and checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    /// A published host port, 1–65535.
    Port,
    /// Free text (one line).
    Text,
    /// A login name: letters, digits, `.`, `_` and `-`.
    Username,
    /// A password the user sets and sees (stored encrypted).
    Password,
    /// Generated on the server, never shown (stored encrypted).
    Secret,
    /// A single host name or IP address (no spaces).
    Host,
    /// One or more host names / IP addresses, separated by spaces or commas.
    Hosts,
    /// An IANA time zone name such as `Asia/Jakarta`.
    Timezone,
}

/// Optional encoding for generated `secret` fields when an app requires a
/// specific length or format (for example 64 hex characters or 32
/// base64-encoded bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SecretFormat {
    /// 32 random alphanumeric characters (~190 bits). Safe in URLs and configs.
    #[default]
    #[serde(rename = "alphanumeric")]
    Alphanumeric,
    /// 64 random alphanumeric characters (~380 bits).
    #[serde(rename = "alphanumeric64")]
    Alphanumeric64,
    /// 32 random bytes encoded as 64 lowercase hex characters.
    #[serde(rename = "hex64")]
    Hex64,
    /// 32 random bytes encoded as standard Base64 (44 characters).
    #[serde(rename = "base64-32")]
    Base64_32,
}

impl FieldKind {
    /// Values of these kinds are encrypted at rest and masked in responses.
    pub fn is_secret(self) -> bool {
        matches!(self, FieldKind::Password | FieldKind::Secret)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Field {
    /// Environment key the Compose file reads as `${KEY}`.
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub help: String,
    /// A hint for the install form: `hostname` (the address the browser is
    /// using) or `timezone` (the browser's time zone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefill: Option<String>,
    /// Encoding for generated `secret` fields. Omitted from the JSON API.
    #[serde(default, skip_serializing)]
    pub format: Option<SecretFormat>,
}

/// Where the app's web page is, for the "Open" button.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OpenLink {
    /// Key of the `port` field that serves the web page.
    pub port: String,
    #[serde(default = "default_path")]
    pub path: String,
}

fn default_path() -> String {
    "/".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ComposeSource {
    text: String,
}

/// One catalog entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub category: String,
    pub summary: String,
    pub description: String,
    pub website: String,
    /// Tile colour (`#rrggbb`) and two-letter monogram for the app's tile.
    pub color: String,
    pub monogram: String,
    /// Every image the Compose file uses; downloaded before the first start.
    pub images: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<OpenLink>,
    #[serde(default)]
    pub fields: Vec<Field>,
    #[serde(rename(serialize = "compose"))]
    compose: ComposeSource,
}

impl Template {
    /// The Compose file as installed (settings stay `${KEY}` references).
    pub fn compose(&self) -> &str {
        self.compose.text.trim_start_matches('\n')
    }

    /// JSON shape served by `GET /api/apps/catalog`.
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "compose".into(),
                serde_json::Value::String(self.compose().to_string()),
            );
        }
        value
    }
}

/// One rendered environment entry for the app's `.env` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEnv {
    pub key: String,
    pub value: String,
    pub secret: bool,
}

/// What an install writes: the Compose text and its environment.
#[derive(Debug, Clone)]
pub struct Rendered {
    pub compose: String,
    pub env: Vec<RenderedEnv>,
}

/// All templates, parsed once. Parse errors are programming errors and are
/// caught by the tests, so a broken template is skipped rather than taking
/// the server down.
pub fn templates() -> &'static [Template] {
    static CATALOG: OnceLock<Vec<Template>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        SOURCES
            .iter()
            .filter_map(|(id, source)| match parse(id, source) {
                Ok(template) => Some(template),
                Err(error) => {
                    tracing::error!(template = %id, %error, "skipping broken catalog template");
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

/// Check the install form against the template and produce the `.env`
/// entries. `values` holds what the user entered, by field key; secrets are
/// generated here and anything sent for them is ignored.
pub fn render(template: &Template, values: &BTreeMap<String, String>) -> Result<Rendered, String> {
    let known: BTreeSet<&str> = template.fields.iter().map(|f| f.key.as_str()).collect();
    if let Some(unknown) = values.keys().find(|key| !known.contains(key.as_str())) {
        return Err(format!("{} has no setting called {unknown}", template.name));
    }

    let mut env = Vec::with_capacity(template.fields.len());
    let mut ports: BTreeMap<u16, &str> = BTreeMap::new();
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
            let value = check_value(field, raw)?;
            if field.kind == FieldKind::Port {
                let port: u16 = value.parse().unwrap_or(0);
                if let Some(other) = ports.insert(port, field.label.as_str()) {
                    return Err(format!(
                        "{} and {} can't both use port {port}",
                        other, field.label
                    ));
                }
            }
            value
        };
        env.push(RenderedEnv {
            key: field.key.clone(),
            value,
            secret: field.kind.is_secret(),
        });
    }

    Ok(Rendered {
        compose: template.compose().to_string(),
        env,
    })
}

/// Validate and normalise one user-entered value.
pub fn check_value(field: &Field, raw: &str) -> Result<String, String> {
    let label = &field.label;
    if raw.chars().any(char::is_control) {
        return Err(format!("{label} must be one line of text"));
    }
    match field.kind {
        FieldKind::Port => {
            let port: u32 = raw
                .trim()
                .parse()
                .map_err(|_| format!("{label} must be a number from 1 to 65535"))?;
            if !(1..=65535).contains(&port) {
                return Err(format!("{label} must be a number from 1 to 65535"));
            }
            Ok(port.to_string())
        }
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
        FieldKind::Host => {
            let host = raw.trim();
            if host.is_empty() {
                return Err(format!("{label} is required"));
            }
            if !valid_host(host) {
                return Err(format!(
                    "{label}: '{host}' is not a host name or IP address"
                ));
            }
            Ok(host.to_string())
        }
        FieldKind::Hosts => {
            let hosts: Vec<&str> = raw
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|part| !part.is_empty())
                .collect();
            if hosts.is_empty() {
                return Err(format!("{label} is required"));
            }
            if hosts.len() > MAX_HOSTS {
                return Err(format!("{label} accepts at most {MAX_HOSTS} addresses"));
            }
            for host in &hosts {
                if !valid_host(host) {
                    return Err(format!(
                        "{label}: '{host}' is not a host name or IP address"
                    ));
                }
            }
            Ok(hosts.join(" "))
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

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

/// A random alphanumeric secret. Alphanumeric keeps it safe inside URLs and
/// config files of the apps that receive it.
pub fn generate_secret() -> String {
    generate_secret_with(SecretFormat::Alphanumeric)
}

/// Generate a secret in the requested encoding.
pub fn generate_secret_with(format: SecretFormat) -> String {
    let mut rng = rand::rng();
    match format {
        SecretFormat::Alphanumeric => (&mut rng)
            .sample_iter(&Alphanumeric)
            .take(SECRET_LEN)
            .map(char::from)
            .collect(),
        SecretFormat::Alphanumeric64 => (&mut rng)
            .sample_iter(&Alphanumeric)
            .take(64)
            .map(char::from)
            .collect(),
        SecretFormat::Hex64 => {
            let mut bytes = [0u8; 32];
            rng.fill(&mut bytes);
            hex::encode(bytes)
        }
        SecretFormat::Base64_32 => {
            let mut bytes = [0u8; 32];
            rng.fill(&mut bytes);
            BASE64.encode(bytes)
        }
    }
}

/// `${KEY}` / `${KEY:-x}` references in a Compose text (for the tests and the
/// field/compose consistency check).
pub fn referenced_keys(compose: &str) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let mut rest = compose;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        if end > 0 {
            keys.insert(after[..end].to_string());
        }
        rest = &after[end..];
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::compose::check_compose_text;

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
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
        }
    }

    #[test]
    fn templates_pass_the_compose_precheck() {
        for template in templates() {
            check_compose_text(template.compose(), &template.id)
                .unwrap_or_else(|e| panic!("{}: {e}", template.id));
        }
    }

    #[test]
    fn fields_and_compose_agree() {
        for template in templates() {
            let fields: BTreeSet<String> = template.fields.iter().map(|f| f.key.clone()).collect();
            assert_eq!(
                fields.len(),
                template.fields.len(),
                "{}: duplicate field",
                template.id
            );
            let used = referenced_keys(template.compose());
            assert_eq!(
                fields, used,
                "{}: fields vs ${{KEY}} references",
                template.id
            );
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
                if field.kind != FieldKind::Secret && field.kind != FieldKind::Password {
                    // Every visible field except passwords needs a usable default
                    // or a prefill, so "Install" works without typing.
                    assert!(
                        !field.default.is_empty() || field.prefill.is_some(),
                        "{}: {} has no default",
                        template.id,
                        field.key
                    );
                }
                if let Some(prefill) = &field.prefill {
                    assert!(matches!(prefill.as_str(), "hostname" | "timezone"));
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
            if let Some(open) = &template.open {
                let field = template.fields.iter().find(|f| f.key == open.port);
                assert!(
                    field.is_some_and(|f| f.kind == FieldKind::Port),
                    "{}: open.port must name a port field",
                    template.id
                );
            }
        }
    }

    #[test]
    fn images_list_matches_compose() {
        for template in templates() {
            let in_compose: BTreeSet<String> = template
                .compose()
                .lines()
                .filter_map(|line| line.trim().strip_prefix("image:"))
                .map(|image| image.trim().to_string())
                .collect();
            let listed: BTreeSet<String> = template.images.iter().cloned().collect();
            assert_eq!(in_compose, listed, "{}", template.id);
            for image in &template.images {
                assert!(
                    image.contains(':') && !image.ends_with(':'),
                    "{}: pin a tag for {image}",
                    template.id
                );
            }
        }
    }

    #[test]
    fn templates_use_named_volumes_only() {
        // Catalog apps must not need anything the sandbox policy forbids or
        // that depends on the host layout.
        for template in templates() {
            for line in template.compose().lines() {
                let line = line.trim();
                if let Some(mount) = line.strip_prefix("- ") {
                    let source = mount.split(':').next().unwrap_or("");
                    assert!(
                        !source.starts_with('/')
                            && !source.starts_with('.')
                            && !source.starts_with('~'),
                        "{}: bind mount '{mount}'",
                        template.id
                    );
                }
                for forbidden in ["privileged", "network_mode", "devices", "cap_add", "pid:"] {
                    assert!(!line.starts_with(forbidden), "{}: {line}", template.id);
                }
            }
        }
    }

    #[test]
    fn render_fills_defaults_and_generates_secrets() {
        let template = find("nextcloud").unwrap();
        let rendered = render(
            template,
            &values(&[
                ("ADMIN_PASSWORD", "correct horse"),
                ("TRUSTED_DOMAINS", "nas.local, 192.168.1.5"),
            ]),
        )
        .unwrap();
        let env: BTreeMap<&str, &RenderedEnv> =
            rendered.env.iter().map(|e| (e.key.as_str(), e)).collect();
        assert_eq!(env["HTTP_PORT"].value, "8080");
        assert_eq!(env["ADMIN_USER"].value, "admin");
        assert_eq!(env["TRUSTED_DOMAINS"].value, "nas.local 192.168.1.5");
        assert!(env["ADMIN_PASSWORD"].secret);
        assert_eq!(env["DB_PASSWORD"].value.len(), SECRET_LEN);
        assert!(env["DB_PASSWORD"].secret);
        assert_ne!(env["DB_PASSWORD"].value, env["DB_ROOT_PASSWORD"].value);
        assert!(!env["HTTP_PORT"].secret);
        assert!(rendered.compose.contains("${DB_PASSWORD}"));
    }

    #[test]
    fn render_ignores_values_sent_for_secrets() {
        let template = find("wordpress").unwrap();
        let rendered = render(template, &values(&[("DB_PASSWORD", "chosen")])).unwrap();
        let db = rendered
            .env
            .iter()
            .find(|e| e.key == "DB_PASSWORD")
            .unwrap();
        assert_ne!(db.value, "chosen");
    }

    #[test]
    fn render_rejects_bad_input() {
        let nextcloud = find("nextcloud").unwrap();
        let ok = [
            ("ADMIN_PASSWORD", "long enough"),
            ("TRUSTED_DOMAINS", "nas"),
        ];
        let with = |extra: (&str, &str)| {
            let mut v = values(&ok);
            v.insert(extra.0.to_string(), extra.1.to_string());
            render(nextcloud, &v)
        };
        assert!(with(("HTTP_PORT", "0")).is_err());
        assert!(with(("HTTP_PORT", "70000")).is_err());
        assert!(with(("HTTP_PORT", "80a")).is_err());
        assert!(with(("ADMIN_USER", "bad name")).is_err());
        assert!(with(("ADMIN_USER", "-admin")).is_err());
        assert!(with(("ADMIN_PASSWORD", "short")).is_err());
        assert!(with(("ADMIN_PASSWORD", "two\nlines!")).is_err());
        assert!(with(("TRUSTED_DOMAINS", "nas/evil")).is_err());
        assert!(with(("NOPE", "1")).is_err());
        // Password is required: there is no default.
        assert!(render(nextcloud, &values(&[("TRUSTED_DOMAINS", "nas")])).is_err());

        let syncthing = find("syncthing").unwrap();
        let clash = render(
            syncthing,
            &values(&[("HTTP_PORT", "9000"), ("SYNC_PORT", "9000")]),
        );
        assert!(clash.unwrap_err().contains("port 9000"));

        let paperless = find("paperless-ngx").unwrap();
        let bad_tz = render(
            paperless,
            &values(&[
                ("ADMIN_PASSWORD", "long enough"),
                ("TIME_ZONE", "Asia/Jakarta; rm"),
            ]),
        );
        assert!(bad_tz.is_err());
        let good_tz = render(
            paperless,
            &values(&[
                ("ADMIN_PASSWORD", "long enough"),
                ("TIME_ZONE", "Asia/Jakarta"),
            ]),
        );
        assert!(good_tz.is_ok());
    }

    #[test]
    fn referenced_keys_finds_interpolations() {
        let keys = referenced_keys("a: ${ONE}\nb: \"${TWO:-x}:80\"\nc: $$literal\n");
        assert_eq!(keys, BTreeSet::from(["ONE".to_string(), "TWO".to_string()]));
    }

    #[test]
    fn catalog_json_has_compose_and_no_internal_shape() {
        let json = find("jellyfin").unwrap().to_json();
        assert!(json["compose"].as_str().unwrap().starts_with("services:"));
        assert_eq!(json["open"]["port"], "HTTP_PORT");
        assert_eq!(json["fields"][0]["kind"], "port");
        // Secret formatting is server-only and omitted from the JSON API.
        let umami = find("umami").unwrap().to_json();
        for field in umami["fields"].as_array().unwrap() {
            assert!(field.get("format").is_none());
        }
    }

    #[test]
    fn host_field_accepts_single_host_and_rejects_spaces() {
        let n8n = find("n8n").unwrap();
        assert!(render(n8n, &values(&[("SITE_HOST", "nas.local")])).is_ok());
        assert!(render(n8n, &values(&[("SITE_HOST", "192.0.2.10")])).is_ok());
        assert!(render(n8n, &values(&[("SITE_HOST", "[fd00::1]")])).is_ok());
        assert!(render(n8n, &values(&[("SITE_HOST", "nas.local 192.0.2.10")])).is_err());
        assert!(render(n8n, &values(&[("SITE_HOST", "nas.local,192.0.2.10")])).is_err());
        assert!(render(n8n, &values(&[("SITE_HOST", "nas/evil")])).is_err());
    }

    #[test]
    fn secret_formats_produce_expected_encodings() {
        let umami = find("umami").unwrap();
        let rendered = render(umami, &BTreeMap::new()).unwrap();
        let env: BTreeMap<&str, &RenderedEnv> =
            rendered.env.iter().map(|e| (e.key.as_str(), e)).collect();
        let key = &env["TWO_FACTOR_KEY"].value;
        assert_eq!(key.len(), 64);
        assert!(key
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert!(env["TWO_FACTOR_KEY"].secret);

        let plausible = find("plausible").unwrap();
        let rendered = render(plausible, &BTreeMap::new()).unwrap();
        let env: BTreeMap<&str, &RenderedEnv> =
            rendered.env.iter().map(|e| (e.key.as_str(), e)).collect();
        assert_eq!(env["SECRET_KEY_BASE"].value.len(), 64);
        assert!(env["SECRET_KEY_BASE"]
            .value
            .chars()
            .all(|c| c.is_ascii_alphanumeric()));
        let decoded = BASE64
            .decode(&env["TOTP_VAULT_KEY"].value)
            .expect("valid base64");
        assert_eq!(decoded.len(), 32);
    }

    #[test]
    fn default_ports_are_unique_across_catalog() {
        let mut seen: BTreeMap<u16, (&str, &str)> = BTreeMap::new();
        for template in templates() {
            for field in &template.fields {
                if field.kind == FieldKind::Port {
                    let port: u16 = field.default.parse().unwrap_or_else(|e| {
                        panic!(
                            "{}.{}: bad default port '{}': {e}",
                            template.id, field.key, field.default
                        )
                    });
                    if let Some((other_id, other_key)) =
                        seen.insert(port, (&template.id, &field.key))
                    {
                        panic!(
                            "default port {port} used by both {other_id}.{other_key} and {}.{}",
                            template.id, field.key
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn nine_router_template_renders_with_password_and_secret() {
        let router = find("9router").unwrap();
        let rendered = render(router, &values(&[("INITIAL_PASSWORD", "correct horse")])).unwrap();
        let env: BTreeMap<&str, &RenderedEnv> =
            rendered.env.iter().map(|e| (e.key.as_str(), e)).collect();
        assert_eq!(env["HTTP_PORT"].value, "20128");
        assert_eq!(env["INITIAL_PASSWORD"].value, "correct horse");
        assert!(env["INITIAL_PASSWORD"].secret);
        assert_eq!(env["JWT_SECRET"].value.len(), SECRET_LEN);
        assert!(env["JWT_SECRET"].secret);
    }

    /// Renders every template the way an install does, writes `compose.yaml`
    /// and `.env` and runs the real `docker compose config` + the worker's
    /// sandbox policy on the result. Needs the Docker CLI with Compose v2 (no
    /// daemon): `cargo test --lib catalog -- --ignored`. Set
    /// `RAST_CATALOG_STAGE=/some/dir` to keep the staged apps for `docker
    /// compose up` smoke tests.
    #[test]
    #[ignore = "needs the docker CLI with compose v2"]
    fn templates_validate_with_docker_compose() {
        use crate::api::apps::quote_env_value;
        use crate::docker::compose::validate_normalized_config;

        let stage = std::env::var_os("RAST_CATALOG_STAGE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::env::temp_dir().join(format!("rast-catalog-{}", std::process::id()))
            });
        for template in templates() {
            let mut form = BTreeMap::new();
            for field in &template.fields {
                match field.kind {
                    FieldKind::Password => {
                        form.insert(field.key.clone(), "pa$word \"quoted\" #1".to_string());
                    }
                    FieldKind::Host => {
                        form.insert(field.key.clone(), "localhost".to_string());
                    }
                    FieldKind::Hosts => {
                        form.insert(field.key.clone(), "localhost 127.0.0.1".to_string());
                    }
                    _ => {}
                }
            }
            let rendered = render(template, &form).unwrap();
            let app_dir = stage.join("apps").join(&template.id);
            std::fs::create_dir_all(&app_dir).unwrap();
            std::fs::write(app_dir.join("compose.yaml"), &rendered.compose).unwrap();
            let env: String = rendered
                .env
                .iter()
                .map(|e| format!("{}={}\n", e.key, quote_env_value(&e.value)))
                .collect();
            std::fs::write(app_dir.join(".env"), env).unwrap();
            let output = std::process::Command::new("docker")
                .args(["compose", "-p", &format!("rast-{}", template.id), "-f"])
                .arg(app_dir.join("compose.yaml"))
                .arg("--project-directory")
                .arg(&app_dir)
                .arg("--env-file")
                .arg(app_dir.join(".env"))
                .args(["config", "--format", "json"])
                .output()
                .expect("docker CLI");
            assert!(
                output.status.success(),
                "{}: {}",
                template.id,
                String::from_utf8_lossy(&output.stderr)
            );
            let config: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            validate_normalized_config(&config, &app_dir)
                .unwrap_or_else(|e| panic!("{}: {e}", template.id));
            // Passwords reach the container exactly as typed. `config` prints
            // a Compose file, so it shows a literal `$` as `$$`.
            if let Some(field) = template
                .fields
                .iter()
                .find(|f| f.kind == FieldKind::Password)
            {
                let text = config.to_string();
                assert!(
                    text.contains(r#"pa$$word \"quoted\" #1"#),
                    "{}: {} mangled",
                    template.id,
                    field.key
                );
            }
        }
    }
}
