//! Numeric IPv4/IPv6 blocklist logic from `ssrfGuard.js`.

/// Parse dotted IPv4 to a 32-bit integer.
pub fn ipv4_to_int(host: &str) -> Option<u32> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut value = 0u32;
    for part in parts {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let octet: u32 = part.parse().ok()?;
        if octet > 255 {
            return None;
        }
        value = value * 256 + octet;
    }
    Some(value)
}

const BLOCKED_V4_RANGES: &[(u32, u32)] = &[
    (0x00000000, 8),
    (0x0a000000, 8),
    (0x64400000, 10),
    (0x7f000000, 8),
    (0xa9fe0000, 16),
    (0xac100000, 12),
    (0xc0a80000, 16),
];

pub fn is_blocked_ipv4_int(ip: u32) -> bool {
    BLOCKED_V4_RANGES.iter().any(|(base, bits)| {
        let mask = if *bits == 0 {
            0
        } else {
            0xffff_ffffu32 << (32 - bits)
        };
        (ip & mask) == (*base & mask)
    })
}

pub fn is_blocked_ipv4(host: &str) -> bool {
    ipv4_to_int(host).is_some_and(is_blocked_ipv4_int)
}

fn parse_hextets(s: &str) -> Option<Vec<u16>> {
    if s.is_empty() {
        return Some(Vec::new());
    }
    s.split(':')
        .map(|seg| {
            if seg.is_empty() || seg.len() > 4 || !seg.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            u16::from_str_radix(seg, 16).ok()
        })
        .collect()
}

/// Parse textual IPv6, including IPv4 tails and `::` compression, into 8 groups.
pub fn parse_ipv6_to_groups(raw: &str) -> Option<[u16; 8]> {
    let mut host = raw.to_ascii_lowercase();
    let mut v4_groups: Option<[u16; 2]> = None;
    if let Some(pos) = host.rfind('.') {
        let start = host[..pos].rfind([':', '[']).map(|i| i + 1).unwrap_or(0);
        let tail = &host[start..];
        let v4 = ipv4_to_int(tail)?;
        v4_groups = Some([(v4 >> 16) as u16, v4 as u16]);
        host.truncate(start);
        if !host.ends_with("::") && host.ends_with(':') {
            host.pop();
        }
    }
    let parts: Vec<&str> = host.split("::").collect();
    if parts.len() > 2 {
        return None;
    }
    let (head, tail) = if parts.len() == 2 {
        (parse_hextets(parts[0])?, parse_hextets(parts[1])?)
    } else {
        (parse_hextets(parts[0])?, Vec::new())
    };
    let v4_len = v4_groups.map_or(0, |_| 2);
    let missing = 8i32 - head.len() as i32 - tail.len() as i32 - v4_len;
    if missing < 0 || (parts.len() == 1 && missing != 0) {
        return None;
    }
    let mut all = Vec::with_capacity(8);
    all.extend(head);
    all.extend(std::iter::repeat_n(0, missing as usize));
    all.extend(tail);
    if let Some(v) = v4_groups {
        all.extend(v);
    }
    all.try_into().ok()
}

pub fn is_blocked_ipv6_groups(g: [u16; 8]) -> bool {
    if g[..7].iter().all(|x| *x == 0) && g[7] == 1 {
        return true;
    }
    if g.iter().all(|x| *x == 0) {
        return true;
    }
    if (g[0] & 0xffc0) == 0xfe80 {
        return true;
    }
    if (g[0] & 0xfe00) == 0xfc00 {
        return true;
    }
    let low32 = ((g[6] as u32) << 16) | g[7] as u32;
    if g[..5].iter().all(|x| *x == 0) && g[5] == 0xffff {
        return is_blocked_ipv4_int(low32);
    }
    if g[0] == 0x0064 && g[1] == 0xff9b && g[2..6].iter().all(|x| *x == 0) {
        return is_blocked_ipv4_int(low32);
    }
    if g[..6].iter().all(|x| *x == 0) && low32 != 0 && low32 != 1 {
        return is_blocked_ipv4_int(low32);
    }
    false
}

pub fn any_blocked(addresses: &[String]) -> bool {
    addresses.iter().any(|address| {
        is_blocked_ipv4(address)
            || parse_ipv6_to_groups(address).is_some_and(is_blocked_ipv6_groups)
    })
}
