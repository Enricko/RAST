//! A session's network rules (`docs/BROWSER-DESIGN.md` §18.6): the deny sets
//! built from the host's addresses, the nftables ruleset that runs inside the
//! session's network namespace and its read-back check, the `IPAddressDeny`
//! value of the browser and pasta units, the bound `resolv.conf` and `hosts`
//! files, and pasta's argument list.
//!
//! Everything here is pure: the helper reads `ip -j addr`, runs `nft` and
//! `pasta`, and passes the text in and out. Every doubt refuses (fail
//! closed): an empty or odd address list, a ruleset read back with any
//! difference. Messages name the part that is wrong and never an address.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};

use serde::Deserialize;
use serde_json::{json, Value};

/// The nftables table inside the session's netns.
pub const NFT_TABLE: &str = "rast";
/// The pasta program the net unit runs.
pub const PASTA_PATH: &str = "/usr/bin/pasta";
/// The user the net unit runs pasta as (`User=`), with the ambient
/// capabilities it needs to join the holder's netns (§18.7).
pub const PASTA_USER: &str = "rast-ses-net";
/// The tap's name inside the netns.
pub const TAP_NAME: &str = "tap0";

/// The most addresses one host list holds; more is odd and refuses.
pub const MAX_ADDRESSES: usize = 1024;
/// The largest `ip -j addr` answer read.
pub const MAX_ADDR_JSON: usize = 4 << 20;
/// IPv4 on-link prefixes shorter than this count as the address alone.
pub const MIN_V4_PREFIX: u8 = 16;
/// IPv6 on-link prefixes shorter than this count as the address alone, and
/// the address then denies its [`HOST_V6_PREFIX`] block.
pub const MIN_V6_PREFIX: u8 = 48;
/// An IPv6 host address denies at least this wide a block (a /56): a delegated
/// prefix is handed out in /64s, so the address alone leaves its neighbours
/// in the same site reachable. Longer prefixes widen to it; shorter ones
/// (down to [`MIN_V6_PREFIX`]) stay as they are.
pub const HOST_V6_PREFIX: u8 = 56;
/// The most route entries one `ip -j route show table all` answer holds (per
/// family); more is odd and refuses.
pub const MAX_ROUTES: usize = 4096;
/// A route shorter than this is left out of the deny sets (see
/// [`parse_ip_route_json`]): /8 for IPv4, /16 for IPv6.
const MIN_ROUTE_V4: u8 = 8;
const MIN_ROUTE_V6: u8 = 16;
/// The longest `IPAddressDeny=` value a start takes: 64 KiB.
pub const MAX_DENY_TEXT: usize = 64 << 10;
/// The largest `ip -j route` answer read.
pub const MAX_ROUTE_JSON: usize = 4 << 20;

/// §9's fixed IPv4 ranges: loopback, "this network", private, CGNAT,
/// link-local (cloud metadata included), multicast, the IETF protocol
/// assignments (192.0.0.0/24), the benchmarking range (198.18.0.0/15), the
/// reserved class E (240.0.0.0/4, the broadcast address included).
pub const FIXED_V4: [([u8; 4], u8); 11] = [
    ([127, 0, 0, 0], 8),
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([172, 16, 0, 0], 12),
    ([192, 168, 0, 0], 16),
    ([169, 254, 0, 0], 16),
    ([192, 0, 0, 0], 24),
    ([198, 18, 0, 0], 15),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

/// §9's fixed IPv6 ranges: the unspecified address and loopback, unique
/// local, link-local, the deprecated site-local range, multicast, and the
/// IPv4-mapped, NAT64 (both) and 6to4 prefixes, which embed IPv4 addresses.
pub const FIXED_V6: [([u16; 8], u8); 10] = [
    ([0, 0, 0, 0, 0, 0, 0, 0], 128),
    ([0, 0, 0, 0, 0, 0, 0, 1], 128),
    ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),
    ([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),
    ([0x64, 0xff9b, 0, 0, 0, 0, 0, 0], 96),
    ([0x64, 0xff9b, 1, 0, 0, 0, 0, 0], 48),
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
];

/// The public resolvers of the bound `resolv.conf`: Cloudflare's and Quad9's,
/// IPv4 and IPv6. glibc reads the first three, so those cover both providers
/// and both families.
pub const RESOLVERS: [&str; 8] = [
    "1.1.1.1",
    "9.9.9.9",
    "2606:4700:4700::1111",
    "2620:fe::fe",
    "1.0.0.1",
    "149.112.112.112",
    "2606:4700:4700::1001",
    "2620:fe::9",
];

/// Why a start's network rules cannot be built or trusted. [`code`] is the
/// helper's refusal code.
///
/// [`code`]: NetRulesError::code
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum NetRulesError {
    /// The host reports no address at all.
    #[error("the host's address list is empty")]
    Empty,
    /// An address list the parser does not understand.
    #[error("the host's address list is not understood: {0}")]
    Addresses(String),
    /// The ruleset read back is not the one that was loaded.
    #[error("the ruleset read back differs: {0}")]
    Mismatch(String),
    /// An argument for pasta is out of range.
    #[error("{0}")]
    BadRequest(String),
}

impl NetRulesError {
    /// The refusal code of the helper's `session` area (§18.3).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Empty | Self::Addresses(_) => "addresses",
            Self::Mismatch(_) => "nft_mismatch",
            Self::BadRequest(_) => "bad_request",
        }
    }
}

fn odd(what: impl Into<String>) -> NetRulesError {
    NetRulesError::Addresses(what.into())
}

fn mismatch(what: impl Into<String>) -> NetRulesError {
    NetRulesError::Mismatch(what.into())
}

// ---------------------------------------------------------------- ranges

/// Sorted, disjoint, non-adjacent inclusive ranges of one address family,
/// as integers (IPv4 in the low 32 bits).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Ranges(Vec<(u128, u128)>);

/// The low `host_bits` bits set.
fn host_mask(host_bits: u32) -> u128 {
    if host_bits >= 128 {
        u128::MAX
    } else {
        (1u128 << host_bits) - 1
    }
}

/// The first and last address of `addr`'s network of `len` bits in a family
/// of `bits` bits.
fn net_range(addr: u128, len: u32, bits: u32) -> (u128, u128) {
    let mask = host_mask(bits - len);
    let start = addr & !mask;
    (start, start | mask)
}

impl Ranges {
    fn from_unsorted(mut list: Vec<(u128, u128)>) -> Self {
        list.sort_unstable();
        let mut out: Vec<(u128, u128)> = Vec::with_capacity(list.len());
        for (start, end) in list {
            match out.last_mut() {
                Some(last) if start <= last.1.saturating_add(1) => last.1 = last.1.max(end),
                _ => out.push((start, end)),
            }
        }
        Self(out)
    }

    fn union(&self, other: &Self) -> Self {
        let mut all = self.0.clone();
        all.extend_from_slice(&other.0);
        Self::from_unsorted(all)
    }

    /// What `self` holds that `other` does not.
    fn minus(&self, other: &Self) -> Self {
        let mut out = Vec::new();
        for &(start, end) in &self.0 {
            let mut cur = start;
            let mut done = false;
            for &(other_start, other_end) in &other.0 {
                if other_end < cur {
                    continue;
                }
                if other_start > end {
                    break;
                }
                if other_start > cur {
                    out.push((cur, other_start - 1));
                }
                if other_end >= end {
                    done = true;
                    break;
                }
                cur = other_end + 1;
            }
            if !done {
                out.push((cur, end));
            }
        }
        Self(out)
    }

    fn contains(&self, x: u128) -> bool {
        self.0.iter().any(|&(s, e)| s <= x && x <= e)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The fewest prefixes (start, length) that cover the ranges exactly.
    fn prefixes(&self, bits: u32) -> Vec<(u128, u32)> {
        let mut out = Vec::new();
        for &(start, end) in &self.0 {
            let mut cur = start;
            loop {
                let mut k = if cur == 0 {
                    bits
                } else {
                    cur.trailing_zeros().min(bits)
                };
                while k > 0 && cur + host_mask(k) > end {
                    k -= 1;
                }
                out.push((cur, bits - k));
                let last = cur + host_mask(k);
                if last >= end {
                    break;
                }
                cur = last + 1;
            }
        }
        out
    }
}

fn fmt_v4(value: u128, len: u32) -> String {
    let ip = Ipv4Addr::from(value as u32);
    if len == 32 {
        ip.to_string()
    } else {
        format!("{ip}/{len}")
    }
}

/// RFC 5952 text, never the dotted form Rust prints for IPv4-mapped
/// addresses (`::ffff:0:0/96`, as §18.6 writes it).
fn fmt_v6_addr(value: u128) -> String {
    let segments: [u16; 8] = std::array::from_fn(|i| (value >> (112 - 16 * i)) as u16);
    // The longest run of zero groups, at least two long; the first on a tie.
    let (mut best_at, mut best_len) = (0, 0);
    let mut i = 0;
    while i < 8 {
        if segments[i] == 0 {
            let at = i;
            while i < 8 && segments[i] == 0 {
                i += 1;
            }
            if i - at > best_len {
                (best_at, best_len) = (at, i - at);
            }
        } else {
            i += 1;
        }
    }
    let group = |s: &[u16]| {
        s.iter()
            .map(|g| format!("{g:x}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    if best_len < 2 {
        return group(&segments);
    }
    format!(
        "{}::{}",
        group(&segments[..best_at]),
        group(&segments[best_at + best_len..])
    )
}

fn fmt_v6(value: u128, len: u32) -> String {
    let text = fmt_v6_addr(value);
    if len == 128 {
        text
    } else {
        format!("{text}/{len}")
    }
}

fn elements_v4(ranges: &Ranges) -> Vec<String> {
    ranges
        .prefixes(32)
        .into_iter()
        .map(|(a, l)| fmt_v4(a, l))
        .collect()
}

fn elements_v6(ranges: &Ranges) -> Vec<String> {
    ranges
        .prefixes(128)
        .into_iter()
        .map(|(a, l)| fmt_v6(a, l))
        .collect()
}

// ---------------------------------------------------------- host addresses

/// One address of the host and its on-link prefix length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostAddress {
    pub addr: IpAddr,
    pub prefix_len: u8,
}

impl HostAddress {
    pub fn new(addr: IpAddr, prefix_len: u8) -> Self {
        Self { addr, prefix_len }
    }

    fn bits(&self) -> u8 {
        if self.addr.is_ipv4() {
            32
        } else {
            128
        }
    }

    /// Whether the prefix is shorter than §18.6 trusts, so the address
    /// counts alone (the start logs a warning).
    pub fn is_short(&self) -> bool {
        match self.addr {
            IpAddr::V4(_) => self.prefix_len < MIN_V4_PREFIX,
            IpAddr::V6(_) => self.prefix_len < MIN_V6_PREFIX,
        }
    }

    /// An address no interface holds: the unspecified address, a multicast
    /// address, or a prefix longer than the family allows.
    fn check(&self, index: usize) -> Result<(), NetRulesError> {
        if self.addr.is_unspecified() || self.addr.is_multicast() {
            return Err(odd(format!(
                "address {} is unspecified or multicast",
                index + 1
            )));
        }
        if self.prefix_len > self.bits() {
            return Err(odd(format!(
                "address {} has a prefix length of {}",
                index + 1,
                self.prefix_len
            )));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct IpInterface {
    #[serde(default)]
    addr_info: Vec<IpInfo>,
}

#[derive(Deserialize)]
struct IpInfo {
    family: String,
    local: String,
    prefixlen: u64,
    /// The far end of a point-to-point link.
    #[serde(default)]
    address: Option<String>,
}

/// The addresses in the text of `ip -j addr`. An unparseable text, a family
/// other than `inet` and `inet6`, an address that does not parse or does not
/// fit its family, a prefix out of range or more than [`MAX_ADDRESSES`]
/// addresses refuse. The far end of a point-to-point link counts as an
/// address of its own (one address long). No address at all is [`Empty`].
///
/// [`Empty`]: NetRulesError::Empty
pub fn parse_ip_addr_json(text: &str) -> Result<Vec<HostAddress>, NetRulesError> {
    if text.len() > MAX_ADDR_JSON {
        return Err(odd("the answer is too large"));
    }
    let interfaces: Vec<IpInterface> =
        serde_json::from_str(text).map_err(|_| odd("the answer is not a list of interfaces"))?;
    let mut out = Vec::new();
    for info in interfaces.iter().flat_map(|i| &i.addr_info) {
        let (local, bits) = match info.family.as_str() {
            "inet" => (info.local.parse::<Ipv4Addr>().map(IpAddr::V4), 32),
            "inet6" => (info.local.parse::<Ipv6Addr>().map(IpAddr::V6), 128),
            _ => return Err(odd("an address of an unknown family")),
        };
        let local = local.map_err(|_| odd("an address does not parse"))?;
        let prefix_len = u8::try_from(info.prefixlen)
            .ok()
            .filter(|p| *p <= bits)
            .ok_or_else(|| odd("a prefix length is out of range"))?;
        out.push(HostAddress::new(local, prefix_len));
        if let Some(peer) = &info.address {
            let peer = peer
                .parse::<IpAddr>()
                .map_err(|_| odd("a peer address does not parse"))?;
            if peer != local && peer.is_ipv4() == local.is_ipv4() {
                out.push(HostAddress::new(peer, bits));
            }
        }
        if out.len() > MAX_ADDRESSES {
            return Err(odd("the host has too many addresses"));
        }
    }
    if out.is_empty() {
        return Err(NetRulesError::Empty);
    }
    Ok(out)
}

/// The addresses whose prefix is too short to trust, for the start's warning.
pub fn short_prefixes(host: &[HostAddress]) -> Vec<HostAddress> {
    host.iter().copied().filter(HostAddress::is_short).collect()
}

// ------------------------------------------------------------------ routes

/// One destination of the host's routing tables: a network the host reaches
/// some other way than its default route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostRoute {
    pub net: IpAddr,
    pub prefix_len: u8,
}

/// The destinations of `ip -j -4 route show table all` (`v6` false) or
/// `ip -j -6 route show table all` (`v6` true): every entry with a
/// destination other than the default route, the `local` table (this host's
/// own addresses, broadcast addresses) and `throw`, `blackhole` and
/// `unreachable` entries included. The text is read as strictly as the
/// address list: not a list of objects, an entry without a destination, a
/// destination that does not parse or does not fit its family, a prefix out
/// of range, or more than [`MAX_ROUTES`] entries refuse.
pub fn parse_ip_route_json(text: &str, v6: bool) -> Result<Vec<HostRoute>, NetRulesError> {
    if text.len() > MAX_ROUTE_JSON {
        return Err(odd("the route answer is too large"));
    }
    let entries: Vec<Value> =
        serde_json::from_str(text).map_err(|_| odd("the route answer is not a list"))?;
    if entries.len() > MAX_ROUTES {
        return Err(odd("the host has too many routes"));
    }
    let bits: u8 = if v6 { 128 } else { 32 };
    let mut out = Vec::new();
    for entry in &entries {
        let dst = entry
            .as_object()
            .and_then(|o| o.get("dst"))
            .and_then(Value::as_str)
            .ok_or_else(|| odd("a route has no destination"))?;
        if dst == "default" {
            continue;
        }
        let (addr, len) = match dst.split_once('/') {
            Some((addr, len)) => (
                addr,
                len.parse::<u8>()
                    .ok()
                    .filter(|l| *l <= bits && !len.starts_with('+'))
                    .ok_or_else(|| odd("a route's prefix length is out of range"))?,
            ),
            None => (dst, bits),
        };
        let net = if v6 {
            addr.parse::<Ipv6Addr>().map(IpAddr::V6)
        } else {
            addr.parse::<Ipv4Addr>().map(IpAddr::V4)
        }
        .map_err(|_| odd("a route's destination does not parse"))?;
        // A default route written out (/0) and the halves and eighths of the
        // address space VPNs use to take over the default route (OpenVPN's
        // `0.0.0.0/1` + `128.0.0.0/1`, IPv6's `2000::/3`) are not denied:
        // that would deny the internet. The fixed ranges already cover the
        // private space inside them.
        if len >= if v6 { MIN_ROUTE_V6 } else { MIN_ROUTE_V4 } {
            out.push(HostRoute {
                net,
                prefix_len: len,
            });
        }
    }
    Ok(out)
}

// -------------------------------------------------------------- deny sets

/// The addresses a session may never reach: §9's ranges and every address of
/// the host with its on-link prefix, as merged ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenySets {
    v4: Ranges,
    v6: Ranges,
}

fn fixed_v4() -> Ranges {
    Ranges::from_unsorted(
        FIXED_V4
            .iter()
            .map(|(o, len)| net_range(u32::from_be_bytes(*o) as u128, *len as u32, 32))
            .collect(),
    )
}

fn fixed_v6() -> Ranges {
    Ranges::from_unsorted(
        FIXED_V6
            .iter()
            .map(|(s, len)| {
                let value = s.iter().fold(0u128, |acc, g| (acc << 16) | *g as u128);
                net_range(value, *len as u32, 128)
            })
            .collect(),
    )
}

/// The deny sets for a host with these addresses and routes (§18.6): the
/// fixed ranges, each address with its prefix (IPv4 from /16 to /32, a
/// shorter prefix counting as the address alone; IPv6 never narrower than
/// [`HOST_V6_PREFIX`]) and every destination of the host's routing tables
/// that is not a default route. An empty address list, an unspecified or
/// multicast address, a prefix longer than the family allows, or more than
/// [`MAX_ADDRESSES`] addresses or [`MAX_ROUTES`] routes refuse.
pub fn deny_sets(host: &[HostAddress], routes: &[HostRoute]) -> Result<DenySets, NetRulesError> {
    if host.is_empty() {
        return Err(NetRulesError::Empty);
    }
    if host.len() > MAX_ADDRESSES {
        return Err(odd("the host has too many addresses"));
    }
    if routes.len() > 2 * MAX_ROUTES {
        return Err(odd("the host has too many routes"));
    }
    let mut v4 = fixed_v4().0;
    let mut v6 = fixed_v6().0;
    for (index, h) in host.iter().enumerate() {
        h.check(index)?;
        match h.addr {
            IpAddr::V4(a) => {
                let len = if h.is_short() { 32 } else { h.prefix_len } as u32;
                v4.push(net_range(u32::from(a) as u128, len, 32));
            }
            IpAddr::V6(a) => {
                // Never narrower than a /56; a prefix between /48 and /56
                // is already wider.
                let len = if h.is_short() {
                    HOST_V6_PREFIX
                } else {
                    h.prefix_len.min(HOST_V6_PREFIX)
                } as u32;
                v6.push(net_range(u128::from(a), len, 128));
            }
        }
    }
    for route in routes {
        match route.net {
            IpAddr::V4(a) if route.prefix_len <= 32 => {
                v4.push(net_range(u32::from(a) as u128, route.prefix_len as u32, 32))
            }
            IpAddr::V6(a) if route.prefix_len <= 128 => {
                v6.push(net_range(u128::from(a), route.prefix_len as u32, 128))
            }
            _ => return Err(odd("a route's prefix length is out of range")),
        }
    }
    let sets = DenySets {
        v4: Ranges::from_unsorted(v4),
        v6: Ranges::from_unsorted(v6),
    };
    sets.check_length()?;
    Ok(sets)
}

impl DenySets {
    /// Refuses sets whose `IPAddressDeny=` value would pass
    /// [`MAX_DENY_TEXT`]: a value that long may not be loaded whole, and a
    /// partial list would leave addresses open.
    pub fn check_length(&self) -> Result<(), NetRulesError> {
        if ip_address_deny(self).len() > MAX_DENY_TEXT {
            return Err(odd(
                "the host has so many addresses and routes that its deny list is too long",
            ));
        }
        Ok(())
    }

    /// The IPv4 prefixes, fewest possible, in address order. Single addresses
    /// are written bare.
    pub fn v4_elements(&self) -> Vec<String> {
        elements_v4(&self.v4)
    }

    /// The IPv6 prefixes, as [`v4_elements`](Self::v4_elements).
    pub fn v6_elements(&self) -> Vec<String> {
        elements_v6(&self.v6)
    }

    /// Whether `ip` is denied.
    pub fn contains(&self, ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(a) => self.v4.contains(u32::from(a) as u128),
            IpAddr::V6(a) => self.v6.contains(u128::from(a)),
        }
    }

    /// Both sets together: what stays denied when addresses come and go.
    pub fn union(&self, other: &Self) -> Self {
        Self {
            v4: self.v4.union(&other.v4),
            v6: self.v6.union(&other.v6),
        }
    }
}

/// What a running session's sets gain when the host's addresses change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Additions {
    v4: Ranges,
    v6: Ranges,
}

/// The ranges `new` denies that `current` does not, ready for `nft add
/// element`. Removed addresses are never taken out: keep `current.union(new)`
/// as the session's sets afterwards.
pub fn additions(current: &DenySets, new: &DenySets) -> Additions {
    Additions {
        v4: new.v4.minus(&current.v4),
        v6: new.v6.minus(&current.v6),
    }
}

impl Additions {
    pub fn is_empty(&self) -> bool {
        self.v4.is_empty() && self.v6.is_empty()
    }

    pub fn v4_elements(&self) -> Vec<String> {
        elements_v4(&self.v4)
    }

    pub fn v6_elements(&self) -> Vec<String> {
        elements_v6(&self.v6)
    }

    /// The `nft -f -` text that adds them; `None` when nothing changed.
    pub fn nft_script(&self) -> Option<String> {
        let mut out = String::new();
        for (set, elements) in [("deny4", self.v4_elements()), ("deny6", self.v6_elements())] {
            if !elements.is_empty() {
                let _ = writeln!(
                    out,
                    "add element inet {NFT_TABLE} {set} {{ {} }}",
                    elements.join(", ")
                );
            }
        }
        (!out.is_empty()).then_some(out)
    }
}

/// The value of `IPAddressDeny=` for the browser unit and the net unit
/// (pasta's host-side sockets): IPv4 prefixes, then IPv6 prefixes, separated
/// by spaces.
pub fn ip_address_deny(sets: &DenySets) -> String {
    let mut all = sets.v4_elements();
    all.extend(sets.v6_elements());
    all.join(" ")
}

// ------------------------------------------------------------------ ruleset

/// The ruleset loaded inside the session's netns with `nft -f -` (§18.6).
pub fn ruleset(sets: &DenySets) -> String {
    let v4 = sets.v4_elements().join(", ");
    let v6 = sets.v6_elements().join(", ");
    format!(
        "table inet {NFT_TABLE} {{
  set deny4 {{ type ipv4_addr; flags interval; elements = {{ {v4} }} }}
  set deny6 {{ type ipv6_addr; flags interval; elements = {{ {v6} }} }}
  chain output {{
    type filter hook output priority 0; policy accept;
    icmpv6 type {{ nd-router-solicit, nd-neighbor-solicit, nd-neighbor-advert }} ip6 hoplimit 255 accept
    ip daddr @deny4 reject with icmpx type admin-prohibited
    ip6 daddr @deny6 reject with icmpx type admin-prohibited
  }}
  chain input {{
    type filter hook input priority 0; policy drop;
    ct state established,related accept
    icmpv6 type {{ nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert }} ip6 hoplimit 255 accept
  }}
}}
"
    )
}

/// The command that reads the loaded ruleset back.
pub const READBACK_ARGV: [&str; 6] = ["nft", "-j", "list", "table", "inet", "rast"];

type Parts = BTreeMap<String, Value>;

fn range_value(ranges: &Ranges) -> Value {
    Value::Array(
        ranges
            .0
            .iter()
            .map(|(s, e)| json!([s.to_string(), e.to_string()]))
            .collect(),
    )
}

fn chain_body(name: &str, hook: &str, policy: &str) -> Value {
    json!({"family": "inet", "table": NFT_TABLE, "name": name, "type": "filter",
           "hook": hook, "prio": 0, "policy": policy})
}

fn rule_body(chain: &str, expr: Value) -> Value {
    json!({"family": "inet", "table": NFT_TABLE, "chain": chain, "expr": expr})
}

fn set_body(name: &str, kind: &str) -> Value {
    json!({"family": "inet", "table": NFT_TABLE, "name": name, "type": kind,
           "flags": ["interval"]})
}

fn reject(left: &str, set: &str) -> Value {
    json!([
        {"match": {"op": "==", "left": {"payload": {"protocol": left, "field": "daddr"}},
                   "right": set}},
        {"reject": {"type": "icmpx", "expr": "admin-prohibited"}}
    ])
}

fn nd_rule(types: [&str; 3]) -> Value {
    json!([
        {"match": {"op": "==", "left": {"payload": {"protocol": "icmpv6", "field": "type"}},
                   "right": {"set": types}}},
        {"match": {"op": "==", "left": {"payload": {"protocol": "ip6", "field": "hoplimit"}},
                   "right": 255}},
        {"accept": null}
    ])
}

/// What `nft -j list table inet rast` must show for `sets`, as parts that
/// are compared one by one. The rule shapes are nft 1.1's JSON; a version
/// that prints them differently reads as a mismatch and refuses the start.
fn expected_parts(sets: &DenySets) -> Parts {
    let mut parts = Parts::new();
    parts.insert("table".into(), json!({"family": "inet", "name": NFT_TABLE}));
    parts.insert(
        "chain:output".into(),
        chain_body("output", "output", "accept"),
    );
    parts.insert("chain:input".into(), chain_body("input", "input", "drop"));
    parts.insert("set:deny4".into(), set_body("deny4", "ipv4_addr"));
    parts.insert("set:deny6".into(), set_body("deny6", "ipv6_addr"));
    parts.insert("elements:deny4".into(), range_value(&sets.v4));
    parts.insert("elements:deny6".into(), range_value(&sets.v6));
    parts.insert(
        "rules:output".into(),
        json!([
            rule_body(
                "output",
                nd_rule([
                    "nd-router-solicit",
                    "nd-neighbor-solicit",
                    "nd-neighbor-advert"
                ])
            ),
            rule_body("output", reject("ip", "@deny4")),
            rule_body("output", reject("ip6", "@deny6")),
        ]),
    );
    parts.insert(
        "rules:input".into(),
        json!([
            rule_body(
                "input",
                json!([
                    {"match": {"op": "in", "left": {"ct": {"key": "state"}},
                               "right": ["established", "related"]}},
                    {"accept": null}
                ])
            ),
            rule_body(
                "input",
                nd_rule([
                    "nd-router-advert",
                    "nd-neighbor-solicit",
                    "nd-neighbor-advert"
                ])
            ),
        ]),
    );
    parts
}

fn without_handle(body: &Value) -> Result<Value, NetRulesError> {
    let mut object = body
        .as_object()
        .cloned()
        .ok_or_else(|| mismatch("an item is not an object"))?;
    object.remove("handle");
    Ok(Value::Object(object))
}

fn name_of(body: &Value) -> Result<String, NetRulesError> {
    body.get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| mismatch("an item has no name"))
}

fn element_range(elem: &Value, v6: bool) -> Result<(u128, u128), NetRulesError> {
    let bad = || mismatch("an element of a deny set is not understood");
    let addr = |text: &Value| -> Result<u128, NetRulesError> {
        let text = text.as_str().ok_or_else(bad)?;
        if v6 {
            text.parse::<Ipv6Addr>().map(u128::from).map_err(|_| bad())
        } else {
            text.parse::<Ipv4Addr>()
                .map(|a| u32::from(a) as u128)
                .map_err(|_| bad())
        }
    };
    let bits = if v6 { 128 } else { 32 };
    match elem {
        Value::String(_) => addr(elem).map(|a| (a, a)),
        Value::Object(o) if o.len() == 1 => {
            if let Some(prefix) = o.get("prefix") {
                let a = addr(prefix.get("addr").ok_or_else(bad)?)?;
                let len = prefix
                    .get("len")
                    .and_then(Value::as_u64)
                    .filter(|l| *l <= bits as u64)
                    .ok_or_else(bad)?;
                Ok(net_range(a, len as u32, bits))
            } else if let Some(range) = o.get("range").and_then(Value::as_array) {
                let [from, to] = range.as_slice() else {
                    return Err(bad());
                };
                let (from, to) = (addr(from)?, addr(to)?);
                (from <= to).then_some((from, to)).ok_or_else(bad)
            } else {
                Err(bad())
            }
        }
        _ => Err(bad()),
    }
}

/// The read-back's parts: handles dropped, the sets' elements as merged
/// ranges, the rules grouped by chain in the order nft lists them.
fn read_parts(text: &str) -> Result<Parts, NetRulesError> {
    let root: Value =
        serde_json::from_str(text).map_err(|_| mismatch("the read-back is not JSON"))?;
    let items = root
        .get("nftables")
        .and_then(Value::as_array)
        .ok_or_else(|| mismatch("the read-back has no nftables list"))?;
    let mut parts = Parts::new();
    let mut rules: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let insert = |parts: &mut Parts, key: String, value: Value| {
        if parts.insert(key.clone(), value).is_some() {
            Err(mismatch(format!("{key} appears twice")))
        } else {
            Ok(())
        }
    };
    for item in items {
        let object = item
            .as_object()
            .filter(|o| o.len() == 1)
            .ok_or_else(|| mismatch("an item of the read-back is not understood"))?;
        let (kind, body) = object.iter().next().expect("one entry");
        match kind.as_str() {
            "metainfo" => {}
            "table" => insert(&mut parts, "table".into(), without_handle(body)?)?,
            "chain" => {
                let key = format!("chain:{}", name_of(body)?);
                insert(&mut parts, key, without_handle(body)?)?;
            }
            "set" => {
                let name = name_of(body)?;
                let v6 = body.get("type").and_then(Value::as_str) == Some("ipv6_addr");
                let mut ranges = Vec::new();
                if let Some(elems) = body.get("elem") {
                    for elem in elems
                        .as_array()
                        .ok_or_else(|| mismatch("the elements of a set are not a list"))?
                    {
                        ranges.push(element_range(elem, v6)?);
                    }
                }
                let mut meta = without_handle(body)?;
                if let Some(object) = meta.as_object_mut() {
                    object.remove("elem");
                }
                insert(&mut parts, format!("set:{name}"), meta)?;
                insert(
                    &mut parts,
                    format!("elements:{name}"),
                    range_value(&Ranges::from_unsorted(ranges)),
                )?;
            }
            "rule" => {
                let chain = body
                    .get("chain")
                    .and_then(Value::as_str)
                    .ok_or_else(|| mismatch("a rule names no chain"))?
                    .to_string();
                rules.entry(chain).or_default().push(without_handle(body)?);
            }
            other => return Err(mismatch(format!("the read-back holds a {other}"))),
        }
    }
    for (chain, list) in rules {
        parts.insert(format!("rules:{chain}"), Value::Array(list));
    }
    Ok(parts)
}

/// Compares `nft -j list table inet rast` (see [`READBACK_ARGV`]) with the
/// ruleset [`ruleset`] renders for `sets`: the same table, chains, sets and
/// rules in the same order, and the same addresses in each set (after
/// merging). An element missing or added, a rule added, removed or
/// reordered, or any text that is not nft's JSON is a mismatch.
pub fn verify_readback(sets: &DenySets, readback: &str) -> Result<(), NetRulesError> {
    let want = expected_parts(sets);
    let got = read_parts(readback)?;
    let keys: std::collections::BTreeSet<&String> = want.keys().chain(got.keys()).collect();
    let differing: Vec<&str> = keys
        .into_iter()
        .filter(|k| want.get(*k) != got.get(*k))
        .map(String::as_str)
        .collect();
    if differing.is_empty() {
        Ok(())
    } else {
        Err(mismatch(differing.join(", ")))
    }
}

// ------------------------------------------------- resolver and hosts files

/// The bound `/etc/resolv.conf`: the public resolvers of [`RESOLVERS`] and
/// short timeouts. No search domain, no stub, no LAN name.
pub fn resolv_conf() -> String {
    let mut out = String::new();
    for resolver in RESOLVERS {
        let _ = writeln!(out, "nameserver {resolver}");
    }
    out.push_str("options timeout:2 attempts:2\n");
    out
}

/// The bound `/etc/hosts`: `localhost` and nothing else.
pub fn hosts_file() -> String {
    "127.0.0.1 localhost\n::1 localhost\n".to_string()
}

// -------------------------------------------------------------------- pasta

/// The most a pid can be (Linux's `PID_MAX_LIMIT`).
const PID_MAX: u32 = 4_194_304;

/// pasta's arguments for the net unit (§18.6), after [`PASTA_PATH`]: it joins
/// the netns of `holder_pid`, copies the host's addresses and routes into it,
/// forwards no port in either direction (`-t`, `-u`, `-T` and `-U` are
/// `none`), maps neither the gateway to the host's loopback nor the guest's
/// address to the host's, and answers no DHCP or router advertisement. The
/// net unit already runs it as [`PASTA_USER`], so it has no `--runas`: pasta
/// started as root drops to another uid before it joins the netns and then
/// lacks the capability to do so. `--no-dhcp-dns` and `--no-dhcp-search` are
/// passt-mode options that pasta refuses. Pid 0, pid 1 and pids above
/// Linux's limit refuse.
pub fn pasta_args(holder_pid: u32) -> Result<Vec<String>, NetRulesError> {
    if !(2..=PID_MAX).contains(&holder_pid) {
        return Err(NetRulesError::BadRequest(
            "the netns holder's pid is out of range".into(),
        ));
    }
    let netns = format!("/proc/{holder_pid}/ns/net");
    let args: Vec<String> = [
        "--config-net",
        "--netns",
        &netns,
        "--no-netns-quit",
        "--foreground",
        "--quiet",
        "--ns-ifname",
        TAP_NAME,
        "--map-host-loopback",
        "none",
        "--map-guest-addr",
        "none",
        "-t",
        "none",
        "-u",
        "none",
        "-T",
        "none",
        "-U",
        "none",
        "--no-dhcp",
        "--no-dhcpv6",
        "--no-ra",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn fixture(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sessions")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn host(text: &str, len: u8) -> HostAddress {
        HostAddress::new(ip(text), len)
    }

    fn sets_of(list: &[HostAddress]) -> DenySets {
        deny_sets(list, &[]).unwrap()
    }

    #[test]
    fn the_fixed_ranges_are_always_denied() {
        let sets = sets_of(&[host("192.0.2.10", 24)]);
        for denied in [
            "127.0.0.1",
            "127.255.255.255",
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.100.100.100",
            "100.127.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "169.254.0.1",
            "224.0.0.251",
            "239.255.255.255",
            "255.255.255.255",
            "::1",
            "fc00::1",
            "fd7a:115c:a1e0::1",
            "fe80::1",
            "ff02::1",
            "::ffff:8.8.8.8",
            "::ffff:127.0.0.1",
            "64:ff9b::808:808",
            "64:ff9b:1::1",
            "2002:808:808::1",
            "198.18.0.1",
            "198.19.255.255",
            "192.0.0.9",
            "240.0.0.1",
            "250.1.2.3",
            "::",
            "fec0::1",
            "febf:ffff::1",
        ] {
            assert!(sets.contains(ip(denied)), "{denied}");
        }
        for open in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
            "169.253.255.255",
            "169.255.0.0",
            "223.255.255.255",
            "198.17.255.255",
            "198.20.0.0",
            "192.0.1.1",
            "2606:4700:4700::1111",
            "2620:fe::fe",
            "2001:4860:4860::8888",
            "fbff::1",
            "fe7f::1",
            "64:ff9b:2::1",
            "2001:db8:5::1",
        ] {
            assert!(!sets.contains(ip(open)), "{open}");
        }
    }

    #[test]
    fn the_public_resolvers_stay_reachable() {
        let sets = sets_of(&[host("192.0.2.10", 24), host("2001:db8:1:2::10", 64)]);
        for resolver in RESOLVERS {
            assert!(!sets.contains(ip(resolver)), "{resolver}");
        }
    }

    #[test]
    fn host_addresses_join_with_their_prefixes() {
        let sets = sets_of(&[
            host("192.0.2.10", 24),
            host("198.51.100.77", 32),
            host("2001:db8:1:2::10", 64),
            host("2001:db8:ffff::5", 128),
        ]);
        assert!(sets.contains(ip("192.0.2.0")));
        assert!(sets.contains(ip("192.0.2.255")));
        assert!(!sets.contains(ip("192.0.3.0")));
        assert!(sets.contains(ip("198.51.100.77")));
        assert!(!sets.contains(ip("198.51.100.76")));
        assert!(!sets.contains(ip("198.51.100.78")));
        assert!(sets.contains(ip("2001:db8:1:2:ffff:ffff:ffff:ffff")));
        // An IPv6 address denies its whole /56, never a narrower block.
        assert!(sets.contains(ip("2001:db8:1:3::1")));
        assert!(sets.contains(ip("2001:db8:1:ff::1")));
        assert!(!sets.contains(ip("2001:db8:1:100::1")));
        assert!(sets.contains(ip("2001:db8:ffff::6")));
        assert!(sets.contains(ip("2001:db8:ffff:ff::6")));
        assert!(!sets.contains(ip("2001:db8:ffff:100::6")));
        let v4 = sets.v4_elements();
        assert!(v4.contains(&"192.0.2.0/24".to_string()), "{v4:?}");
        assert!(v4.contains(&"198.51.100.77".to_string()), "{v4:?}");
        let v6 = sets.v6_elements();
        assert!(v6.contains(&"2001:db8:1::/56".to_string()), "{v6:?}");
        assert!(v6.contains(&"2001:db8:ffff::/56".to_string()), "{v6:?}");
    }

    #[test]
    fn a_prefix_shorter_than_the_limit_counts_as_the_address_alone() {
        // /8 and /15 are shorter than /16; /16 is not.
        for (len, covers_neighbour) in [(8, false), (15, false), (16, true), (17, true)] {
            let sets = sets_of(&[host("203.0.113.9", len)]);
            assert!(sets.contains(ip("203.0.113.9")), "/{len}");
            assert_eq!(
                sets.contains(ip("203.0.113.10")),
                covers_neighbour,
                "/{len}"
            );
        }
        // IPv6: /47 is shorter than /48 and counts as the address's /56; a
        // /48 keeps its width and a /64 widens to a /56.
        for (len, covers_neighbour, covers_next_site) in [
            (0, true, false),
            (47, true, false),
            (48, true, true),
            (56, true, false),
            (64, true, false),
            (128, true, false),
        ] {
            let sets = sets_of(&[host("2001:db8:1:2::10", len)]);
            assert!(sets.contains(ip("2001:db8:1:2::10")), "/{len}");
            assert_eq!(
                sets.contains(ip("2001:db8:1:2::11")),
                covers_neighbour,
                "/{len}"
            );
            assert_eq!(
                sets.contains(ip("2001:db8:1:100::1")),
                covers_next_site,
                "/{len}"
            );
        }
        let list = [
            host("203.0.113.9", 8),
            host("192.0.2.1", 24),
            host("2001:db8::1", 47),
            host("2001:db8:1::1", 64),
        ];
        assert_eq!(short_prefixes(&list), vec![list[0], list[2]]);
    }

    #[test]
    fn temporary_ipv6_addresses_share_their_prefix() {
        let sets = sets_of(&[
            host("2001:db8:1:2::10", 64),
            host("2001:db8:1:2:4c3b:9a1f:77aa:1d02", 64),
            host("2001:db8:1:2:b1:2:3:4", 64),
        ]);
        let v6 = sets.v6_elements();
        assert_eq!(
            v6.iter().filter(|e| e.starts_with("2001:db8:1:")).count(),
            1,
            "{v6:?}"
        );
    }

    #[test]
    fn overlapping_and_adjacent_prefixes_merge() {
        // A host /16 inside 10.0.0.0/8 and a Docker /16 inside 172.16.0.0/12
        // change nothing; two adjacent /17 halves become one /16.
        let plain = sets_of(&[host("192.0.2.1", 32)]);
        let with_private = sets_of(&[
            host("192.0.2.1", 32),
            host("10.1.2.3", 16),
            host("172.17.0.1", 16),
            host("100.64.0.5", 32),
            host("fd7a:115c:a1e0::1", 128),
        ]);
        assert_eq!(plain, with_private);
        let halves = sets_of(&[host("203.0.0.1", 17), host("203.0.128.1", 17)]);
        assert!(halves.v4_elements().contains(&"203.0.0.0/16".to_string()));
    }

    #[test]
    fn an_empty_or_odd_list_refuses() {
        assert_eq!(deny_sets(&[], &[]), Err(NetRulesError::Empty));
        assert_eq!(NetRulesError::Empty.code(), "addresses");
        for odd in [
            host("0.0.0.0", 8),
            host("::", 128),
            host("224.0.0.1", 32),
            host("ff02::1", 128),
            host("192.0.2.1", 33),
            host("2001:db8::1", 129),
        ] {
            let error = deny_sets(&[host("192.0.2.1", 24), odd], &[]).unwrap_err();
            assert_eq!(error.code(), "addresses", "{odd:?}");
            // The message names the position, never the address.
            assert!(
                !error.to_string().contains("192.0.2") && !error.to_string().contains("2001"),
                "{error}"
            );
        }
        let many: Vec<HostAddress> = (0..=MAX_ADDRESSES as u32)
            .map(|i| HostAddress::new(IpAddr::V4(Ipv4Addr::from(0xc000_0200 + i)), 32))
            .collect();
        assert_eq!(deny_sets(&many, &[]).unwrap_err().code(), "addresses");
    }

    #[test]
    fn ip_addr_json_is_read_with_prefixes_and_peers() {
        let list = parse_ip_addr_json(&fixture("ip-addr.json")).unwrap();
        assert!(list.contains(&host("127.0.0.1", 8)));
        assert!(list.contains(&host("192.0.2.10", 24)));
        assert!(list.contains(&host("2001:db8:1:2::10", 64)));
        assert!(list.contains(&host("fe80::1", 64)));
        assert!(list.contains(&host("172.17.0.1", 16)));
        assert!(list.contains(&host("100.64.0.5", 32)));
        assert!(list.contains(&host("203.0.113.7", 8)));
        // A point-to-point link's far end joins as an address of its own.
        assert!(list.contains(&host("198.51.100.2", 32)));
        assert_eq!(
            list.iter().filter(|h| h.addr == ip("198.51.100.1")).count(),
            1
        );
        let sets = deny_sets(&list, &[]).unwrap();
        for denied in [
            "192.0.2.200",
            "169.254.169.254",
            "198.51.100.2",
            "203.0.113.7",
        ] {
            assert!(sets.contains(ip(denied)), "{denied}");
        }
        assert!(!sets.contains(ip("203.0.113.8")), "/8 counted as /32");
    }

    #[test]
    fn malformed_ip_addr_json_refuses() {
        let one = |family: &str, local: &str, prefix: &str| {
            format!(
                r#"[{{"ifname":"e","addr_info":[{{"family":"{family}","local":"{local}","prefixlen":{prefix}}}]}}]"#
            )
        };
        assert!(parse_ip_addr_json(&one("inet", "192.0.2.1", "24")).is_ok());
        for (name, text) in [
            ("an empty string", String::new()),
            ("not JSON", "inet 192.0.2.1/24".into()),
            ("an object", "{}".into()),
            ("null", "null".into()),
            ("a number as an interface", "[1]".into()),
            ("an unknown family", one("link", "192.0.2.1", "24")),
            ("a family mismatch", one("inet", "2001:db8::1", "24")),
            ("a family mismatch 2", one("inet6", "192.0.2.1", "64")),
            ("a bad address", one("inet", "192.0.2", "24")),
            ("an address with a zone", one("inet6", "fe80::1%eth0", "64")),
            ("a prefix too long", one("inet", "192.0.2.1", "33")),
            ("a v6 prefix too long", one("inet6", "2001:db8::1", "129")),
            ("a huge prefix", one("inet", "192.0.2.1", "4294967297")),
            ("a negative prefix", one("inet", "192.0.2.1", "-1")),
            (
                "a missing local",
                r#"[{"addr_info":[{"family":"inet","prefixlen":24}]}]"#.into(),
            ),
            (
                "no prefix",
                r#"[{"addr_info":[{"family":"inet","local":"192.0.2.1"}]}]"#.into(),
            ),
        ] {
            let error = parse_ip_addr_json(&text).unwrap_err();
            assert_eq!(error.code(), "addresses", "{name}");
        }
        // Empty answers: no interfaces, interfaces without addresses.
        for text in [
            "[]",
            r#"[{"ifname":"lo"}]"#,
            r#"[{"ifname":"lo","addr_info":[]}]"#,
        ] {
            assert_eq!(
                parse_ip_addr_json(text),
                Err(NetRulesError::Empty),
                "{text}"
            );
        }
        let huge = format!("[{}]", " ".repeat(MAX_ADDR_JSON + 1));
        assert_eq!(parse_ip_addr_json(&huge).unwrap_err().code(), "addresses");
    }

    #[test]
    fn every_route_destination_but_the_default_is_denied() {
        let host_list = [host("192.0.2.10", 24), host("2001:db8:1:2::10", 64)];
        let routes = sample_routes();
        // The default routes are not destinations; everything else is.
        assert!(!routes.iter().any(|r| r.prefix_len == 0));
        let sets = deny_sets(&host_list, &routes).unwrap();
        for denied in [
            // A static route over the LAN gateway, a VPN table's route, and
            // an IPv6 /48 reached through another router.
            "198.51.100.77",
            "203.0.113.100",
            "2001:db8:77:5::1",
            // The local table: this host's own addresses and broadcasts.
            "192.0.2.255",
            "127.255.255.255",
        ] {
            assert!(sets.contains(ip(denied)), "{denied}");
        }
        // Without them the same host leaves those open.
        let plain = deny_sets(&host_list, &[]).unwrap();
        for open in ["198.51.100.77", "203.0.113.100", "2001:db8:77:5::1"] {
            assert!(!plain.contains(ip(open)), "{open}");
        }
        // The ruleset text carries them.
        let text = ruleset(&sets);
        assert!(text.contains("198.51.100.0/24") && text.contains("2001:db8:77::/48"));
    }

    #[test]
    fn routes_shorter_than_8_or_16_read_like_a_default_route() {
        // OpenVPN's def1 pair and IPv6's global unicast block.
        let v4 = r#"[{"dst":"0.0.0.0/1"},{"dst":"128.0.0.0/1"},{"dst":"0.0.0.0/7"},
            {"dst":"8.0.0.0/8"},{"dst":"192.0.2.0/24"}]"#;
        let list = parse_ip_route_json(v4, false).unwrap();
        let lens: Vec<u8> = list.iter().map(|r| r.prefix_len).collect();
        assert_eq!(lens, [8, 24]);
        let v6 = r#"[{"dst":"2000::/3"},{"dst":"::/0"},{"dst":"fe80::/15"},
            {"dst":"2001:db8::/16"},{"dst":"2001:db8:77::/48"}]"#;
        let list = parse_ip_route_json(v6, true).unwrap();
        let lens: Vec<u8> = list.iter().map(|r| r.prefix_len).collect();
        assert_eq!(lens, [16, 48]);
        // The internet stays reachable with those routes, the private space
        // stays denied by the fixed ranges.
        let host = [HostAddress {
            addr: ip("192.0.2.10"),
            prefix_len: 24,
        }];
        let routes = parse_ip_route_json(v4, false).unwrap();
        let sets = deny_sets(&host, &routes).unwrap();
        assert!(!sets.contains(ip("93.184.216.34")));
        assert!(!sets.contains(ip("200.1.1.1")));
        assert!(sets.contains(ip("10.1.2.3")));
        assert!(sets.contains(ip("192.168.1.1")));
        assert!(
            sets.contains(ip("8.1.1.1")),
            "a /8 is a route, not a default"
        );
    }

    #[test]
    fn a_deny_list_past_64_kib_is_refused() {
        let host = [HostAddress {
            addr: ip("192.0.2.10"),
            prefix_len: 24,
        }];
        let route = |n: u32| HostRoute {
            net: ip(&format!("2001:db8:{n:x}:{n:x}::1")),
            prefix_len: 128,
        };
        let few: Vec<HostRoute> = (0..100).map(route).collect();
        let sets = deny_sets(&host, &few).unwrap();
        assert!(ip_address_deny(&sets).len() < MAX_DENY_TEXT);
        sets.check_length().unwrap();
        let many: Vec<HostRoute> = (0..4000).map(route).collect();
        let error = deny_sets(&host, &many).unwrap_err();
        assert_eq!(error.code(), "addresses");
        assert!(error.to_string().contains("too long"), "{error}");
    }

    #[test]
    fn ip_route_json_is_read_strictly() {
        let list = parse_ip_route_json(&fixture("ip-route4.json"), false).unwrap();
        let net = |text: &str, len: u8| HostRoute {
            net: ip(text),
            prefix_len: len,
        };
        assert!(list.contains(&net("192.0.2.0", 24)));
        assert!(list.contains(&net("198.51.100.0", 24)));
        assert!(list.contains(&net("203.0.113.64", 26)));
        assert!(list.contains(&net("127.0.0.1", 32)), "a bare address");
        assert!(list.contains(&net("127.255.255.255", 32)));
        assert_eq!(list.len(), 9, "the default route is left out");
        let six = parse_ip_route_json(&fixture("ip-route6.json"), true).unwrap();
        assert!(six.contains(&net("2001:db8:77::", 48)));
        assert!(six.contains(&net("::1", 128)));
        // Shorter than /16 reads like a default route: left out (fixed
        // ranges cover ff00::/8).
        assert!(!six.contains(&net("ff00::", 8)));
        assert_eq!(six.len(), 5);
        // An address-less IPv6 host: an empty list is fine.
        assert_eq!(parse_ip_route_json("[]", true), Ok(vec![]));
        for (name, text, v6) in [
            ("empty text", "", false),
            ("not JSON", "default via 192.0.2.1", false),
            ("an object", "{}", false),
            ("null", "null", false),
            ("a number as an entry", "[1]", false),
            ("an entry without dst", r#"[{"dev":"eth0"}]"#, false),
            ("a dst that is a number", r#"[{"dst":5}]"#, false),
            ("a bad address", r#"[{"dst":"192.0.2/24"}]"#, false),
            ("v6 text in v4", r#"[{"dst":"2001:db8::/32"}]"#, false),
            ("v4 text in v6", r#"[{"dst":"192.0.2.0/24"}]"#, true),
            ("a prefix too long", r#"[{"dst":"192.0.2.0/33"}]"#, false),
            (
                "a v6 prefix too long",
                r#"[{"dst":"2001:db8::/129"}]"#,
                true,
            ),
            ("a negative prefix", r#"[{"dst":"192.0.2.0/-1"}]"#, false),
            ("an empty prefix", r#"[{"dst":"192.0.2.0/"}]"#, false),
            ("a zone", r#"[{"dst":"fe80::1%eth0"}]"#, true),
            ("a word", r#"[{"dst":"unreachable"}]"#, false),
        ] {
            let error = parse_ip_route_json(text, v6).unwrap_err();
            assert_eq!(error.code(), "addresses", "{name}");
            assert!(!error.to_string().contains("192.0.2"), "{name}: {error}");
        }
        let too_many = format!(
            "[{}]",
            vec![r#"{"dst":"192.0.2.0/24"}"#; MAX_ROUTES + 1].join(",")
        );
        assert_eq!(
            parse_ip_route_json(&too_many, false).unwrap_err().code(),
            "addresses"
        );
        let huge = format!("[{}]", " ".repeat(MAX_ROUTE_JSON + 1));
        assert_eq!(
            parse_ip_route_json(&huge, false).unwrap_err().code(),
            "addresses"
        );
        // A route's own /0 written out is a default route too.
        assert_eq!(
            parse_ip_route_json(r#"[{"dst":"0.0.0.0/0"}]"#, false),
            Ok(vec![])
        );
        assert_eq!(parse_ip_route_json(r#"[{"dst":"::/0"}]"#, true), Ok(vec![]));
    }

    #[test]
    fn element_text_is_canonical() {
        assert_eq!(fmt_v6_addr(0), "::");
        assert_eq!(fmt_v6_addr(1), "::1");
        assert_eq!(fmt_v6(0xfc00u128 << 112, 7), "fc00::/7");
        assert_eq!(fmt_v6(0xffffu128 << 32, 96), "::ffff:0:0/96");
        assert_eq!(
            fmt_v6(0x64u128 << 112 | 0xff9bu128 << 96, 96),
            "64:ff9b::/96"
        );
        // Agrees with Rust's own text for addresses that are not IPv4-mapped.
        for text in [
            "2001:db8::1",
            "2001:db8:0:1:1:1:1:1",
            "2001:0:0:1::1",
            "1:0:0:2:0:0:0:3",
            "fe80::",
            "ff02::1:2",
            "1:2:3:4:5:6:7:8",
            "0:1:2:3:4:5:6:7",
            "1::",
            "2001:db8:1:2::10",
        ] {
            let addr: Ipv6Addr = text.parse().unwrap();
            assert_eq!(fmt_v6_addr(u128::from(addr)), addr.to_string(), "{text}");
        }
        assert_eq!(fmt_v4(0xa9fe0000, 16), "169.254.0.0/16");
        assert_eq!(fmt_v4(0xffffffff, 32), "255.255.255.255");
    }

    #[test]
    fn prefix_cover_is_exact_and_minimal() {
        let r = Ranges::from_unsorted(vec![(1, 6)]);
        assert_eq!(r.prefixes(32), vec![(1, 32), (2, 31), (4, 31), (6, 32)]);
        let all = Ranges::from_unsorted(vec![(0, u32::MAX as u128)]);
        assert_eq!(all.prefixes(32), vec![(0, 0)]);
        let all6 = Ranges::from_unsorted(vec![(0, u128::MAX)]);
        assert_eq!(all6.prefixes(128), vec![(0, 0)]);
        let top6 = Ranges::from_unsorted(vec![(u128::MAX - 1, u128::MAX)]);
        assert_eq!(top6.prefixes(128), vec![(u128::MAX - 1, 127)]);
    }

    #[test]
    fn ip_address_deny_lists_both_families() {
        let sets = sets_of(&[host("192.0.2.10", 24), host("2001:db8:1:2::10", 64)]);
        let value = ip_address_deny(&sets);
        let tokens: Vec<&str> = value.split(' ').collect();
        for want in [
            "127.0.0.0/8",
            "0.0.0.0/8",
            "10.0.0.0/8",
            "100.64.0.0/10",
            "172.16.0.0/12",
            "192.168.0.0/16",
            "169.254.0.0/16",
            // 224.0.0.0/4 and the reserved 240.0.0.0/4 (broadcast included)
            // are one block; ::/128 and ::1/128 merge; the link-local and
            // the site-local /10s are neighbours.
            "224.0.0.0/3",
            "198.18.0.0/15",
            "192.0.0.0/24",
            "192.0.2.0/24",
            "::/127",
            "fc00::/7",
            "fe80::/9",
            "ff00::/8",
            "::ffff:0:0/96",
            "64:ff9b::/96",
            "64:ff9b:1::/48",
            "2002::/16",
            "2001:db8:1::/56",
        ] {
            assert!(tokens.contains(&want), "{want} in {value}");
        }
        // IPv4 first, one space between, nothing else in it.
        let first_v6 = tokens.iter().position(|t| t.contains(':')).unwrap();
        assert!(tokens[..first_v6].iter().all(|t| !t.contains(':')));
        assert!(tokens[first_v6..].iter().all(|t| t.contains(':')));
        assert!(!value.contains("  ") && !value.starts_with(' ') && !value.ends_with(' '));
        assert!(value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b".:/ ".contains(&b)));
    }

    fn sample_routes() -> Vec<HostRoute> {
        let mut routes = parse_ip_route_json(&fixture("ip-route4.json"), false).unwrap();
        routes.extend(parse_ip_route_json(&fixture("ip-route6.json"), true).unwrap());
        routes
    }

    fn sample_sets() -> DenySets {
        deny_sets(
            &parse_ip_addr_json(&fixture("ip-addr.json")).unwrap(),
            &sample_routes(),
        )
        .unwrap()
    }

    #[test]
    fn the_ruleset_matches_its_golden_text() {
        assert_eq!(ruleset(&sample_sets()), fixture("ruleset.golden.nft"));
    }

    #[test]
    fn the_ruleset_has_the_walls_of_the_plan() {
        let text = ruleset(&sample_sets());
        for line in [
            "table inet rast {",
            "type filter hook output priority 0; policy accept;",
            "ip daddr @deny4 reject with icmpx type admin-prohibited",
            "ip6 daddr @deny6 reject with icmpx type admin-prohibited",
            "type filter hook input priority 0; policy drop;",
            "ct state established,related accept",
        ] {
            assert!(text.contains(line), "{line}");
        }
        // Neighbour discovery with hop limit 255 comes before the denies.
        let nd = text.find("nd-router-solicit").unwrap();
        let deny = text.find("ip daddr @deny4").unwrap();
        assert!(nd < deny);
        assert_eq!(text.matches("hoplimit 255 accept").count(), 2);
        // The sets are never empty: nft refuses `elements = {  }`.
        assert!(!text.contains("{  }"));
    }

    fn readback_for(sets: &DenySets) -> String {
        // The shape of nft 1.1's `-j list table`, handles included.
        let elements = |list: Vec<String>| -> Vec<Value> {
            list.into_iter()
                .map(|e| match e.split_once('/') {
                    Some((addr, len)) => {
                        json!({"prefix": {"addr": addr, "len": len.parse::<u8>().unwrap()}})
                    }
                    None => json!(e),
                })
                .collect()
        };
        let mut items = vec![
            json!({"metainfo": {"version": "1.1.6", "release_name": "x", "json_schema_version": 1}}),
            json!({"table": {"family": "inet", "name": "rast", "handle": 4}}),
        ];
        let parts = expected_parts(sets);
        let mut handle = 0;
        let mut next = || {
            handle += 1;
            handle
        };
        for key in ["chain:output", "chain:input"] {
            let mut body = parts[key].clone();
            body["handle"] = json!(next());
            items.push(json!({"chain": body}));
        }
        for (name, list) in [("deny4", sets.v4_elements()), ("deny6", sets.v6_elements())] {
            let mut body = parts[&format!("set:{name}")].clone();
            body["handle"] = json!(next());
            body["elem"] = Value::Array(elements(list));
            items.push(json!({"set": body}));
        }
        for key in ["rules:output", "rules:input"] {
            for rule in parts[key].as_array().unwrap() {
                let mut body = rule.clone();
                body["handle"] = json!(next());
                items.push(json!({"rule": body}));
            }
        }
        json!({"nftables": items}).to_string()
    }

    #[test]
    fn the_read_back_of_the_same_ruleset_matches() {
        let sets = sample_sets();
        assert_eq!(verify_readback(&sets, &readback_for(&sets)), Ok(()));
        // The text nft 1.1.6 printed for this ruleset (recorded).
        assert_eq!(
            verify_readback(&sets, &fixture("nft-readback.json")),
            Ok(())
        );
    }

    #[test]
    fn a_read_back_that_differs_is_a_mismatch() {
        let sets = sample_sets();
        let good: Value = serde_json::from_str(&readback_for(&sets)).unwrap();
        let check = |label: &str, edit: &dyn Fn(&mut Vec<Value>)| {
            let mut doc = good.clone();
            edit(doc["nftables"].as_array_mut().unwrap());
            let error = verify_readback(&sets, &doc.to_string()).unwrap_err();
            assert_eq!(error.code(), "nft_mismatch", "{label}");
            assert!(!error.to_string().contains("192.0.2"), "{error}");
        };
        let position = |items: &Vec<Value>, kind: &str, name: &str| {
            items
                .iter()
                .position(|i| i[kind]["name"] == name)
                .unwrap_or_else(|| panic!("{kind} {name}"))
        };
        check("an element missing", &|items| {
            let at = position(items, "set", "deny4");
            let elem = items[at]["set"]["elem"].as_array_mut().unwrap();
            elem.retain(|e| e["prefix"]["addr"] != "169.254.0.0");
        });
        check(
            "the metadata address missing from deny6's elements",
            &|items| {
                let at = position(items, "set", "deny6");
                items[at]["set"]["elem"].as_array_mut().unwrap().pop();
            },
        );
        check("an element split but not equal", &|items| {
            let at = position(items, "set", "deny4");
            let elem = items[at]["set"]["elem"].as_array_mut().unwrap();
            elem[0] = json!({"prefix": {"addr": "127.0.0.0", "len": 9}});
        });
        check("an element added", &|items| {
            let at = position(items, "set", "deny4");
            let elem = items[at]["set"]["elem"].as_array_mut().unwrap();
            elem.push(json!("1.1.1.1"));
        });
        check("a rule added", &|items| {
            items.push(
                json!({"rule": {"family": "inet", "table": "rast", "chain": "output",
                "handle": 99, "expr": [{"accept": null}]}}),
            );
        });
        check("a rule removed", &|items| {
            let at = items
                .iter()
                .position(|i| i["rule"]["chain"] == "output")
                .unwrap();
            items.remove(at);
        });
        check("rules reordered", &|items| {
            let first = items
                .iter()
                .position(|i| i["rule"]["chain"] == "output")
                .unwrap();
            items.swap(first, first + 1);
        });
        check("a policy changed", &|items| {
            let at = position(items, "chain", "input");
            items[at]["chain"]["policy"] = json!("accept");
        });
        check("a chain's hook changed", &|items| {
            let at = position(items, "chain", "output");
            items[at]["chain"]["hook"] = json!("forward");
        });
        check("a rule's match changed", &|items| {
            let at = items
                .iter()
                .position(|i| i["rule"]["chain"] == "output")
                .unwrap();
            items[at]["rule"]["expr"][2] = json!({"drop": null});
        });
        check("a set's type changed", &|items| {
            let at = position(items, "set", "deny4");
            items[at]["set"]["type"] = json!("ipv6_addr");
        });
        check("an extra set", &|items| {
            items.push(
                json!({"set": {"family": "inet", "name": "extra", "table": "rast",
                "type": "ipv4_addr", "handle": 50}}),
            );
        });
        check("an extra chain", &|items| {
            items.push(
                json!({"chain": {"family": "inet", "table": "rast", "name": "forward",
                "handle": 51}}),
            );
        });
        check("a map", &|items| {
            items.push(json!({"map": {"name": "m"}}));
        });
        check("a second table", &|items| {
            items.push(json!({"table": {"family": "ip", "name": "nat", "handle": 60}}));
        });
        check("the table gone", &|items| {
            items.retain(|i| i.get("table").is_none());
        });
        // Not nft's JSON at all.
        for text in [
            "",
            "table inet rast {}",
            "{}",
            r#"{"nftables": 1}"#,
            r#"{"nftables": [1]}"#,
            r#"{"nftables": [{"a": 1, "b": 2}]}"#,
            r#"{"nftables": []}"#,
        ] {
            assert_eq!(
                verify_readback(&sets, text).unwrap_err().code(),
                "nft_mismatch",
                "{text:?}"
            );
        }
        // A read-back of other sets differs too.
        let other = deny_sets(&[host("198.51.100.1", 24)], &[]).unwrap();
        assert!(verify_readback(&other, &readback_for(&sets)).is_err());
    }

    #[test]
    fn a_read_back_may_merge_or_split_elements_without_changing_them() {
        let sets = sample_sets();
        let mut doc: Value = serde_json::from_str(&readback_for(&sets)).unwrap();
        let items = doc["nftables"].as_array_mut().unwrap();
        let at = items
            .iter()
            .position(|i| i["set"]["name"] == "deny4")
            .unwrap();
        // 10.0.0.0/8 as a range, and 127.0.0.0/8 as two /9 halves.
        let elem = items[at]["set"]["elem"].as_array_mut().unwrap();
        for e in elem.iter_mut() {
            if e["prefix"]["addr"] == "10.0.0.0" {
                *e = json!({"range": ["10.0.0.0", "10.255.255.255"]});
            }
            if e["prefix"]["addr"] == "127.0.0.0" {
                *e = json!({"prefix": {"addr": "127.0.0.0", "len": 9}});
            }
        }
        elem.push(json!({"prefix": {"addr": "127.128.0.0", "len": 9}}));
        assert_eq!(verify_readback(&sets, &doc.to_string()), Ok(()));
    }

    #[test]
    fn changed_addresses_add_only_what_is_new() {
        let before = sets_of(&[host("192.0.2.10", 24), host("2001:db8:1:2::10", 64)]);
        // The same list again: nothing to add.
        let same = additions(&before, &before);
        assert!(same.is_empty() && same.nft_script().is_none());
        // A new address on a new network, and a new IPv6 prefix.
        let after = sets_of(&[
            host("192.0.2.10", 24),
            host("198.51.100.5", 24),
            host("2001:db8:1:2::10", 64),
            host("2001:db8:9::1", 64),
        ]);
        let add = additions(&before, &after);
        assert_eq!(add.v4_elements(), vec!["198.51.100.0/24"]);
        assert_eq!(add.v6_elements(), vec!["2001:db8:9::/56"]);
        assert_eq!(
            add.nft_script().unwrap(),
            "add element inet rast deny4 { 198.51.100.0/24 }\nadd element inet rast deny6 { 2001:db8:9::/56 }\n"
        );
        // Only IPv4 changed: one line.
        let v4_only = sets_of(&[
            host("192.0.2.10", 24),
            host("198.51.100.5", 24),
            host("2001:db8:1:2::10", 64),
        ]);
        let script = additions(&before, &v4_only).nft_script().unwrap();
        assert_eq!(script, "add element inet rast deny4 { 198.51.100.0/24 }\n");
        // A network that now covers an older single address adds the rest
        // only: nft refuses overlapping elements.
        let narrow = sets_of(&[host("203.0.113.9", 8)]);
        let wide = sets_of(&[host("203.0.113.9", 24)]);
        let add = additions(&narrow, &wide);
        let elements = add.v4_elements();
        assert!(!elements.is_empty());
        assert!(
            !elements
                .iter()
                .any(|e| e == "203.0.113.9" || e == "203.0.113.9/32"),
            "{elements:?}"
        );
        assert_eq!(narrow.union(&wide), wide);
        // A removed address stays denied through the union.
        let gone = sets_of(&[host("203.0.113.77", 32)]);
        let kept = after.union(&gone);
        assert!(kept.contains(ip("203.0.113.77")) && kept.contains(ip("198.51.100.5")));
        // And a shrinking list adds nothing.
        assert!(additions(&after, &before).is_empty());
    }

    #[test]
    fn resolv_conf_and_hosts_carry_only_the_plan() {
        let text = resolv_conf();
        assert_eq!(text.lines().count(), RESOLVERS.len() + 1);
        for (line, resolver) in text.lines().zip(RESOLVERS) {
            assert_eq!(line, format!("nameserver {resolver}"));
            assert!(resolver.parse::<IpAddr>().is_ok());
        }
        assert!(text.ends_with("options timeout:2 attempts:2\n"));
        // Cloudflare and Quad9, both families, in the first three lines.
        let first: Vec<&str> = RESOLVERS[..3].to_vec();
        assert!(first.iter().any(|r| r.starts_with("1.1.1.")));
        assert!(first.iter().any(|r| r.starts_with("9.9.9.")));
        assert!(first.iter().any(|r| r.contains(':')));
        assert!(!text.contains("search") && !text.contains("domain"));
        assert_eq!(hosts_file(), "127.0.0.1 localhost\n::1 localhost\n");
    }

    #[test]
    fn pasta_forwards_no_port_and_maps_no_host_address() {
        let args = pasta_args(4242).unwrap();
        assert_eq!(
            args.join(" "),
            "--config-net --netns /proc/4242/ns/net --no-netns-quit \
             --foreground --quiet --ns-ifname tap0 --map-host-loopback none \
             --map-guest-addr none -t none -u none -T none -U none --no-dhcp --no-dhcpv6 \
             --no-ra"
        );
        let value_of = |flag: &str| {
            let at = args
                .iter()
                .position(|a| a == flag)
                .unwrap_or_else(|| panic!("{flag}"));
            args[at + 1].as_str()
        };
        for flag in [
            "-t",
            "-u",
            "-T",
            "-U",
            "--map-host-loopback",
            "--map-guest-addr",
        ] {
            assert_eq!(value_of(flag), "none", "{flag}");
            assert_eq!(args.iter().filter(|a| *a == flag).count(), 1, "{flag}");
        }
        // No forward, address or port value, and no flag that undoes one.
        for banned in [
            "auto",
            "all",
            "-p",
            "--tcp-ports",
            "--udp-ports",
            "--map-gw",
            "--no-map-gw",
            "--splice-only",
            "--userns",
            "--ns-mac-addr",
            "--address",
            "--gateway",
            "--dns",
            "--dns-forward",
            "--dns-host",
            "--ipv4-only",
            "--ipv6-only",
            // The unit runs pasta as its user; passt-mode options refuse.
            "--runas",
            "--no-dhcp-dns",
            "--no-dhcp-search",
        ] {
            assert!(!args.iter().any(|a| a == banned), "{banned}");
        }
        assert!(
            !args
                .iter()
                .any(|a| a.chars().next().is_some_and(|c| c.is_ascii_digit())),
            "{args:?}"
        );
        assert_eq!(value_of("--ns-ifname"), TAP_NAME);
        assert_eq!(PASTA_PATH, "/usr/bin/pasta");
        // Pids outside Linux's range refuse.
        for pid in [0, 1, PID_MAX + 1, u32::MAX] {
            assert_eq!(pasta_args(pid).unwrap_err().code(), "bad_request", "{pid}");
        }
        assert!(pasta_args(2).is_ok() && pasta_args(PID_MAX).is_ok());
    }

    #[test]
    fn readback_argv_names_the_table() {
        assert_eq!(READBACK_ARGV.join(" "), "nft -j list table inet rast");
    }
}
