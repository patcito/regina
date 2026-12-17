//! Pairing links (COMPAT R): `regina://pair?v=1&n=..&id=..&q=..&t=..&pin=..&tok=..`.

#[derive(Clone, PartialEq, Eq)]
pub struct Pairing {
    pub name: String,
    pub id: String,
    pub quic: Vec<String>,
    pub tcp: Vec<String>,
    pub pin: String,
    pub token: String,
}

/// Never prints the bearer token.
impl std::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pairing")
            .field("name", &self.name)
            .field("id", &self.id)
            .field("quic", &self.quic)
            .field("tcp", &self.tcp)
            .field("pin", &self.pin)
            .field("token", &format_args!("<{} bytes>", self.token.len()))
            .finish()
    }
}

/// Extracts a `regina://pair?...` link from raw input (plain text, `rgn pair`
/// human output with QR art, or `rgn pair` JSON output `{"uri": "regina://pair?..."}`).
pub fn extract_link(raw: &str) -> String {
    if let Some(start) = raw.find("regina://pair?") {
        let rest = &raw[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ',' | '}'))
            .unwrap_or(rest.len());
        return rest[..end].to_string();
    }
    raw.trim().to_string()
}

const MAX_LINK: usize = 8 * 1024;
const MAX_ADDRS: usize = 16;

/// Percent-encodes everything but `A-Za-z0-9-._~`.
pub fn encode_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_value(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let h = s.get(i + 1..i + 3)?;
                out.push(u8::from_str_radix(h, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

impl Pairing {
    pub fn link(&self) -> String {
        let mut s = format!("regina://pair?v=1&n={}&id={}", encode_value(&self.name), encode_value(&self.id));
        for q in &self.quic {
            s.push_str(&format!("&q={}", encode_value(q)));
        }
        for t in &self.tcp {
            s.push_str(&format!("&t={}", encode_value(t)));
        }
        s.push_str(&format!("&pin={}&tok={}", encode_value(&self.pin), encode_value(&self.token)));
        s
    }

    pub fn parse(link: &str) -> Result<Pairing, String> {
        if link.len() > MAX_LINK {
            return Err("the pairing link is too long".into());
        }
        let query = link
            .strip_prefix("regina://pair?")
            .ok_or_else(|| "not a Regina pairing link (regina://pair?...)".to_string())?;
        let (mut v, mut n, mut id, mut pin, mut tok) = (None, None, None, None, None);
        let (mut quic, mut tcp) = (Vec::new(), Vec::new());
        for kv in query.split('&').filter(|kv| !kv.is_empty()) {
            let (k, raw) = kv.split_once('=').unwrap_or((kv, ""));
            let val = decode_value(raw).ok_or_else(|| format!("bad encoding in {k}"))?;
            let once = |slot: &mut Option<String>| {
                if slot.replace(val.clone()).is_some() { Err(format!("{k} given twice")) } else { Ok(()) }
            };
            match k {
                "v" => once(&mut v)?,
                "n" => once(&mut n)?,
                "id" => once(&mut id)?,
                "pin" => once(&mut pin)?,
                "tok" => once(&mut tok)?,
                "q" => quic.push(val),
                "t" => tcp.push(val),
                "s" => {
                    return Err("one-time pairing codes are not supported: run `rgn pair` on the server again".into());
                }
                _ => {}
            }
        }
        if v.as_deref() != Some("1") {
            return Err("unsupported pairing link version".into());
        }
        let text_ok = |s: &str| {
            !s.is_empty()
                && s.chars().count() <= 256
                && !s.chars().any(|c| c.is_control() || ('\u{202a}'..='\u{202e}').contains(&c) || ('\u{2066}'..='\u{2069}').contains(&c))
        };
        let name = n.filter(|s| text_ok(s)).ok_or("bad or missing name (n)")?;
        let id = id.filter(|s| text_ok(s)).ok_or("bad or missing core id (id)")?;
        if quic.is_empty() && tcp.is_empty() {
            return Err("no address to dial (q or t)".into());
        }
        if quic.len() > MAX_ADDRS || tcp.len() > MAX_ADDRS {
            return Err("too many addresses".into());
        }
        for a in quic.iter().chain(&tcp) {
            if a.is_empty() || a.len() > 256 || a.chars().any(char::is_whitespace) {
                return Err(format!("bad address {a:?}"));
            }
        }
        let pin = pin.and_then(|p| crate::direct::normalize_pin(&p)).ok_or("bad or missing pin")?;
        let token = tok
            .filter(|t| (16..=4096).contains(&t.len()) && t.chars().all(|c| c.is_ascii_graphic() || (!c.is_ascii() && !c.is_whitespace() && !c.is_control())))
            .ok_or("bad or missing token (tok)")?;
        Ok(Pairing { name, id, quic, tcp, pin, token })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Pairing {
        Pairing {
            name: "my box".into(),
            id: "cd31aa66288ad9cbd8da316faf548441".into(),
            quic: vec!["127.0.0.1:35869".into(), "[::1]:1".into()],
            tcp: vec!["127.0.0.1:41485".into()],
            pin: "ab".repeat(32),
            token: "pair-token-0123456789abcdef".into(),
        }
    }

    #[test]
    fn link_shape() {
        let l = sample().link();
        assert!(l.starts_with("regina://pair?v=1&n=my%20box&id=cd31"));
        assert!(l.contains("&q=127.0.0.1%3A35869&q=%5B%3A%3A1%5D%3A1&t=127.0.0.1%3A41485&pin="));
        assert_eq!(Pairing::parse(&l), Ok(sample()));
    }

    #[test]
    fn readers_refuse() {
        assert!(Pairing::parse("regina://pair?v=2&n=a&id=b&q=x:1").is_err());
        let s = Pairing::parse(&format!("{}&s=abc", sample().link())).unwrap_err();
        assert!(s.contains("one-time"));
        assert!(Pairing::parse(&format!("{}&v=1", sample().link())).is_err(), "v twice");
        let plus = sample().link().replace("my%20box", "my+box");
        assert_eq!(Pairing::parse(&plus).unwrap().name, "my box");
        assert!(Pairing::parse(&format!("{}&zz=ignored", sample().link())).is_ok());
    }

    #[test]
    fn debug_redacts_token_and_extract_link_finds_uri() {
        let p = sample();
        let dbg = format!("{p:?}");
        assert!(!dbg.contains(&p.token), "Debug leaked token: {dbg}");
        assert!(dbg.contains("<27 bytes>"), "Debug should show token length: {dbg}");

        let noisy = format!("Scan this QR code:\n████\nLink: '{}' \n", p.link());
        assert_eq!(extract_link(&noisy), p.link());
        assert_eq!(Pairing::parse(&extract_link(&noisy)), Ok(p));
    }
}
