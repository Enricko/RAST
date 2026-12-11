//! Control Panel → Alerts (administrators): the rules, where alerts go, and
//! a test message.

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

use crate::{
    alerts::{self, deliver, Event, Kind, Settings},
    audit::{self, AuditLog},
    auth::{AdminUser, ClientIp},
    error::{AppError, AppResult},
    mail,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/alerts", get(view).put(update))
        .route("/api/alerts/test", post(test))
}

/// What Control Panel → Alerts shows.
async fn view_of(state: &AppState) -> Value {
    let settings = alerts::load(&state.db).await;
    let domain = mail::domain(&state.db).await;
    let sending = mail::send_mode(&state.db).await != mail::SendMode::Off;
    let from = match (&domain, deliver::sender_account(state).await) {
        (Some(domain), Some((_, username, _))) => {
            Some(format!("{}@{domain}", username.to_ascii_lowercase()))
        }
        _ => None,
    };
    json!({
        "settings": settings,
        "active": state.alerts.active(),
        "delivery": {
            "email": state.alerts.last_email(),
            "webhook": state.alerts.last_webhook(),
        },
        "mail": {
            "domain": domain,
            "sending": sending,
            "from": from,
        },
        "docker": state.config.docker_enabled,
        "tickSecs": alerts::TICK.as_secs(),
    })
}

/// GET /api/alerts
async fn view(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    Ok(Json(view_of(&state).await))
}

/// PUT /api/alerts — the whole [`Settings`]; the saving administrator's
/// address becomes the sender of alert emails.
async fn update(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<Settings>,
) -> AppResult<Json<Value>> {
    let settings = body.normalize()?;
    alerts::save(&state, &settings, admin.0.id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("alerts.update")
            .actor(&admin.0)
            .ip(ip.as_string())
            .detail(settings.summary())
            .success(),
    )
    .await;
    Ok(Json(view_of(&state).await))
}

/// POST /api/alerts/test — send a test alert every way the given settings
/// (saved or not) turn on; the in-app notification goes to the caller only.
async fn test(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<Settings>,
) -> AppResult<Json<Value>> {
    let settings = body.normalize()?;
    if !state.alerts.take_test() {
        return Err(AppError::TooManyRequests {
            retry_after_secs: alerts::TEST_INTERVAL.as_secs(),
            message: "wait a few seconds before the next test",
        });
    }
    let site = crate::db::get_setting(&state.db, "siteName")
        .await
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| crate::NAME.to_string());
    let event = Event {
        key: "test".into(),
        kind: Kind::Test,
        severity: "info",
        title: format!("Test alert from {site}"),
        body: "Alerts reach you here. Nothing is wrong with the server.".into(),
        app: "controlpanel",
    };
    let report = deliver::deliver(
        &state,
        &settings,
        &[event],
        deliver::Audience::User(admin.0.id),
    )
    .await;
    let ok =
        report.email.as_ref().is_none_or(|o| o.ok) && report.webhook.as_ref().is_none_or(|o| o.ok);
    let log = AuditLog::new("alerts.test")
        .actor(&admin.0)
        .ip(ip.as_string())
        .detail(format!(
            "email {}, webhook {}",
            outcome_word(report.email.as_ref()),
            outcome_word(report.webhook.as_ref())
        ));
    let log = if ok { log.success() } else { log.failure() };
    audit::record_with_events(&state.db, &state.events, log).await;
    alerts::changed(&state);
    Ok(Json(json!({
        "email": report.email,
        "webhook": report.webhook,
    })))
}

fn outcome_word(outcome: Option<&alerts::Outcome>) -> &'static str {
    match outcome {
        None => "off",
        Some(o) if o.ok => "sent",
        Some(_) => "failed",
    }
}
