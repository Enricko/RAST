//! Web addresses of an app's own (`app.site` in its signed manifest;
//! `docs/APP-PACKAGES.md`).
//!
//! An app names one folder of its package and up to four addresses. At the
//! names an administrator chooses for them, RAST serves that folder's files
//! and nothing else: no sign-in, no cookies, no API, nothing of the app's
//! server. A page there has an origin apart from RAST's, so an app can run
//! what it does not trust (RAST Browser's web pages) without it reaching
//! RAST. What such a page needs of RAST, the app's window hands it.
//!
//! The names are answered by the web apps' listener
//! ([`crate::studio::domains`]), in RAST's server and in `rast domains`
//! alike: both read the chosen names and the installed version from the
//! database.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Component, Path as FilePath, PathBuf},
    time::UNIX_EPOCH,
};

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::{proxy, App};
use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, AuthUser, ClientIp},
    config::Config,
    db::{get_setting, set_setting},
    error::{AppError, AppResult},
    packages::{manifest::AppSpec, store},
    state::AppState,
    studio::domains,
};

/// Everyone's windows of the app follow a change of its addresses: `{app}`.
pub const EVENT: &str = "app.site";
/// `apps.site.<app id>`: `{"<address>": "<name>"}`.
const KEY: &str = "apps.site.";

fn key(app_id: &str) -> String {
    format!("{KEY}{app_id}")
}

/// The names chosen for an app's addresses.
async fn chosen(pool: &SqlitePool, app_id: &str) -> BTreeMap<String, String> {
    get_setting(pool, &key(app_id))
        .await
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// The installed app packages with addresses of their own: the app's name,
/// what its manifest says, and the installed version's folder.
async fn with_sites(pool: &SqlitePool) -> AppResult<Vec<(String, AppSpec, PathBuf, String)>> {
    let packages = store::packages(pool).await?;
    let mut out: Vec<(String, AppSpec, PathBuf, String)> = Vec::new();
    for package in packages {
        let Some(default) = package.default_version.as_deref() else {
            continue;
        };
        // App packages come from the official catalog only (as the app host
        // reads them).
        if package.source != "official" {
            continue;
        }
        let Some(row) = store::versions(pool, Some(&package.id))
            .await?
            .into_iter()
            .find(|row| row.version == default)
        else {
            continue;
        };
        let Some(spec) = row.manifest.app.clone().filter(|app| app.site.is_some()) else {
            continue;
        };
        if out.iter().any(|(_, other, ..)| other.id == spec.id) {
            continue;
        }
        let stamp = format!("{}-{}", row.version, row.revision);
        out.push((
            row.manifest.name.clone(),
            spec,
            PathBuf::from(&row.install_path),
            stamp,
        ));
    }
    Ok(out)
}

/// An app's folder of public files, found by one of its names.
pub struct Site {
    folder: PathBuf,
    /// The installed version, for `ETag`.
    stamp: String,
}

/// The app at `host`, when an installed app has that name.
pub async fn find(pool: &SqlitePool, host: &str) -> AppResult<Option<Site>> {
    for (_, spec, root, stamp) in with_sites(pool).await? {
        let Some(site) = &spec.site else { continue };
        let names = chosen(pool, &spec.id).await;
        let here = site
            .addresses
            .iter()
            .any(|address| names.get(&address.name).is_some_and(|name| name == host));
        if here {
            return Ok(Some(Site {
                folder: root.join(&site.folder),
                stamp,
            }));
        }
    }
    Ok(None)
}

/// The installed app that has `host`, for the refusal another one gets.
pub async fn owner(pool: &SqlitePool, host: &str) -> AppResult<Option<String>> {
    for (name, spec, ..) in with_sites(pool).await? {
        if chosen(pool, &spec.id).await.values().any(|it| it == host) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------- serving

/// A name on this computer alone: browsers take it as secure without HTTPS.
fn is_local_name(host: &str) -> bool {
    host.ends_with(".localhost")
}

/// Answer a request at one of an app's names with a file of its folder.
/// `proto` is how the visitor came, as far as RAST knows.
pub async fn serve(
    config: &Config,
    site: &Site,
    host: &str,
    proto: Option<&str>,
    request: Request,
) -> Response {
    if proto == Some("http") && !is_local_name(host) {
        // The pages need HTTPS (service workers, WebCrypto).
        let rest = request
            .uri()
            .path_and_query()
            .map_or("/", |rest| rest.as_str());
        return Redirect::temporary(&format!("https://{host}{rest}")).into_response();
    }
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    let missing = || (StatusCode::NOT_FOUND, "not found").into_response();
    let Some(relative) = relative_path(request.uri()) else {
        return missing();
    };
    let versioned = names_its_version(request.uri());
    let Ok(root) = tokio::fs::canonicalize(&site.folder).await else {
        return missing();
    };
    let Ok(file) = tokio::fs::canonicalize(root.join(relative)).await else {
        return missing();
    };
    if !file.starts_with(&root) {
        return missing();
    }
    let Ok(opened) = tokio::fs::File::open(&file).await else {
        return missing();
    };
    let Ok(meta) = opened.metadata().await else {
        return missing();
    };
    if !meta.is_file() {
        return missing();
    }
    let changed = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs());
    let tag = format!("\"{}-{:x}-{changed:x}\"", site.stamp, meta.len());
    let fresh = asks_for(request.headers(), &tag);
    let mut response = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else if request.method() == Method::HEAD {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from_stream(
            tokio_util::io::ReaderStream::with_capacity(opened, 256 * 1024),
        ))
    };
    let headers = response.headers_mut();
    if !fresh {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(proxy::media_type(&file)),
        );
        headers.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(match versioned {
            true => "public, max-age=86400, immutable",
            // An update changes the file under the same address: asked for
            // again each time, and "not modified" until then.
            false => "no-cache",
        }),
    );
    if let Ok(tag) = HeaderValue::from_str(&tag) {
        headers.insert(header::ETAG, tag);
    }
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        // A process of its own where the browser can: a page that crashes
        // or runs away there leaves RAST's running.
        ("origin-agent-cluster", "?1"),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    if let Ok(policy) = HeaderValue::from_str(&framed_by(rast_origin(config).as_deref(), host)) {
        headers.insert(header::CONTENT_SECURITY_POLICY, policy);
    }
    response
}

/// The file a path names below the folder; `/` is `index.html`.
fn relative_path(uri: &Uri) -> Option<PathBuf> {
    let path = percent_encoding::percent_decode_str(uri.path().trim_start_matches('/'))
        .decode_utf8()
        .ok()?;
    let path = if path.is_empty() {
        "index.html"
    } else {
        path.as_ref()
    };
    let relative = FilePath::new(path);
    relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
        .then(|| relative.to_path_buf())
}

/// Whether the app's page asked for a file of one build (`?v=…`): another
/// build asks at another address, so the browser may keep this one.
fn names_its_version(uri: &Uri) -> bool {
    uri.query().is_some_and(|query| {
        query
            .split('&')
            .any(|one| one.len() > 2 && one.starts_with("v="))
    })
}

/// Whether the browser has this version of the file.
fn asks_for(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|one| one.trim().trim_start_matches("W/") == tag)
}

/// The origin people open RAST at (`public_url`).
fn rast_origin(config: &Config) -> Option<String> {
    let url: Uri = config.public_url.as_deref()?.parse().ok()?;
    Some(format!("{}://{}", url.scheme_str()?, url.authority()?))
}

/// Only RAST's own page (and the app's pages themselves) may show an address
/// in a frame: whoever does could pass for the app's window. RAST opened on
/// this computer itself has any port.
fn framed_by(rast: Option<&str>, host: &str) -> String {
    let mut policy = String::from("frame-ancestors 'self'");
    if let Some(rast) = rast {
        policy.push(' ');
        policy.push_str(rast);
    }
    if is_local_name(host) {
        policy.push_str(" http://localhost:* http://*.localhost:* http://127.0.0.1:*");
    }
    policy
}

// ---------------------------------------------------------------- the API

/// Where people open a name: HTTPS, except on this computer itself.
fn url(name: &str, apps_bind: Option<SocketAddr>) -> String {
    match apps_bind {
        Some(bind) if is_local_name(name) => format!("http://{name}:{}", bind.port()),
        _ => format!("https://{name}"),
    }
}

/// The app, when it has addresses and the account may open it.
async fn the_app(
    state: &AppState,
    user: &AuthUser,
    app_id: &str,
) -> AppResult<std::sync::Arc<App>> {
    let missing = || AppError::NotFound("app not found");
    let app = state
        .apps
        .get(app_id)
        .filter(|app| app.spec.site.is_some())
        .ok_or_else(missing)?;
    if !proxy::may_open(state, user, &app).await? {
        return Err(missing());
    }
    Ok(app)
}

/// An app's addresses: the names chosen for them, and where RAST has to be
/// open to show them. Null for an app without any.
pub async fn addresses(state: &AppState, app: &App) -> Value {
    let Some(site) = &app.spec.site else {
        return Value::Null;
    };
    let names = chosen(&state.db, &app.app_id).await;
    let addresses: Vec<Value> = site
        .addresses
        .iter()
        .map(|address| {
            let name = names.get(&address.name);
            json!({
                "name": address.name,
                "title": address.title,
                "host": name,
                "url": name.map(|name| url(name, state.config.apps_bind)),
            })
        })
        .collect();
    json!({
        "addresses": addresses,
        // Only RAST opened here may show them in a frame.
        "rast": rast_origin(&state.config),
    })
}

async fn view(state: &AppState, app: &App, admin: bool) -> Value {
    let mut out = addresses(state, app).await;
    if admin {
        // What an administrator chooses from: names under the domain the
        // web apps get theirs from, when there is one.
        out["setup"] = json!({
            "base": domains::base_domain(&state.db).await,
            "listening": state.config.apps_bind.is_some(),
        });
    }
    out
}

/// GET /api/appsites/{app}: the app's addresses.
pub async fn get(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
) -> AppResult<Json<Value>> {
    let app = the_app(&state, &user, &app_id).await?;
    Ok(Json(view(&state, &app, user.is_admin()).await))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// By the address's name in the manifest: the name to open it at, or
    /// null to give it up. Addresses left out stay as they are.
    addresses: BTreeMap<String, Option<String>>,
}

/// PUT /api/appsites/{app}: choose the names (administrators).
pub async fn put(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(app_id): Path<String>,
    Json(change): Json<Change>,
) -> AppResult<Json<Value>> {
    let app = the_app(&state, &admin.0, &app_id).await?;
    let names = update(&state, &app, change.addresses).await?;
    let said = match names.is_empty() {
        true => "none".to_string(),
        false => names
            .iter()
            .map(|(address, name)| format!("{address}: {name}"))
            .collect::<Vec<_>>()
            .join(", "),
    };
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("app.site")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("app", app.app_id.clone())
            .detail(&said)
            .success(),
    )
    .await;
    state.events.publish(EVENT, json!({ "app": app.app_id }));
    Ok(Json(view(&state, &app, true).await))
}

async fn update(
    state: &AppState,
    app: &App,
    changes: BTreeMap<String, Option<String>>,
) -> AppResult<BTreeMap<String, String>> {
    let known: Vec<&str> = app
        .spec
        .site
        .iter()
        .flat_map(|site| &site.addresses)
        .map(|address| address.name.as_str())
        .collect();
    let mut names = chosen(&state.db, &app.app_id).await;
    // Addresses an earlier version had.
    names.retain(|address, _| known.contains(&address.as_str()));
    let before = names.clone();
    for (address, name) in changes {
        if !known.contains(&address.as_str()) {
            return Err(AppError::bad_request(format!(
                "{} has no address called {address:?}",
                app.name
            )));
        }
        match name {
            Some(name) => names.insert(address, domains::clean_domain(&name)?),
            None => names.remove(&address),
        };
    }
    for (address, name) in &names {
        if names.iter().any(|(it, at)| it != address && at == name) {
            return Err(AppError::conflict(format!(
                "each address needs a name of its own; {name} is there twice"
            )));
        }
        if before.values().any(|it| it == name) {
            continue; // this app's already
        }
        if rast_origin(&state.config).is_none() && !is_local_name(name) {
            return Err(AppError::conflict(
                "RAST's own address comes first: set public_url in rast.toml and restart RAST, \
                 so that only RAST's page can show this one",
            ));
        }
        if let Some(other) = owner(&state.db, name).await? {
            return Err(AppError::conflict(format!("{name} belongs to {other}")));
        }
        domains::refuse_taken(state, name).await?;
    }
    let text = serde_json::to_string(&names).map_err(|e| AppError::internal(e.to_string()))?;
    set_setting(&state.db, &key(&app.app_id), &text).await?;
    Ok(names)
}

/// POST /api/appsites/{app}/check: follow the names the way visitors do and
/// say where the way stops (administrators).
pub async fn check(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(app_id): Path<String>,
) -> AppResult<Json<Value>> {
    let app = the_app(&state, &admin.0, &app_id).await?;
    let mut found = Vec::new();
    for (address, name) in chosen(&state.db, &app.app_id).await {
        let (status, detail) = match is_local_name(&name) {
            true => (
                "live".to_string(),
                format!("{name} opens on this computer only."),
            ),
            false => domains::where_it_leads(&state, &name).await,
        };
        found.push(json!({
            "name": address, "host": name, "state": status, "detail": detail,
        }));
    }
    Ok(Json(json!({ "addresses": found })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(uri: &str) -> Option<String> {
        relative_path(&uri.parse().unwrap()).map(|path| path.to_string_lossy().into_owned())
    }

    #[test]
    fn paths_stay_below_the_folder() {
        assert_eq!(path("/").as_deref(), Some("index.html"));
        assert_eq!(path("/sw.js?v=2").as_deref(), Some("sw.js"));
        assert_eq!(path("/lib/a%20b.js").as_deref(), Some("lib/a b.js"));
        for bad in [
            "/../secret",
            "/lib/../../secret",
            "/%2e%2e/secret",
            "/lib/%2e%2e/%2e%2e/secret",
            "//../secret",
            "/%2fetc/passwd",
            "/%ff",
        ] {
            assert_eq!(path(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_file_of_one_build_is_kept() {
        let versioned = |uri: &str| names_its_version(&uri.parse().unwrap());
        assert!(versioned("/lib/a.js?v=1f2e") && versioned("/lib/a.js?x=1&v=2"));
        assert!(!versioned("/lib/a.js") && !versioned("/?v=") && !versioned("/?view=1"));
    }

    #[test]
    fn only_rast_shows_an_address_in_a_frame() {
        assert_eq!(
            framed_by(Some("https://rast.example.com"), "browser.example.com"),
            "frame-ancestors 'self' https://rast.example.com"
        );
        assert_eq!(
            framed_by(None, "browser.example.com"),
            "frame-ancestors 'self'"
        );
        assert_eq!(
            framed_by(None, "browser.localhost"),
            "frame-ancestors 'self' http://localhost:* http://*.localhost:* http://127.0.0.1:*"
        );
    }

    #[test]
    fn a_known_version_is_not_sent_again() {
        let headers = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_NONE_MATCH, value.parse().unwrap());
            headers
        };
        assert!(asks_for(&headers("\"a\""), "\"a\""));
        assert!(asks_for(&headers("\"x\", W/\"a\""), "\"a\""));
        assert!(!asks_for(&headers("\"b\""), "\"a\""));
        assert!(!asks_for(&HeaderMap::new(), "\"a\""));
    }

    #[test]
    fn names_open_with_https_except_on_this_computer() {
        let bind = Some("127.0.0.1:8722".parse().unwrap());
        assert_eq!(
            url("browser.example.com", bind),
            "https://browser.example.com"
        );
        assert_eq!(
            url("browser.localhost", bind),
            "http://browser.localhost:8722"
        );
    }
}
