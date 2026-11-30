//! The DNS records the ways mail comes and goes need, and what DNS says
//! about them now (Control Panel → Mail → DNS records).

use std::{net::IpAddr, time::Duration};

use mail_auth::{
    hickory_resolver::proto::rr::{Name, RData},
    spf::verify::SpfParameters,
    MessageAuthenticator, NoCache, SpfResult,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

use super::SendMode;

const CLOUDFLARE_SPF: &str = "include:_spf.mx.cloudflare.net";
const LOOKUP: Duration = Duration::from_secs(6);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    /// MX, A, TXT or PTR.
    pub kind: &'static str,
    pub name: String,
    /// What it should hold (or what to put there).
    pub value: String,
    /// What it is for, in a few words.
    pub purpose: String,
    /// What DNS holds now.
    pub found: Vec<String>,
    /// "ok", "missing", "different" or "info" (nothing to check).
    pub state: &'static str,
    pub note: String,
}

impl Record {
    fn new(
        kind: &'static str,
        name: impl Into<String>,
        value: impl Into<String>,
        purpose: &str,
    ) -> Self {
        Self {
            kind,
            name: name.into(),
            value: value.into(),
            purpose: purpose.into(),
            found: Vec::new(),
            state: "info",
            note: String::new(),
        }
    }
}

/// Every record the current setup needs, checked against DNS.
pub async fn records(state: &AppState) -> AppResult<Value> {
    let domain = super::domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("set the mail domain first"))?;
    let hostname = super::hostname(&state.db).await;
    let server = super::server(&state.db).await;
    let mode = super::send_mode(&state.db).await;
    let smtp = super::smtp(&state.db).await;
    let cloudflare_out = mode == SendMode::Relay
        && smtp
            .as_ref()
            .is_some_and(|s| s.host.eq_ignore_ascii_case(super::Smtp::CLOUDFLARE_HOST));
    let worker = super::inbound_secret(state).await.is_some();
    let dkim = super::dkim::get(&state.db).await;
    let resolver = state.mail.resolver();
    let mut records = Vec::new();

    // Where mail for the domain goes.
    let mut mx = if server.receive && worker {
        Record::new(
            "MX",
            domain.as_str(),
            format!("10 {hostname}"),
            "Mail for the domain comes to this server (or to Cloudflare Email Routing: one of the two)",
        )
    } else if server.receive {
        Record::new(
            "MX",
            domain.as_str(),
            format!("10 {hostname}"),
            "Mail for the domain comes to this server",
        )
    } else if worker {
        Record::new(
            "MX",
            domain.as_str(),
            "route1/2/3.mx.cloudflare.net (Cloudflare Email Routing adds them)",
            "Mail for the domain goes to Cloudflare Email Routing",
        )
    } else {
        Record::new(
            "MX",
            domain.as_str(),
            "your mail service's servers",
            "Where mail for the domain goes",
        )
    };
    if let Some(resolver) = resolver {
        mx.found = mx_of(resolver, &domain).await;
        let here = mx
            .found
            .iter()
            .any(|h| h.ends_with(&format!(" {hostname}")));
        let cloudflare = mx.found.iter().any(|h| h.contains("mx.cloudflare.net"));
        mx.state = if mx.found.is_empty() {
            "missing"
        } else if server.receive && worker {
            if here || cloudflare {
                "ok"
            } else {
                "different"
            }
        } else if server.receive {
            if here {
                "ok"
            } else {
                "different"
            }
        } else if worker {
            if mx.found.iter().any(|h| h.contains("mx.cloudflare.net")) {
                "ok"
            } else {
                "different"
            }
        } else {
            "info"
        };
    }
    if server.receive
        && worker
        && mx.state == "ok"
        && !mx
            .found
            .iter()
            .any(|h| h.ends_with(&format!(" {hostname}")))
    {
        mx.note = format!(
            "mail goes to Cloudflare Email Routing; point MX at {hostname} to have it come here instead"
        );
    }
    records.push(mx);

    // The server's own name, when other servers talk to it.
    let mut addresses: Vec<IpAddr> = Vec::new();
    if server.receive || mode == SendMode::Direct {
        let mut a = Record::new(
            "A",
            hostname.as_str(),
            "this server's public IP address",
            "The mail server's address",
        );
        if let Some(resolver) = resolver {
            addresses = ips_of(resolver, &hostname).await;
            a.found = addresses.iter().map(ToString::to_string).collect();
            a.state = if a.found.is_empty() { "missing" } else { "ok" };
            if let Some(ip) = addresses.iter().find(|ip| is_private(**ip)) {
                a.state = "different";
                a.note = format!("{ip} is a private address: other mail servers cannot reach it");
            }
        }
        records.push(a);
    }

    // SPF: who may send for the domain.
    let mut includes = Vec::new();
    if mode == SendMode::Direct {
        includes.push(format!("a:{hostname}"));
    }
    if cloudflare_out || worker {
        includes.push(CLOUDFLARE_SPF.to_string());
    }
    if mode == SendMode::Relay && !cloudflare_out {
        includes.push("(your SMTP service's include)".to_string());
    }
    let suggested = format!("v=spf1 {} ~all", includes.join(" ")).replace("  ", " ");
    let mut spf = Record::new(
        "TXT",
        domain.as_str(),
        suggested,
        "SPF: the servers that may send the domain's mail",
    );
    if let Some(resolver) = resolver {
        spf.found = txt_of(resolver, &domain)
            .await
            .into_iter()
            .filter(|t| t.to_ascii_lowercase().starts_with("v=spf1"))
            .collect();
        spf.state = match spf.found.first() {
            None => "missing",
            Some(found) => {
                let lower = found.to_ascii_lowercase();
                let mut ok = true;
                if cloudflare_out || worker {
                    ok &= lower.contains("_spf.mx.cloudflare.net");
                }
                if mode == SendMode::Direct {
                    if addresses.is_empty() {
                        ok = false;
                    }
                    let sender = format!("postmaster@{domain}");
                    let mut refused = Vec::new();
                    for ip in &addresses {
                        let result = resolver
                            .verify_spf(SpfParameters::mail_from(
                                *ip, &hostname, &hostname, &sender,
                            ))
                            .await;
                        if result.result() != SpfResult::Pass {
                            refused.push(format!("{ip} ({})", result.result()));
                        }
                    }
                    if !refused.is_empty() {
                        ok = false;
                        spf.note = format!("SPF does not allow {} yet", refused.join(", "));
                    }
                }
                if ok {
                    "ok"
                } else {
                    "different"
                }
            }
        };
        if spf.found.len() > 1 {
            spf.state = "different";
            spf.note = "a domain may have only one SPF record: merge them".into();
        }
    }
    records.push(spf);

    // DKIM: the key mail RAST sends is signed with.
    match &dkim {
        Some(key) => {
            let mut record = Record::new(
                "TXT",
                key.record_name(),
                key.record_value(),
                "DKIM: proves mail from the domain is genuine",
            );
            if let Some(resolver) = resolver {
                record.found = txt_of(resolver, &key.record_name()).await;
                let joined: String = record.found.join("").split_whitespace().collect();
                record.state = if record.found.is_empty() {
                    "missing"
                } else if joined.contains(&format!("p={}", key.public_key)) {
                    "ok"
                } else {
                    "different"
                };
            }
            records.push(record);
        }
        None if mode == SendMode::Direct => {
            let mut record = Record::new(
                "TXT",
                format!("<selector>._domainkey.{domain}"),
                "make a DKIM key first",
                "DKIM: proves mail from the domain is genuine",
            );
            record.state = "missing";
            records.push(record);
        }
        None if cloudflare_out => {
            records.push(Record::new(
                "TXT",
                format!("cf2024-1._domainkey.{domain}"),
                "added by Cloudflare Email Sending",
                "DKIM: proves mail from the domain is genuine",
            ));
        }
        None => {}
    }

    // DMARC: what receivers do with mail that fails the checks.
    let dmarc_name = format!("_dmarc.{domain}");
    let mut dmarc = Record::new(
        "TXT",
        dmarc_name.as_str(),
        format!("v=DMARC1; p=quarantine; rua=mailto:postmaster@{domain}"),
        "DMARC: what to do with mail that fails SPF and DKIM",
    );
    if let Some(resolver) = resolver {
        dmarc.found = txt_of(resolver, &dmarc_name)
            .await
            .into_iter()
            .filter(|t| t.to_ascii_lowercase().starts_with("v=dmarc1"))
            .collect();
        dmarc.state = if dmarc.found.is_empty() {
            "missing"
        } else {
            "ok"
        };
    }
    records.push(dmarc);

    // Reverse DNS: big providers refuse mail from addresses without it.
    if mode == SendMode::Direct {
        const PURPOSE: &str =
            "Reverse DNS: set by whoever gives you the IP address (hosting provider or ISP)";
        if addresses.is_empty() {
            records.push(Record::new(
                "PTR",
                "this server's IP address",
                hostname.as_str(),
                PURPOSE,
            ));
        }
        for ip in &addresses {
            let mut ptr = Record::new("PTR", ip.to_string(), hostname.as_str(), PURPOSE);
            if let Some(resolver) = resolver {
                if let Ok(Ok(names)) =
                    tokio::time::timeout(LOOKUP, resolver.ptr_lookup(*ip, None::<&NoCache>)).await
                {
                    ptr.found = names
                        .records
                        .iter()
                        .map(|n| n.trim_end_matches('.').to_string())
                        .collect();
                }
                ptr.state = if ptr.found.is_empty() {
                    "missing"
                } else if ptr.found.iter().any(|n| n.eq_ignore_ascii_case(&hostname)) {
                    "ok"
                } else {
                    "different"
                };
            }
            records.push(ptr);
        }
    }

    Ok(json!({
        "domain": domain,
        "hostname": hostname,
        "resolver": resolver.is_some(),
        "records": records,
    }))
}

async fn txt_of(resolver: &MessageAuthenticator, name: &str) -> Vec<String> {
    let Ok(name) = Name::from_str_relaxed(name) else {
        return Vec::new();
    };
    let Ok(Ok(lookup)) = tokio::time::timeout(LOOKUP, resolver.resolver().txt_lookup(name)).await
    else {
        return Vec::new();
    };
    lookup
        .answers()
        .iter()
        .filter_map(|record| match &record.data {
            RData::TXT(txt) => Some(
                txt.txt_data
                    .iter()
                    .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect()
}

async fn mx_of(resolver: &MessageAuthenticator, domain: &str) -> Vec<String> {
    match tokio::time::timeout(LOOKUP, resolver.mx_lookup(domain, None::<&NoCache>)).await {
        Ok(Ok(set)) => set
            .records
            .iter()
            .flat_map(|mx| {
                mx.exchanges
                    .iter()
                    .map(move |host| format!("{} {}", mx.preference, host.trim_end_matches('.')))
            })
            .collect(),
        _ => Vec::new(),
    }
}

async fn ips_of(resolver: &MessageAuthenticator, host: &str) -> Vec<IpAddr> {
    let mut ips = Vec::new();
    if let Ok(Ok(set)) =
        tokio::time::timeout(LOOKUP, resolver.ipv4_lookup(host, None::<&NoCache>)).await
    {
        ips.extend(set.records.iter().map(|ip| IpAddr::V4(*ip)));
    }
    if let Ok(Ok(set)) =
        tokio::time::timeout(LOOKUP, resolver.ipv6_lookup(host, None::<&NoCache>)).await
    {
        ips.extend(set.records.iter().map(|ip| IpAddr::V6(*ip)));
    }
    ips
}

fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            // 100.64.0.0/10 is carrier-grade NAT.
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || (a == 100 && b & 0xc0 == 64)
        }
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_addresses_are_spotted() {
        assert!(is_private("192.168.1.6".parse().unwrap()));
        assert!(is_private("100.64.0.1".parse().unwrap()));
        assert!(!is_private("203.0.113.9".parse().unwrap()));
        assert!(is_private("fd00::1".parse().unwrap()));
    }
}
