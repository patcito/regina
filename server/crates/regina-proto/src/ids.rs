//! Terminal ids (COMPAT T1) and names (T2).

mod block;

/// The symbols after an id's leading digit.
pub const ALPHABET: &[u8; 30] = b"0123456789bcdfghjkmnpqrstvwxyz";

/// The address of terminal number `n` (n >= 1): t1..t9, t10, t1b, ..., t9z, t100, ...
pub fn address(n: u64) -> String {
    assert!(n >= 1, "terminal numbers start at 1");
    let (mut start, mut width, mut k) = (1u64, 1u64, 0u32);
    // Block k holds 9 * 30^k numbers.
    // Compare the quotient so the last (partial) block never overflows.
    while !block::in_block(n, start, width) {
        start += 9 * width;
        width *= 30;
        k += 1;
    }
    let off = n - start;
    let lead = 1 + off / width;
    let mut rest = off % width;
    let mut tail = vec![b'0'; k as usize];
    for i in (0..k as usize).rev() {
        tail[i] = ALPHABET[(rest % 30) as usize];
        rest /= 30;
    }
    format!("t{lead}{}", String::from_utf8(tail).unwrap())
}

/// The number behind an id-shaped address.
pub fn number(addr: &str) -> Option<u64> {
    if !is_id(addr) {
        return None;
    }
    let b = &addr.as_bytes()[1..];
    let k = b.len() - 1;
    let (mut start, mut width) = (1u64, 1u64);
    for _ in 0..k {
        start = start.checked_add(9u64.checked_mul(width)?)?;
        width = width.checked_mul(30)?;
    }
    let lead = u64::from(b[0] - b'0');
    let mut rest = 0u64;
    for c in &b[1..] {
        let d = ALPHABET.iter().position(|a| a == c)? as u64;
        rest = rest.checked_mul(30)?.checked_add(d)?;
    }
    start.checked_add((lead - 1).checked_mul(width)?)?.checked_add(rest)
}

/// `t[1-9][alphabet]*`.
pub fn is_id(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0] == b't' && (b'1'..=b'9').contains(&b[1]) && b[2..].iter().all(|c| ALPHABET.contains(c))
}

/// 1-32 of `a-z 0-9 - _ .`, starting with a letter or digit, not id-shaped.
pub fn name_ok(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 32
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-_.".contains(c))
        && !is_id(s)
}

pub fn bad_name(s: &str) -> crate::rpc::RpcError {
    crate::rpc::RpcError::invalid(format!(
        "bad name {s:?}: use 1-32 of a-z 0-9 - _ . starting with a letter or digit, not shaped like an id (t7)"
    ))
}

/// Turns any text into a valid name, or None (used for a host's name).
pub fn clean_name(s: &str) -> Option<String> {
    let mut out: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c) { c } else { '-' })
        .collect();
    while out.starts_with(|c: char| !c.is_ascii_alphanumeric()) {
        out.remove(0);
    }
    out.truncate(32);
    name_ok(&out).then_some(out)
}

const ADJECTIVES: &[&str] = &[
    "amber", "brisk", "calm", "clever", "cozy", "crisp", "dapper", "eager", "fancy", "fuzzy", "gentle", "glad",
    "happy", "jolly", "keen", "lively", "lucky", "merry", "mellow", "nimble", "plucky", "proud", "quick", "quiet",
    "rapid", "rosy", "sharp", "shiny", "snappy", "sunny", "swift", "tidy", "vivid", "warm", "witty", "zesty",
];
const NOUNS: &[&str] = &[
    "badger", "beacon", "bison", "cedar", "comet", "coral", "crane", "delta", "ember", "falcon", "fern", "finch",
    "fjord", "gecko", "harbor", "heron", "island", "lark", "lotus", "maple", "meadow", "otter", "panda", "pebble",
    "pine", "quartz", "raven", "river", "robin", "sparrow", "summit", "tulip", "walrus", "willow", "yak", "zephyr",
];

/// An `adjective-noun` name not in `taken` (then `-2`, `-3`, ...). `seed` picks the pair.
pub fn auto_name(seed: u64, taken: impl Fn(&str) -> bool) -> String {
    let pairs = (ADJECTIVES.len() * NOUNS.len()) as u64;
    for i in 0..pairs {
        let k = seed.wrapping_add(i.wrapping_mul(7919)) % pairs;
        let n = format!("{}-{}", ADJECTIVES[(k / NOUNS.len() as u64) as usize], NOUNS[(k % NOUNS.len() as u64) as usize]);
        if !taken(&n) {
            return n;
        }
    }
    let base = format!("{}-{}", ADJECTIVES[0], NOUNS[0]);
    (2..).map(|i| format!("{base}-{i}")).find(|n| !taken(n)).unwrap()
}

#[cfg(test)]
mod tests {
    #[test]
    fn largest_terminal_numbers_round_trip() {
        for n in u64::MAX - 100..=u64::MAX {
            assert_eq!(number(&address(n)), Some(n));
        }
    }

    use super::*;

    #[test]
    fn addresses_from_the_spec() {
        for (n, a) in [(1, "t1"), (9, "t9"), (10, "t10"), (20, "t1b"), (39, "t1z"), (40, "t20"), (279, "t9z"), (280, "t100"), (8380, "t1000")] {
            assert_eq!(address(n), a, "{n}");
            assert_eq!(number(a), Some(n), "{a}");
        }
    }

    #[test]
    fn round_trip_many() {
        for n in 1..20000 {
            let a = address(n);
            assert!(is_id(&a));
            assert_eq!(number(&a), Some(n));
        }
        let big = address(u64::from(u32::MAX));
        assert_eq!(number(&big), Some(u64::from(u32::MAX)));
    }

    #[test]
    fn id_shapes() {
        for s in ["t14", "t440s", "t1"] {
            assert!(is_id(s), "{s}");
        }
        for s in ["t0", "t01", "t1a", "t1l", "tmp", "t", "x1"] {
            assert!(!is_id(s), "{s}");
        }
    }

    #[test]
    fn names() {
        assert!(name_ok("life") && name_ok("a.b-c_d") && name_ok("9lives"));
        assert!(!name_ok("T1") && !name_ok("t7") && !name_ok("-x") && !name_ok("") && !name_ok(&"a".repeat(33)));
        assert_eq!(clean_name("My-Laptop.local"), Some("my-laptop.local".into()));
        assert_eq!(clean_name("--Box 1"), Some("box-1".into()));
        assert_eq!(clean_name("???"), None);
        let n = auto_name(3, |_| false);
        assert!(name_ok(&n));
        let n2 = auto_name(3, |x| x == n);
        assert_ne!(n, n2);
    }
}
