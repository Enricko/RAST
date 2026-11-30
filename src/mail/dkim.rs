//! DKIM: the mail domain's signing key, and the signature on mail RAST
//! sends. The key is RSA-2048 (what every receiving server checks); its
//! public half goes into DNS as `<selector>._domainkey.<domain>`.

use base64::Engine;
use mail_auth::{
    crypto::{RsaKey, Sha256},
    dkim::{generate::DkimKeyPair, DkimSigner},
    headers::HeaderWriter,
};
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs1KeyDer};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// Settings: the key ([`Dkim`]).
const DKIM: &str = "mail.dkim";

/// Headers the signature covers (those a message has).
const SIGNED: &[&str] = &[
    "From",
    "Reply-To",
    "Subject",
    "Date",
    "To",
    "Cc",
    "Message-ID",
    "In-Reply-To",
    "References",
    "MIME-Version",
    "Content-Type",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Dkim {
    pub domain: String,
    pub selector: String,
    /// PKCS#1 DER, base64, sealed with RAST's key.
    pub private_key: String,
    /// SubjectPublicKeyInfo DER, base64 (the DNS record's `p=`).
    pub public_key: String,
    pub created_at: i64,
}

impl Dkim {
    /// The DNS name of the key record.
    pub fn record_name(&self) -> String {
        format!("{}._domainkey.{}", self.selector, self.domain)
    }

    /// The key record's text.
    pub fn record_value(&self) -> String {
        format!("v=DKIM1; k=rsa; p={}", self.public_key)
    }
}

/// The key for the mail domain, when one was made for it.
pub async fn get(pool: &SqlitePool) -> Option<Dkim> {
    let dkim: Dkim = db::get_setting(pool, DKIM)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())?;
    (Some(dkim.domain.as_str()) == super::domain(pool).await.as_deref()).then_some(dkim)
}

/// Make a new key for the mail domain (the old one stops being used).
pub async fn generate(state: &AppState) -> AppResult<Dkim> {
    let domain = super::domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("set the mail domain first"))?;
    let pair = tokio::task::spawn_blocking(|| DkimKeyPair::generate_rsa(2048))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(|e| AppError::internal(format!("cannot make a DKIM key: {e}")))?;
    let (private, public) = pair.into_inner();
    let b64 = base64::engine::general_purpose::STANDARD;
    let sealed = state
        .secrets
        .encrypt_str(&b64.encode(&private))
        .map_err(|e| AppError::internal(format!("cannot seal the DKIM key: {e}")))?;
    // A selector named after when the key was made: a new key never reuses
    // a name that receiving servers may still have cached.
    let now = chrono::Utc::now();
    let selector = format!("rast{}", now.format("%Y%m%d%H%M"));
    let dkim = Dkim {
        domain,
        selector,
        private_key: sealed,
        public_key: b64.encode(spki_from_pkcs1(&public)),
        created_at: db::now_ms(),
    };
    let raw = serde_json::to_string(&dkim).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(&state.db, DKIM, &raw).await?;
    Ok(dkim)
}

/// `raw` with a DKIM-Signature on top, when the domain has a key and the
/// message is from it; `raw` as it is otherwise.
pub async fn sign(state: &AppState, from_domain: &str, raw: Vec<u8>) -> Vec<u8> {
    let Some(dkim) = get(&state.db).await else {
        return raw;
    };
    if !dkim.domain.eq_ignore_ascii_case(from_domain) {
        return raw;
    }
    match signature(state, &dkim, &raw) {
        Ok(header) => {
            let mut signed = header.into_bytes();
            signed.extend_from_slice(&raw);
            signed
        }
        Err(error) => {
            tracing::warn!(%error, "mail: DKIM signing failed; sending unsigned");
            raw
        }
    }
}

fn signature(state: &AppState, dkim: &Dkim, raw: &[u8]) -> Result<String, String> {
    let private = state
        .secrets
        .decrypt_string(&dkim.private_key)
        .map_err(|_| "the DKIM key cannot be read".to_string())?;
    let der = base64::engine::general_purpose::STANDARD
        .decode(private.trim())
        .map_err(|e| e.to_string())?;
    let key = RsaKey::<Sha256>::from_key_der(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der)))
        .map_err(|e| e.to_string())?;
    let present: Vec<&str> = SIGNED
        .iter()
        .copied()
        .filter(|name| has_header(raw, name))
        .collect();
    DkimSigner::from_key(key)
        .domain(dkim.domain.as_str())
        .selector(dkim.selector.as_str())
        .headers(present)
        .sign(raw)
        .map(|signature| signature.to_header())
        .map_err(|e| e.to_string())
}

/// Whether the message's header block has `name:`.
fn has_header(raw: &[u8], name: &str) -> bool {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    raw[..end].split(|&b| b == b'\n').any(|line| {
        line.len() > name.len()
            && line[name.len()] == b':'
            && line[..name.len()].eq_ignore_ascii_case(name.as_bytes())
    })
}

/// An RSA public key in the form DNS records carry it (SubjectPublicKeyInfo
/// around the PKCS#1 key).
fn spki_from_pkcs1(pkcs1: &[u8]) -> Vec<u8> {
    // AlgorithmIdentifier { rsaEncryption, NULL }
    const ALGORITHM: &[u8] = &[
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00,
    ];
    let mut bits = vec![0x03];
    bits.extend(der_len(pkcs1.len() + 1));
    bits.push(0);
    bits.extend_from_slice(pkcs1);
    let mut out = vec![0x30];
    out.extend(der_len(ALGORITHM.len() + bits.len()));
    out.extend_from_slice(ALGORITHM);
    out.extend(bits);
    out
}

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        return vec![len as u8];
    }
    let bytes: Vec<u8> = len
        .to_be_bytes()
        .into_iter()
        .skip_while(|&b| b == 0)
        .collect();
    let mut out = vec![0x80 | bytes.len() as u8];
    out.extend(bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_keys_are_wrapped_for_dns() {
        let pair = DkimKeyPair::generate_rsa(1024).expect("key");
        let spki = spki_from_pkcs1(pair.public_key());
        // SEQUENCE … rsaEncryption … BIT STRING holding the PKCS#1 key.
        assert_eq!(spki[0], 0x30);
        assert!(spki
            .windows(9)
            .any(|w| w == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]));
        assert!(spki.ends_with(pair.public_key()));
        assert_eq!(der_len(5), vec![5]);
        assert_eq!(der_len(270), vec![0x82, 0x01, 0x0e]);
    }

    #[test]
    fn headers_are_found_in_the_header_block_only() {
        let raw = b"From: a@x.com\r\nSubject: hi\r\n\r\nCc: not a header\r\n";
        assert!(has_header(raw, "From"));
        assert!(has_header(raw, "subject"));
        assert!(!has_header(raw, "Cc"));
    }

    #[test]
    fn signatures_carry_the_domain_and_selector() {
        let pair = DkimKeyPair::generate_rsa(1024).expect("key");
        let key = RsaKey::<Sha256>::from_key_der(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(
            pair.private_key().to_vec(),
        )))
        .expect("key");
        let header = DkimSigner::from_key(key)
            .domain("example.com")
            .selector("rast1")
            .headers(["From", "Subject"])
            .sign(b"From: a@example.com\r\nSubject: hi\r\n\r\nhello\r\n")
            .expect("signed")
            .to_header();
        assert!(
            header.starts_with("DKIM-Signature: v=1; a=rsa-sha256;"),
            "{header}"
        );
        assert!(header.contains("d=example.com"));
        assert!(header.contains("s=rast1"));
    }
}
