//! The way out: mail to other domains waits here until a server takes it.
//!
//! A sent message gets one queue row per recipient domain. A worker tries
//! each row through the SMTP service ([`super::SendMode::Relay`]) or
//! straight to the domain's mail servers ([`super::SendMode::Direct`], MX
//! records, opportunistic STARTTLS). A temporary failure is tried again
//! after a growing pause (5 minutes, then 10, 20, … up to 4 hours) for
//! three days; a permanent one fails at once. The message's own status
//! (`sending`, `sent`, `failed`) follows its rows, and its sender hears
//! when it fails.

use std::time::Duration;

use lettre::{
    address::Envelope,
    transport::smtp::{
        client::{Tls, TlsParameters},
        extension::ClientId,
    },
    AsyncSmtpTransport, AsyncTransport, Tokio1Executor,
};
use serde_json::{json, Value};
use sqlx::{FromRow, SqlitePool};
use tokio::io::AsyncBufReadExt;

use crate::{
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
};

use super::{store, SendMode};

/// Mail that has waited this long fails.
const MAX_AGE_MS: i64 = 3 * 24 * 60 * 60 * 1000;
/// Rows tried at once.
const PARALLEL: usize = 4;
/// Mail servers of one domain tried in one attempt.
const MAX_HOSTS: usize = 5;

/// Why a delivery did not happen.
#[derive(Debug, Clone)]
pub struct Failure {
    /// The receiving side refused for good (5xx), or the domain takes no
    /// mail: trying again will not help.
    pub permanent: bool,
    pub detail: String,
}

impl Failure {
    pub fn temporary(detail: impl Into<String>) -> Self {
        Self {
            permanent: false,
            detail: detail.into(),
        }
    }

    pub fn permanent(detail: impl Into<String>) -> Self {
        Self {
            permanent: true,
            detail: detail.into(),
        }
    }

    fn from_smtp(host: &str, error: lettre::transport::smtp::Error) -> Self {
        let detail = format!("{host}: {error}");
        if error.is_permanent() {
            Self::permanent(detail)
        } else {
            Self::temporary(detail)
        }
    }
}

#[derive(Debug, Clone, FromRow)]
struct Row {
    id: i64,
    message_id: i64,
    mail_from: String,
    domain: String,
    recipients: String,
    attempts: i64,
    status: String,
    detail: String,
    created_at: i64,
}

impl Row {
    fn recipients(&self) -> Vec<String> {
        serde_json::from_str(&self.recipients).unwrap_or_default()
    }
}

const COLUMNS: &str =
    "id, message_id, mail_from, domain, recipients, attempts, status, detail, created_at";

/// Queue a message for `recipients` (addresses at other domains).
pub async fn enqueue(
    pool: &SqlitePool,
    message_id: i64,
    mail_from: &str,
    recipients: &[String],
) -> AppResult<()> {
    let mut by_domain: Vec<(String, Vec<String>)> = Vec::new();
    for address in recipients {
        let address = address.trim().to_ascii_lowercase();
        let Some((_, domain)) = address.rsplit_once('@') else {
            continue;
        };
        let domain = domain.to_string();
        match by_domain.iter_mut().find(|(d, _)| *d == domain) {
            Some((_, list)) if !list.contains(&address) => list.push(address),
            Some(_) => {}
            None => by_domain.push((domain, vec![address])),
        }
    }
    let now = db::now_ms();
    for (domain, list) in by_domain {
        insert(pool, message_id, mail_from, &domain, &list, now).await?;
    }
    Ok(())
}

async fn insert(
    pool: &SqlitePool,
    message_id: i64,
    mail_from: &str,
    domain: &str,
    recipients: &[String],
    created_at: i64,
) -> AppResult<()> {
    let now = db::now_ms();
    sqlx::query(
        "INSERT INTO mail_outbox
           (message_id, mail_from, domain, recipients, next_at, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(message_id)
    .bind(mail_from)
    .bind(domain)
    .bind(serde_json::to_string(recipients).unwrap_or_else(|_| "[]".into()))
    .bind(now)
    .bind(created_at)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Run the queue while RAST runs.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        recover(&state).await;
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(PARALLEL));
        loop {
            let free = permits.available_permits();
            if free > 0 {
                match claim(&state.db, free).await {
                    Ok(rows) => {
                        for row in rows {
                            let Ok(permit) = permits.clone().acquire_owned().await else {
                                break;
                            };
                            let state = state.clone();
                            tokio::spawn(async move {
                                attempt(&state, row).await;
                                super::admin_changed(&state);
                                drop(permit);
                                state.mail.wake_outbox();
                            });
                        }
                    }
                    Err(error) => tracing::warn!(%error, "mail queue: cannot read the queue"),
                }
            }
            tokio::select! {
                _ = state.mail.outbox_woken() => {}
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
    });
}

/// After a restart: rows that were being tried are tried again, messages
/// from before the queue that were on their way are marked not sent.
pub async fn recover(state: &AppState) {
    let _ = sqlx::query("UPDATE mail_outbox SET status = 'queued' WHERE status = 'working'")
        .execute(&state.db)
        .await;
    let _ = sqlx::query(
        "UPDATE mail_messages SET status = 'failed',
           status_detail = 'RAST restarted while this was being sent; send it again'
         WHERE status = 'sending'
           AND NOT EXISTS (SELECT 1 FROM mail_outbox o WHERE o.message_id = mail_messages.id)",
    )
    .execute(&state.db)
    .await;
    super::send::sweep_uploads(state).await;
}

/// Take up to `limit` rows that are due.
async fn claim(pool: &SqlitePool, limit: usize) -> AppResult<Vec<Row>> {
    let now = db::now_ms();
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_outbox WHERE status = 'queued' AND next_at <= ?
         ORDER BY next_at, id LIMIT ?"
    )))
    .bind(now)
    .bind(limit as i64)
    .fetch_all(pool)
    .await?;
    let mut claimed = Vec::with_capacity(rows.len());
    for row in rows {
        let taken = sqlx::query(
            "UPDATE mail_outbox SET status = 'working', updated_at = ?
             WHERE id = ? AND status = 'queued'",
        )
        .bind(now)
        .bind(row.id)
        .execute(pool)
        .await?
        .rows_affected();
        if taken == 1 {
            claimed.push(row);
        }
    }
    Ok(claimed)
}

/// The pause before the next try after `attempts` tries.
fn backoff(attempts: i64) -> i64 {
    let minutes = 5i64.saturating_mul(1 << attempts.clamp(1, 10).saturating_sub(1));
    minutes.min(240) * 60 * 1000
}

async fn attempt(state: &AppState, row: Row) {
    let Ok(Some(message)) = store::row(&state.db, row.message_id).await else {
        let _ = sqlx::query("DELETE FROM mail_outbox WHERE id = ?")
            .bind(row.id)
            .execute(&state.db)
            .await;
        return;
    };
    let recipients = row.recipients();
    let outcome = match store::read_raw(state, &message).await {
        Ok(raw) => deliver(state, &row.domain, &row.mail_from, &recipients, &raw).await,
        Err(error) => Err(Failure::permanent(format!(
            "the message's file cannot be read: {error}"
        ))),
    };
    let now = db::now_ms();
    let result = match outcome {
        Ok(detail) => {
            sqlx::query(
                "UPDATE mail_outbox SET status = 'sent', attempts = attempts + 1, detail = ?,
                   updated_at = ? WHERE id = ?",
            )
            .bind(store::cut(&detail, 500))
            .bind(now)
            .bind(row.id)
            .execute(&state.db)
            .await
        }
        Err(failure) if failure.permanent && recipients.len() > 1 => {
            // One refused address should not stop the others: one row each.
            for address in &recipients {
                let _ = insert(
                    &state.db,
                    row.message_id,
                    &row.mail_from,
                    &row.domain,
                    std::slice::from_ref(address),
                    row.created_at,
                )
                .await;
            }
            state.mail.wake_outbox();
            sqlx::query("DELETE FROM mail_outbox WHERE id = ?")
                .bind(row.id)
                .execute(&state.db)
                .await
        }
        Err(failure) => {
            let attempts = row.attempts + 1;
            let gave_up = failure.permanent || now - row.created_at >= MAX_AGE_MS;
            let detail = if gave_up && !failure.permanent {
                format!("tried for 3 days: {}", failure.detail)
            } else {
                failure.detail
            };
            sqlx::query(
                "UPDATE mail_outbox SET status = ?, attempts = ?, next_at = ?, detail = ?,
                   updated_at = ? WHERE id = ?",
            )
            .bind(if gave_up { "failed" } else { "queued" })
            .bind(attempts)
            .bind(now + backoff(attempts))
            .bind(store::cut(&detail, 500))
            .bind(now)
            .bind(row.id)
            .execute(&state.db)
            .await
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, row = row.id, "mail queue: cannot record a delivery");
    }
    settle(state, row.message_id).await;
}

/// Bring a message's status in line with its queue rows; tell its sender
/// when it failed.
pub async fn settle(state: &AppState, message_id: i64) {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM mail_outbox WHERE message_id = ? ORDER BY id"
    )))
    .bind(message_id)
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let Ok(Some(message)) = store::row(&state.db, message_id).await else {
        return;
    };
    let waiting: Vec<&Row> = rows
        .iter()
        .filter(|r| r.status == "queued" || r.status == "working")
        .collect();
    let failed: Vec<&Row> = rows.iter().filter(|r| r.status == "failed").collect();
    let (status, detail) = if !waiting.is_empty() {
        let note = waiting
            .iter()
            .filter(|r| r.attempts > 0 && !r.detail.is_empty())
            .map(|r| format!("{}: {}", r.domain, r.detail))
            .next()
            .map(|why| format!("Trying again: {why}"))
            .unwrap_or_default();
        ("sending", note)
    } else if !failed.is_empty() {
        let lines: Vec<String> = failed
            .iter()
            .map(|r| format!("{}: {}", r.recipients().join(", "), r.detail))
            .collect();
        ("failed", lines.join("\n"))
    } else {
        ("sent", String::new())
    };
    let detail = store::cut(&detail, 1000);
    if message.status == status && message.status_detail == detail {
        return;
    }
    let _ = sqlx::query("UPDATE mail_messages SET status = ?, status_detail = ? WHERE id = ?")
        .bind(status)
        .bind(&detail)
        .bind(message_id)
        .execute(&state.db)
        .await;
    super::changed(state, message.address_id).await;
    if status == "failed" && message.status != "failed" {
        if let Some(user) = message.sent_by {
            tracing::warn!(message = message_id, detail = %detail, "mail: not delivered");
            let subject = if message.subject.is_empty() {
                "(no subject)".to_string()
            } else {
                message.subject.clone()
            };
            let _ = notifications::create(
                &state.db,
                &state.events,
                user,
                NewNotification::new("mail", "Mail", "error", format!("Not sent: {subject}"))
                    .body(store::cut(&detail, 300))
                    .action("mail", Some(json!({ "message": message_id }))),
            )
            .await;
        }
    }
}

/// Send a failed message again to the recipients it did not reach.
pub async fn retry(state: &AppState, message_id: i64) -> AppResult<()> {
    let now = db::now_ms();
    let reset = sqlx::query(
        "UPDATE mail_outbox SET status = 'queued', attempts = 0, next_at = ?, detail = '',
           created_at = ?, updated_at = ?
         WHERE message_id = ? AND status = 'failed'",
    )
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(message_id)
    .execute(&state.db)
    .await?
    .rows_affected();
    if reset == 0 {
        return Err(AppError::conflict(
            "nothing of this message is waiting to be sent again",
        ));
    }
    settle(state, message_id).await;
    super::admin_changed(state);
    state.mail.wake_outbox();
    Ok(())
}

/// What to do with one queued row (Control Panel → Mail → Sending).
pub async fn act(state: &AppState, id: i64, action: &str) -> AppResult<()> {
    let message_id: Option<i64> =
        sqlx::query_scalar("SELECT message_id FROM mail_outbox WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.db)
            .await?;
    let message_id = message_id.ok_or(AppError::NotFound("no such queued mail"))?;
    let now = db::now_ms();
    let changed = match action {
        "now" => sqlx::query(
            "UPDATE mail_outbox SET next_at = ?, updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected(),
        "cancel" => sqlx::query(
            "UPDATE mail_outbox SET status = 'failed', detail = 'stopped by an administrator',
               updated_at = ? WHERE id = ? AND status = 'queued'",
        )
        .bind(now)
        .bind(id)
        .execute(&state.db)
        .await?
        .rows_affected(),
        _ => return Err(AppError::bad_request("unknown action")),
    };
    if changed == 0 {
        return Err(AppError::conflict("this mail is not waiting any more"));
    }
    settle(state, message_id).await;
    super::admin_changed(state);
    state.mail.wake_outbox();
    Ok(())
}

#[derive(FromRow)]
struct QueueItem {
    id: i64,
    message_id: i64,
    domain: String,
    recipients: String,
    attempts: i64,
    next_at: i64,
    status: String,
    detail: String,
    created_at: i64,
    subject: String,
}

/// The queue for Control Panel: what waits or failed lately.
pub async fn view(pool: &SqlitePool) -> AppResult<Value> {
    let rows: Vec<QueueItem> = sqlx::query_as(
        "SELECT o.id, o.message_id, o.domain, o.recipients, o.attempts, o.next_at, o.status,
                o.detail, o.created_at, m.subject
         FROM mail_outbox o JOIN mail_messages m ON m.id = o.message_id
         WHERE o.status IN ('queued', 'working')
            OR (o.status = 'failed' AND o.updated_at > ?)
         ORDER BY o.status = 'failed', o.next_at
         LIMIT 50",
    )
    .bind(db::now_ms() - 7 * 24 * 60 * 60 * 1000)
    .fetch_all(pool)
    .await?;
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM mail_outbox WHERE status IN ('queued', 'working')",
    )
    .fetch_one(pool)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.id,
                "messageId": row.message_id,
                "domain": row.domain,
                "recipients": serde_json::from_str::<Value>(&row.recipients).unwrap_or(json!([])),
                "attempts": row.attempts,
                "nextAt": row.next_at,
                "status": row.status,
                "detail": row.detail,
                "createdAt": row.created_at,
                "subject": row.subject,
            })
        })
        .collect();
    Ok(json!({ "waiting": waiting, "items": items }))
}

// ---------------------------------------------------------------------------
// Delivery
// ---------------------------------------------------------------------------

/// Hand `raw` for `recipients` (all at `domain`) to the next server, the way
/// sending is set up. `Ok` says who took it.
pub async fn deliver(
    state: &AppState,
    domain: &str,
    mail_from: &str,
    recipients: &[String],
    raw: &[u8],
) -> Result<String, Failure> {
    let envelope = envelope(mail_from, recipients)?;
    match super::send_mode(&state.db).await {
        SendMode::Off => Err(Failure::temporary(
            "sending to other domains is turned off in Control Panel → Mail",
        )),
        SendMode::Relay => {
            let smtp = super::smtp(&state.db)
                .await
                .ok_or_else(|| Failure::temporary("the SMTP service is not set up"))?;
            let password = super::send::smtp_password(state, &smtp).map_err(Failure::temporary)?;
            let transport = super::send::transport(state, &smtp, &password)
                .await
                .map_err(Failure::temporary)?;
            transport
                .send_raw(&envelope, raw)
                .await
                .map(|_| format!("taken by {}", smtp.host))
                .map_err(|error| Failure::from_smtp(&smtp.host, error))
        }
        SendMode::Direct => direct(state, domain, &envelope, raw).await,
    }
}

fn envelope(mail_from: &str, recipients: &[String]) -> Result<Envelope, Failure> {
    let from = mail_from
        .parse()
        .map_err(|_| Failure::permanent(format!("{mail_from} is not an address")))?;
    let to = recipients
        .iter()
        .map(|address| {
            address
                .parse()
                .map_err(|_| Failure::permanent(format!("{address} is not an address")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Envelope::new(Some(from), to).map_err(|e| Failure::permanent(e.to_string()))
}

/// Straight to the domain's mail servers, in MX order.
async fn direct(
    state: &AppState,
    domain: &str,
    envelope: &Envelope,
    raw: &[u8],
) -> Result<String, Failure> {
    let (hosts, port) = match state.mail.direct_override() {
        Some((host, port)) => (vec![host], port),
        None => (mail_hosts(state, domain).await?, 25),
    };
    let helo = super::hostname(&state.db).await;
    let mut last = Failure::temporary(format!("no mail server of {domain} answered"));
    for host in hosts.iter().take(MAX_HOSTS) {
        match to_host(host, port, &helo, envelope, raw).await {
            Ok(()) => return Ok(format!("taken by {host}")),
            Err(failure) if failure.permanent => return Err(failure),
            Err(failure) => last = failure,
        }
    }
    Err(last)
}

/// The domain's mail servers, best first: its MX records, else the domain
/// itself (RFC 5321 §5.1).
pub async fn mail_hosts(state: &AppState, domain: &str) -> Result<Vec<String>, Failure> {
    let resolver = state
        .mail
        .resolver()
        .ok_or_else(|| Failure::temporary("no DNS resolver"))?;
    match resolver
        .mx_lookup(domain, None::<&mail_auth::NoCache>)
        .await
    {
        Ok(set) => {
            let hosts: Vec<String> = set
                .records
                .iter()
                .flat_map(|mx| mx.exchanges.iter())
                .map(|host| host.trim_end_matches('.').to_string())
                .collect();
            if hosts.iter().all(|host| host.is_empty()) {
                // RFC 7505 "null MX": the domain takes no mail.
                return Err(Failure::permanent(format!("{domain} accepts no mail")));
            }
            Ok(hosts.into_iter().filter(|host| !host.is_empty()).collect())
        }
        Err(mail_auth::Error::Dns(mail_auth::DnsError::RecordNotFound(code))) => {
            if u16::from(code) == 3 {
                Err(Failure::permanent(format!(
                    "the domain {domain} does not exist"
                )))
            } else {
                Ok(vec![domain.to_string()])
            }
        }
        Err(error) => Err(Failure::temporary(format!(
            "cannot look up the mail servers of {domain}: {error}"
        ))),
    }
}

async fn to_host(
    host: &str,
    port: u16,
    helo: &str,
    envelope: &Envelope,
    raw: &[u8],
) -> Result<(), Failure> {
    // Servers talk TLS when both can; a self-made certificate still counts
    // (what mail servers do among themselves).
    let tls = TlsParameters::builder(host.to_string())
        .dangerous_accept_invalid_certs(true)
        .dangerous_accept_invalid_hostnames(true)
        .build_rustls()
        .map_err(|e| Failure::temporary(format!("{host}: {e}")))?;
    let transport = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
        .port(port)
        .tls(Tls::Opportunistic(tls))
        .hello_name(ClientId::Domain(helo.to_string()))
        .timeout(Some(Duration::from_secs(120)))
        .build();
    transport
        .send_raw(envelope, raw)
        .await
        .map(|_| ())
        .map_err(|error| Failure::from_smtp(host, error))
}

/// Can this server reach other mail servers on port 25? Many home and cloud
/// networks block it. `Ok` carries the server that answered.
pub async fn probe_port_25(state: &AppState) -> Result<String, String> {
    let hosts = match state.mail.direct_override() {
        Some((host, _)) => vec![host],
        None => mail_hosts(state, "gmail.com")
            .await
            .map_err(|failure| failure.detail)?,
    };
    let port = state.mail.direct_override().map(|(_, p)| p).unwrap_or(25);
    let host = hosts.first().cloned().unwrap_or_default();
    let connect = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await;
    let stream = match connect {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => return Err(format!("{host}:{port}: {error}")),
        Err(_) => {
            return Err(format!(
            "{host}:{port} did not answer within 10 seconds: the network blocks outgoing port 25"
        ))
        }
    };
    let mut reader = tokio::io::BufReader::new(stream);
    let mut banner = String::new();
    match tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut banner)).await {
        Ok(Ok(_)) if banner.starts_with("220") => Ok(format!("{host} answered")),
        _ => Err(format!(
            "{host}:{port} took the connection but sent no greeting"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pauses_grow_to_four_hours() {
        assert_eq!(backoff(1), 5 * 60 * 1000);
        assert_eq!(backoff(2), 10 * 60 * 1000);
        assert_eq!(backoff(3), 20 * 60 * 1000);
        assert_eq!(backoff(6), 160 * 60 * 1000);
        assert_eq!(backoff(7), 240 * 60 * 1000);
        assert_eq!(backoff(40), 240 * 60 * 1000);
    }

    #[test]
    fn envelopes_need_addresses() {
        assert!(envelope("a@x.com", &["b@y.com".into()]).is_ok());
        assert!(envelope("a@x.com", &["nope".into()]).unwrap_err().permanent);
    }
}
