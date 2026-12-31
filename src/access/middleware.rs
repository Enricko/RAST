//! Application-policy middleware.
//!
//! Runs after session authentication (the router mounts it so `require_auth`
//! executes first) and enforces the group application rules for non-admin
//! requests. Folder-level checks remain in the storage layer; this middleware
//! only blocks an application surface entirely (or write methods for a
//! read-only grant). Administrators bypass it and keep their existing role
//! checks.

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{access, auth::AuthUser, error::AppError, state::AppState};

/// API path prefixes mapped to the stable application ids.
pub fn app_for_path(path: &str) -> Option<&'static str> {
    if path == "/api/files"
        || path.starts_with("/api/files/")
        // Share links are File Station's (`crate::api::links`).
        || path == "/api/links"
        || path.starts_with("/api/links/")
    {
        Some("files")
    } else if path == "/api/monitor" || path.starts_with("/api/monitor/") {
        Some("monitor")
    } else if path == "/api/logs" || path.starts_with("/api/logs/") {
        Some("logs")
    } else if path == "/api/users"
        || path.starts_with("/api/users/")
        || path == "/api/shares"
        || path.starts_with("/api/shares/")
        || path == "/api/settings"
        || path.starts_with("/api/settings/")
        || path == "/api/groups"
        || path.starts_with("/api/groups/")
    {
        Some("controlpanel")
    } else if path == "/api/apps"
        || path.starts_with("/api/apps/")
        || path == "/api/docker"
        || path.starts_with("/api/docker/")
    {
        Some("applications")
    } else if path == "/api/backups" || path.starts_with("/api/backups/") {
        Some("backup")
    } else if path == "/api/terminal" || path.starts_with("/api/terminal/") {
        Some("terminal")
    } else if path == "/api/circuit-studio" || path.starts_with("/api/circuit-studio/") {
        Some(crate::circuit::APP_ID)
    } else if path == "/api/code"
        || path.starts_with("/api/code/")
        || crate::codeserver::proxy::is_code_path(path)
    {
        Some(crate::codeserver::APP_ID)
    } else if path == "/api/android" || path.starts_with("/api/android/") {
        Some(crate::codeserver::PHONE.app_id)
    } else if path == "/api/mysql" || path.starts_with("/api/mysql/") {
        Some(crate::codeserver::MYSQL.app_id)
    } else if path == "/api/phpmyadmin"
        || path.starts_with("/api/phpmyadmin/")
        || crate::codeserver::proxy::is_phpmyadmin_path(path)
    {
        Some(crate::codeserver::PHPMYADMIN.app_id)
    } else if path == "/api/dbstudio" || path.starts_with("/api/dbstudio/") {
        // RAST DB Studio for the account's own databases: the package's app.
        Some(crate::codeserver::DB_STUDIO.app_id)
    } else if path == "/api/rast-code" || path.starts_with("/api/rast-code/") {
        // The server side of the account's RAST Code: the package's app.
        Some(crate::codeserver::EDITOR.app_id)
    } else if path == "/api/ai" || path.starts_with("/api/ai/") {
        Some("agent")
    } else if path == "/api/mail" || path.starts_with("/api/mail/") {
        Some("mail")
    } else {
        None
    }
}

/// Reject the request when group policy denies the application (or when a
/// read-only grant attempts a mutation).
pub async fn enforce_app_policy(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(user) = request.extensions().get::<AuthUser>().cloned() else {
        // Authentication middleware has not run (misconfigured stack); leave
        // the request to the existing auth layer which returns a 401.
        return next.run(request).await;
    };
    let Some(app_id) = app_for_path(request.uri().path()) else {
        return next.run(request).await;
    };
    // An app uninstalled in App Center is closed for everyone.
    if !access::app_installed(&state.db, app_id).await {
        return AppError::Forbidden(
            "this application is not installed; install it from App Center",
        )
        .into_response();
    }
    if user.is_admin() {
        return next.run(request).await;
    }
    match access::app_access(&state.db, &user, app_id).await {
        Ok(grant) if grant.allowed => {
            if grant.read_only && !matches!(request.method().as_str(), "GET" | "HEAD" | "OPTIONS") {
                return AppError::Forbidden(
                    "read-only access: this action requires an administrator",
                )
                .into_response();
            }
            next.run(request).await
        }
        Ok(_) => AppError::Forbidden("access denied by group policy").into_response(),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::app_for_path;

    /// Routes no app's rule decides about, and who does instead. A route that
    /// is neither here nor in [`app_for_path`] was forgotten, as `/api/links`
    /// was: its app stays open to accounts it is closed to.
    const DECIDED_ELSEWHERE: &[(&str, &str)] = &[
        ("/api/access", "the account's own rights"),
        ("/api/alerts", "administrators only"),
        ("/api/appearance", "the account's own desktop"),
        ("/api/appfiles", "asks about the app whose window it is"),
        (
            "/api/appsites",
            "asks about the app; changing it is for administrators",
        ),
        (
            "/api/appguests",
            "asks about the app; changing it is for administrators",
        ),
        ("/api/appweb", "public: the key in the address"),
        ("/api/auth", "the account's own sign-in"),
        ("/api/bootstrap", "public: the sign-in page"),
        ("/api/cli", "what the account's own commands ask it"),
        ("/api/desktop", "the account's own windows"),
        (
            "/api/domains",
            "every account: a ticket for a domain made for accounts",
        ),
        ("/api/events", "asks for every event (access::event_app)"),
        ("/api/fonts", "every account"),
        ("/api/hardware", "administrators only"),
        ("/api/jobs", "the account's own jobs"),
        ("/api/network", "administrators only"),
        ("/api/notifications", "the account's own"),
        ("/api/overload", "administrators only"),
        ("/api/packages", "asks about App Center itself"),
        ("/api/prefs", "the account's own choices"),
        ("/api/public", "public: the link's secret"),
        ("/api/security", "administrators only"),
        ("/api/setup", "public until there is an administrator"),
        ("/api/studio", "administrators, or the web app's own rule"),
        (
            "/api/system",
            "says less to those who are not administrators",
        ),
        (
            "/api/visit",
            "public: the ticket the account's page got, once",
        ),
        ("/api/visits", "the account's own visitors"),
        ("/api/webstorage", "asks about the app it belongs to"),
        ("/api/{segment}", "an app package's own rule"),
    ];

    /// The addresses in the `.route("…", …)` calls of a source file, without
    /// its tests.
    fn routes_in(source: &str) -> Vec<&str> {
        let source = source.split("#[cfg(test)]").next().unwrap_or("");
        source
            .split(".route(")
            .skip(1)
            .filter_map(|call| call.trim_start().strip_prefix('"')?.split('"').next())
            .filter(|path| path.starts_with("/api/"))
            .collect()
    }

    #[test]
    fn every_api_route_says_who_decides_about_it() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
        let mut seen = 0;
        let mut used = std::collections::BTreeSet::new();
        let mut forgotten = Vec::new();
        for file in std::fs::read_dir(folder).unwrap() {
            let source = std::fs::read_to_string(file.unwrap().path()).unwrap();
            for path in routes_in(&source) {
                seen += 1;
                let first = path.split('/').take(3).collect::<Vec<_>>().join("/");
                let elsewhere = DECIDED_ELSEWHERE
                    .iter()
                    .find(|(prefix, _)| *prefix == first);
                match (app_for_path(path), elsewhere) {
                    (Some(_), None) => {}
                    (None, Some((prefix, _))) => {
                        used.insert(*prefix);
                    }
                    _ => forgotten.push(path.to_string()),
                }
            }
        }
        assert!(seen > 150, "only {seen} routes found");
        assert!(
            forgotten.is_empty(),
            "map these to their app in app_for_path, or say in DECIDED_ELSEWHERE \
             who decides about them: {forgotten:?}"
        );
        let unused: Vec<_> = DECIDED_ELSEWHERE
            .iter()
            .map(|(prefix, _)| *prefix)
            .filter(|prefix| !used.contains(prefix))
            .collect();
        assert!(
            unused.is_empty(),
            "no route starts with {unused:?} any more"
        );
    }

    #[test]
    fn maps_api_prefixes_to_apps() {
        assert_eq!(app_for_path("/api/files"), Some("files"));
        assert_eq!(app_for_path("/api/files/upload/init"), Some("files"));
        // Share links are File Station's; the public routes are not gated
        // here (they check the link owner's access on every use).
        assert_eq!(app_for_path("/api/links"), Some("files"));
        assert_eq!(app_for_path("/api/links/abc"), Some("files"));
        assert_eq!(app_for_path("/api/linksx"), None);
        assert_eq!(app_for_path("/api/public/links/abc"), None);
        assert_eq!(app_for_path("/api/monitor/snapshot"), Some("monitor"));
        assert_eq!(app_for_path("/api/logs"), Some("logs"));
        assert_eq!(
            app_for_path("/api/users/3/effective-access"),
            Some("controlpanel")
        );
        assert_eq!(app_for_path("/api/groups"), Some("controlpanel"));
        assert_eq!(
            app_for_path("/api/ai/conversations/x/messages"),
            Some("agent")
        );
        assert_eq!(app_for_path("/api/aix"), None);
        assert_eq!(app_for_path("/api/shares/team"), Some("controlpanel"));
        assert_eq!(
            app_for_path("/api/apps/123/logs/stream"),
            Some("applications")
        );
        assert_eq!(app_for_path("/api/docker/status"), Some("applications"));
        assert_eq!(app_for_path("/api/backups/1/download"), Some("backup"));
        // Own profile, appearance, events and access helpers are not gated here.
        assert_eq!(app_for_path("/api/auth/me"), None);
        assert_eq!(app_for_path("/api/appearance"), None);
        assert_eq!(app_for_path("/api/events"), None);
        assert_eq!(app_for_path("/api/access/me"), None);
        assert_eq!(app_for_path("/healthz"), None);
        assert_eq!(
            app_for_path("/api/circuit-studio/v1/display"),
            Some("circuit-studio")
        );
        assert_eq!(app_for_path("/api/circuit-studio-other/v1/start"), None);
        // VS Code: its API and the account's code-server.
        assert_eq!(app_for_path("/api/code/start"), Some("vscode"));
        assert_eq!(app_for_path("/api/android/phone/ws"), Some("android"));
        assert_eq!(app_for_path("/code/"), Some("vscode"));
        assert_eq!(app_for_path("/code/stable-1/static/a.js"), Some("vscode"));
        assert_eq!(app_for_path("/codex"), None);
        // RAST DB Studio for the account: the package's app.
        assert_eq!(app_for_path("/api/dbstudio/status"), Some("db"));
        assert_eq!(app_for_path("/api/dbstudio/mine/connections"), Some("db"));
        assert_eq!(app_for_path("/api/dbstudiox"), None);
        // RAST Code: the server side of the package's app.
        assert_eq!(app_for_path("/api/rast-code/access"), Some("rast-code"));
        assert_eq!(app_for_path("/api/rast-code/start"), Some("rast-code"));
        assert_eq!(app_for_path("/api/rast-code/server/ws"), Some("rast-code"));
        assert_eq!(app_for_path("/api/rast-codex"), None);
    }
}
