//! Telling administrators about alerts: in-app notifications and an email
//! through RAST's Mail. Chat apps and webhooks are RAST Pro's Channels, which
//! read the same alerts over the host API.

use serde_json::{json, Value};

use crate::{
    auth::{AuthUser, Role},
    db, mail,
    notifications::{self, NewNotification},
    state::AppState,
};

use super::{Event, Kind, Outcome, Settings};

/// What [`Event::app`] says for a program that overload protection holds: its
/// page in Control Panel.
pub const OVERLOAD: &str = "overload";

/// The app a message opens, and the page in it.
fn opens(app: &'static str) -> (&'static str, Option<Value>) {
    match app {
        OVERLOAD => ("controlpanel", Some(json!({ "tab": "overload" }))),
        app => (app, None),
    }
}

/// Who gets the in-app notification.
#[derive(Debug, Clone, Copy)]
pub enum Audience {
    /// Every active administrator (real alerts).
    Admins,
    /// One account (a test from Control Panel).
    User(i64),
}

/// How each way of telling went (`None`: not used).
#[derive(Debug, Default, Clone)]
pub struct Report {
    pub email: Option<Outcome>,
}

/// Tell about `events` every way `settings` turns on.
pub async fn deliver(
    state: &AppState,
    settings: &Settings,
    events: &[Event],
    audience: Audience,
) -> Report {
    if events.is_empty() {
        return Report::default();
    }
    let recipients = match audience {
        Audience::Admins => notifications::active_admin_ids(&state.db)
            .await
            .unwrap_or_default(),
        Audience::User(id) => vec![id],
    };
    for event in events {
        let (app, page) = opens(event.app);
        let note = NewNotification::new(app, app_name(app), event.severity, &event.title)
            .body(&event.body)
            .action(app, page);
        notifications::create_for_users(&state.db, &state.events, recipients.clone(), note).await;
    }

    let mut report = Report::default();
    if settings.email.enabled && !settings.email.to.is_empty() {
        let outcome = match send_email(state, settings, events).await {
            Ok(detail) => Outcome {
                at: db::now_ms(),
                ok: true,
                detail,
            },
            Err(detail) => {
                tracing::warn!(error = %detail, "alert email not sent");
                Outcome {
                    at: db::now_ms(),
                    ok: false,
                    detail,
                }
            }
        };
        state.alerts.note_email(outcome.clone());
        report.email = Some(outcome);
    }
    report
}

fn app_name(app: &str) -> &'static str {
    match app {
        "applications" => "Applications",
        "monitor" => "Resource Monitor",
        _ => "Control Panel",
    }
}

async fn site_name(state: &AppState) -> String {
    db::get_setting(&state.db, "siteName")
        .await
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| crate::NAME.to_string())
}

/// The administrator alert emails come from: the one who last saved the
/// alerts while still an active administrator, else the first one.
pub async fn sender_account(state: &AppState) -> Option<(i64, String, String)> {
    let saved: Option<i64> = db::get_setting(&state.db, super::SENDER_KEY)
        .await
        .and_then(|raw| raw.parse().ok());
    let query = "SELECT id, username, display_name FROM users
                 WHERE active = 1 AND role = 'admin' AND (? IS NULL OR id = ?)
                 ORDER BY id LIMIT 1";
    if let Some(id) = saved {
        if let Ok(Some(row)) = sqlx::query_as::<_, (i64, String, String)>(query)
            .bind(Some(id))
            .bind(id)
            .fetch_optional(&state.db)
            .await
        {
            return Some(row);
        }
    }
    sqlx::query_as::<_, (i64, String, String)>(query)
        .bind(None::<i64>)
        .bind(0_i64)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
}

/// The address alert emails come from, when Mail can send them.
pub async fn sender_address(state: &AppState) -> Result<(AuthUser, mail::Address), String> {
    let Some(domain) = mail::domain(&state.db).await else {
        return Err(
            "Mail has no domain yet: set one in Control Panel → Mail so alerts can be emailed"
                .to_string(),
        );
    };
    let Some((id, username, display_name)) = sender_account(state).await else {
        return Err("there is no active administrator to send alert emails from".to_string());
    };
    let address = mail::ensure_personal(&state.db, id, &username, &domain)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("{username} has no address on {domain} to send alerts from"))?;
    let user = AuthUser {
        id,
        username,
        display_name,
        role: Role::Admin,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    Ok((user, address))
}

async fn send_email(
    state: &AppState,
    settings: &Settings,
    events: &[Event],
) -> Result<String, String> {
    let (user, address) = sender_address(state).await?;
    let site = site_name(state).await;
    let (subject, text) = email_text(
        events,
        &site,
        state.config.public_url.as_deref(),
        db::now_ms(),
    );
    let compose = mail::send::Compose {
        from: address.id,
        to: settings.email.to.clone(),
        subject,
        text,
        ..Default::default()
    };
    mail::send::send_as(state, &user, "", &compose, mail::send::By::Alerts)
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "sent from {} to {} address(es)",
        address.address,
        settings.email.to.len()
    ))
}

/// The subject and plain-text body of one alert email.
pub fn email_text(
    events: &[Event],
    site: &str,
    public_url: Option<&str>,
    now: i64,
) -> (String, String) {
    let subject = match events {
        [only] => format!("[{site}] {}", only.title),
        [first, rest @ ..] => format!("[{site}] {} and {} more", first.title, rest.len()),
        [] => format!("[{site}] Alerts"),
    };
    let mut text = String::new();
    for event in events {
        let mark = match event.kind {
            Kind::Firing => "ALERT",
            Kind::Resolved => "OK",
            Kind::Test => "TEST",
        };
        text.push_str(&format!("{mark}: {}\n{}\n\n", event.title, event.body));
    }
    text.push_str(&format!("Server: {site}"));
    if let Some(url) = public_url.filter(|u| !u.is_empty()) {
        text.push_str(&format!(" ({url})"));
    }
    text.push('\n');
    text.push_str(&format!("Time: {}\n\n", utc(now)));
    text.push_str(
        "You get this email because alerts are turned on in RAST's Control Panel → Alerts.\n",
    );
    (subject, text)
}

fn utc(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: Kind, title: &str) -> Event {
        Event {
            key: "disk:/".into(),
            kind,
            severity: if kind == Kind::Resolved {
                "success"
            } else {
                "error"
            },
            title: title.into(),
            body: "4.0 GB free of 100 GB.".into(),
            app: "monitor",
        }
    }

    #[test]
    fn one_email_lists_every_alert_of_a_check() {
        let at = 1_765_430_400_000; // 2025-12-11 05:20 UTC
        let (subject, text) = email_text(
            &[event(Kind::Firing, "Disk / is 96% full")],
            "homelab",
            Some("https://nas.example.test"),
            at,
        );
        assert_eq!(subject, "[homelab] Disk / is 96% full");
        assert!(
            text.starts_with("ALERT: Disk / is 96% full\n4.0 GB free of 100 GB.\n"),
            "{text}"
        );
        assert!(
            text.contains("Server: homelab (https://nas.example.test)"),
            "{text}"
        );
        assert!(text.contains("Time: 2025-12-11 05:20 UTC"), "{text}");

        let (subject, text) = email_text(
            &[
                event(Kind::Firing, "Container web stopped"),
                event(Kind::Resolved, "Disk / back under 90%"),
            ],
            "RAST",
            None,
            at,
        );
        assert_eq!(subject, "[RAST] Container web stopped and 1 more");
        assert!(text.contains("OK: Disk / back under 90%"));
        assert!(text.contains("Server: RAST\n"));
    }
}
