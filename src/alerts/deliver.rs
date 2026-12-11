//! Telling administrators about alerts: in-app notifications, an email
//! through RAST's Mail, and a webhook.

use std::time::Duration;

use serde_json::{json, Value};

use crate::{
    auth::{AuthUser, Role},
    db, mail,
    notifications::{self, NewNotification},
    state::AppState,
};

use super::{Event, Kind, Outcome, Settings};

/// How long a webhook may take to answer.
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);
/// Pauses before the second and third try when a webhook fails to answer
/// or answers with a server error (Slack or Discord having a bad moment).
const WEBHOOK_RETRIES: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(5)];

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
    pub webhook: Option<Outcome>,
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
        let note =
            NewNotification::new(event.app, app_name(event.app), event.severity, &event.title)
                .body(&event.body)
                .action(event.app, None);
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
    if settings.webhook.enabled && !settings.webhook.url.is_empty() {
        // One post per check with every alert in it (like the email), so a
        // burst of alerts is one message, and none is left out.
        let site = site_name(state).await;
        let payload = webhook_payload(
            events,
            &site,
            state.config.public_url.as_deref(),
            db::now_ms(),
        );
        let outcome = match post_with_retries(&settings.webhook.url, &payload).await {
            Ok(()) => Outcome {
                at: db::now_ms(),
                ok: true,
                detail: format!("{} alert(s) posted", events.len()),
            },
            Err(detail) => {
                // The URL is not logged: it often carries a token.
                tracing::warn!(error = %detail, "alert webhook failed");
                Outcome {
                    at: db::now_ms(),
                    ok: false,
                    detail,
                }
            }
        };
        state.alerts.note_webhook(outcome.clone());
        report.webhook = Some(outcome);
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

/// What a webhook receives for the alerts of one check: `text` for Slack
/// and Mattermost, `content` for Discord (one line per alert), `alerts`
/// with each alert's fields, and the first alert's fields at the top for
/// tools that read one alert at a time.
pub fn webhook_payload(events: &[Event], site: &str, public_url: Option<&str>, now: i64) -> Value {
    let line = |event: &Event| {
        let mark = match event.kind {
            Kind::Firing => "🔴",
            Kind::Resolved => "✅",
            Kind::Test => "ℹ️",
        };
        format!("{mark} [{site}] {} — {}", event.title, event.body)
    };
    let text = events.iter().map(line).collect::<Vec<_>>().join("\n");
    let fields = |event: &Event| {
        json!({
            "state": event.kind,
            "severity": event.severity,
            "key": event.key,
            "title": event.title,
            "message": event.body,
        })
    };
    let mut payload = json!({
        "text": text,
        "content": text,
        "count": events.len(),
        "alerts": events.iter().map(fields).collect::<Vec<_>>(),
        "server": site,
        "url": public_url,
        "at": now,
    });
    if let (Some(first), Some(object)) = (events.first(), payload.as_object_mut()) {
        if let Some(top) = fields(first).as_object() {
            for (key, value) in top {
                object.insert(key.clone(), value.clone());
            }
        }
    }
    payload
}

/// Post `payload`, trying again after [`WEBHOOK_RETRIES`] when the webhook
/// cannot be reached or answers with a server error.
async fn post_with_retries(url: &str, payload: &Value) -> Result<(), String> {
    let mut pauses = WEBHOOK_RETRIES.iter();
    let mut tries = 1;
    loop {
        match post_webhook(url.to_string(), payload.clone()).await {
            Ok(()) => return Ok(()),
            Err(failure) => match (failure.retry, pauses.next()) {
                (true, Some(pause)) => {
                    tokio::time::sleep(*pause).await;
                    tries += 1;
                }
                _ if tries > 1 => return Err(format!("{} (tried {tries} times)", failure.detail)),
                _ => return Err(failure.detail),
            },
        }
    }
}

/// Why a webhook post failed, and whether another try may help.
struct PostFailure {
    detail: String,
    retry: bool,
}

async fn post_webhook(url: String, payload: Value) -> Result<(), PostFailure> {
    let final_ = |detail: String| PostFailure {
        detail,
        retry: false,
    };
    tokio::task::spawn_blocking(move || {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(WEBHOOK_TIMEOUT))
            .user_agent(format!("RAST/{}", crate::VERSION))
            .max_redirects(0)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let body = serde_json::to_vec(&payload).map_err(|e| final_(e.to_string()))?;
        let response = agent
            .post(&url)
            .header("content-type", "application/json")
            .send(&body[..])
            .map_err(|e| PostFailure {
                detail: format!(
                    "could not reach the webhook: {}",
                    redact(&e.to_string(), &url)
                ),
                retry: true,
            })?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(PostFailure {
                detail: format!("the webhook answered HTTP {status}"),
                // A server error or "slow down" may pass; a 4xx will not.
                retry: status >= 500 || status == 429,
            })
        }
    })
    .await
    .map_err(|e| final_(e.to_string()))?
}

/// Error texts may repeat the URL; keep its path (and any token) out.
fn redact(text: &str, url: &str) -> String {
    let host_only = url
        .parse::<ureq::http::Uri>()
        .ok()
        .and_then(|uri| uri.authority().map(|a| a.host().to_string()))
        .unwrap_or_else(|| "the webhook".to_string());
    text.replace(url, &host_only)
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

    #[test]
    fn webhooks_get_slack_and_discord_fields() {
        let payload = webhook_payload(
            &[event(Kind::Firing, "Disk / is 96% full")],
            "homelab",
            None,
            5,
        );
        assert_eq!(payload["state"], "firing");
        assert_eq!(payload["severity"], "error");
        assert_eq!(payload["key"], "disk:/");
        assert_eq!(payload["text"], payload["content"]);
        assert!(payload["text"]
            .as_str()
            .unwrap()
            .contains("[homelab] Disk / is 96% full — 4.0 GB free"));
        assert_eq!(payload["url"], Value::Null);
        assert_eq!(payload["at"], 5);
        assert_eq!(payload["count"], 1);
        assert_eq!(payload["alerts"][0]["key"], "disk:/");
    }

    #[test]
    fn a_burst_of_alerts_is_one_webhook_post() {
        let events: Vec<Event> = (0..15)
            .map(|n| event(Kind::Firing, &format!("Container app{n} stopped")))
            .collect();
        let payload = webhook_payload(&events, "homelab", None, 5);
        assert_eq!(payload["count"], 15);
        assert_eq!(payload["alerts"].as_array().unwrap().len(), 15);
        let text = payload["text"].as_str().unwrap();
        assert_eq!(text.lines().count(), 15, "{text}");
        assert!(text.contains("Container app14 stopped"));
        // The first alert's fields stay at the top.
        assert_eq!(payload["title"], "Container app0 stopped");
    }

    #[test]
    fn webhook_errors_do_not_repeat_the_url() {
        let url = "https://hooks.example.test/services/secret-token";
        let text = redact(&format!("io error on {url}: refused"), url);
        assert_eq!(text, "io error on hooks.example.test: refused");
    }
}
