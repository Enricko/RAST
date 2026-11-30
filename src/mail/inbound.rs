//! Mail arriving from the Cloudflare Email Worker: `POST /api/mail/inbound`
//! with the raw message as the body and four headers. The Worker signs
//! `time \n from \n to \n` followed by the body with HMAC-SHA256 and the
//! secret Control Panel → Mail made; RAST answers 404 for an address it
//! does not have (the Worker refuses the message then).

use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;

use crate::{
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
};

use super::store::{self, Keep};

pub const HEADER_FROM: &str = "x-rast-mail-from";
pub const HEADER_TO: &str = "x-rast-mail-to";
pub const HEADER_TIME: &str = "x-rast-mail-time";
pub const HEADER_SIGNATURE: &str = "x-rast-mail-signature";
/// How far the Worker's clock may be from RAST's.
const SKEW_SECS: i64 = 15 * 60;

/// The Worker Control Panel → Mail hands out (Cloudflare: Workers → Create
/// → paste; Settings → Variables: `RAST_MAIL_URL`, secret
/// `RAST_MAIL_SECRET`; Email Routing sends addresses to it).
pub const WORKER: &str = r#"// RAST Mail: passes the mail Cloudflare Email Routing receives to RAST.
// Variables: RAST_MAIL_URL (text) and RAST_MAIL_SECRET (secret).
export default {
  async email(message, env) {
    if (message.rawSize > 25 * 1024 * 1024) {
      message.setReject("Message too large");
      return;
    }
    const body = new Uint8Array(await new Response(message.raw).arrayBuffer());
    const time = String(Math.floor(Date.now() / 1000));
    const head = new TextEncoder().encode(`${time}\n${message.from}\n${message.to}\n`);
    const signed = new Uint8Array(head.length + body.length);
    signed.set(head);
    signed.set(body, head.length);
    const key = await crypto.subtle.importKey(
      "raw", new TextEncoder().encode(env.RAST_MAIL_SECRET),
      { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
    const mac = new Uint8Array(await crypto.subtle.sign("HMAC", key, signed));
    const signature = [...mac].map((b) => b.toString(16).padStart(2, "0")).join("");
    const answer = await fetch(env.RAST_MAIL_URL, {
      method: "POST",
      headers: {
        "content-type": "message/rfc822",
        "x-rast-mail-from": message.from,
        "x-rast-mail-to": message.to,
        "x-rast-mail-time": time,
        "x-rast-mail-signature": signature,
      },
      body,
    });
    if (answer.status === 404) {
      message.setReject("No such address here");
    } else if (answer.status === 413) {
      message.setReject("Message too large");
    } else if (!answer.ok) {
      throw new Error(`RAST answered ${answer.status}`);
    }
  },
};
"#;

/// The signature the Worker sends.
pub fn sign(secret: &str, time: &str, from: &str, to: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{time}\n{from}\n{to}\n").as_bytes());
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn verify(secret: &str, time: &str, from: &str, to: &str, body: &[u8], signature: &str) -> bool {
    let Ok(given) = hex::decode(signature.trim()) else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{time}\n{from}\n{to}\n").as_bytes());
    mac.update(body);
    mac.verify_slice(&given).is_ok()
}

/// The posted message, before its signature is checked.
pub struct Posted<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub time: &'a str,
    pub signature: &'a str,
    pub body: &'a [u8],
}

/// Check and keep a message the Worker posted; returns its id.
pub async fn receive(state: &AppState, posted: Posted<'_>) -> AppResult<i64> {
    let secret = super::inbound_secret(state)
        .await
        .ok_or_else(|| AppError::unavailable("mail receiving is not set up"))?;
    let time: i64 = posted
        .time
        .trim()
        .parse()
        .map_err(|_| AppError::Unauthorized("bad signature"))?;
    if (db::now_ms() / 1000 - time).abs() > SKEW_SECS {
        return Err(AppError::Unauthorized("bad signature"));
    }
    if !verify(
        &secret,
        posted.time.trim(),
        posted.from,
        posted.to,
        posted.body,
        posted.signature,
    ) {
        return Err(AppError::Unauthorized("bad signature"));
    }
    let Some(address) = super::find(&state.db, posted.to).await? else {
        super::note_inbound(&state.db, posted.to, false, "no such address").await;
        return Err(AppError::NotFound("no such address"));
    };
    if !address.enabled {
        super::note_inbound(&state.db, posted.to, false, "the address is turned off").await;
        return Err(AppError::NotFound("no such address"));
    }
    let id = deliver(state, &address, posted.body, Some(posted.from), None).await?;
    super::note_inbound(&state.db, &address.address, true, "").await;
    Ok(id)
}

/// Put a message in an address's inbox (or spam), tell its holders.
/// `auth` is the DMARC verdict ("pass", "fail" or "") when the way it came
/// in checked it; otherwise Cloudflare's Authentication-Results counts.
pub async fn deliver(
    state: &AppState,
    address: &super::Address,
    raw: &[u8],
    envelope_from: Option<&str>,
    auth: Option<&str>,
) -> AppResult<i64> {
    if raw.len() > super::MAX_MESSAGE {
        return Err(AppError::PayloadTooLarge("message too large"));
    }
    let mut parsed = store::parse(raw);
    if let Some(verdict) = auth {
        parsed.auth = verdict.to_string();
    }
    if parsed.from.address.is_empty() {
        parsed.from.address = envelope_from.unwrap_or_default().to_string();
    }
    if store::already_received(&state.db, address.id, &parsed.message_id).await? {
        let id: i64 = sqlx::query_scalar(
            "SELECT id FROM mail_messages WHERE address_id = ? AND message_id = ? AND direction = 'in' LIMIT 1",
        )
        .bind(address.id)
        .bind(&parsed.message_id)
        .fetch_one(&state.db)
        .await?;
        return Ok(id);
    }
    let folder = if parsed.auth == "fail" {
        "spam"
    } else {
        "inbox"
    };
    let id = store::keep(
        state,
        Keep {
            address_id: address.id,
            direction: "in",
            folder,
            raw,
            parsed: &parsed,
            bcc: Vec::new(),
            seen: false,
            sent_by: None,
            status: "",
        },
    )
    .await?;
    super::changed(state, address.id).await;
    if folder == "inbox" {
        let users = super::holders(&state.db, address.id).await?;
        let sender = if parsed.from.name.is_empty() {
            parsed.from.address.clone()
        } else {
            parsed.from.name.clone()
        };
        let subject = if parsed.subject.is_empty() {
            "(no subject)".to_string()
        } else {
            parsed.subject.clone()
        };
        let body = if address.is_shared() {
            format!("{} · {subject}", address.address)
        } else {
            subject
        };
        notifications::create_for_users(
            &state.db,
            &state.events,
            users,
            NewNotification::new("mail", "Mail", "info", sender)
                .body(body)
                .action("mail", Some(json!({ "message": id }))),
        )
        .await;
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_cover_the_envelope_and_the_body() {
        let signature = sign(
            "s3cret",
            "1700000000",
            "a@x.com",
            "dev@lufria.tech",
            b"Subject: hi\r\n\r\nyo",
        );
        assert!(verify(
            "s3cret",
            "1700000000",
            "a@x.com",
            "dev@lufria.tech",
            b"Subject: hi\r\n\r\nyo",
            &signature
        ));
        assert!(!verify(
            "s3cret",
            "1700000000",
            "a@x.com",
            "boss@lufria.tech",
            b"Subject: hi\r\n\r\nyo",
            &signature
        ));
        assert!(!verify(
            "s3cret",
            "1700000001",
            "a@x.com",
            "dev@lufria.tech",
            b"Subject: hi\r\n\r\nyo",
            &signature
        ));
        assert!(!verify(
            "other",
            "1700000000",
            "a@x.com",
            "dev@lufria.tech",
            b"Subject: hi\r\n\r\nyo",
            &signature
        ));
        assert!(!verify(
            "s3cret",
            "1700000000",
            "a@x.com",
            "dev@lufria.tech",
            b"Subject: hi\r\n\r\nyo!",
            &signature
        ));
        assert!(!verify(
            "s3cret",
            "1700000000",
            "a@x.com",
            "dev@lufria.tech",
            b"x",
            "zz"
        ));
    }

    #[test]
    fn the_worker_signs_what_rast_checks() {
        assert!(WORKER.contains("`${time}\\n${message.from}\\n${message.to}\\n`"));
        for header in [HEADER_FROM, HEADER_TO, HEADER_TIME, HEADER_SIGNATURE] {
            assert!(WORKER.contains(&format!("\"{header}\"")), "{header}");
        }
    }
}
