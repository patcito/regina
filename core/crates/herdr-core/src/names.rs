//! Made-up terminal names (`drifting-cedar`), for runs that ask for one.

const ADJECTIVES: &[&str] = &[
    "amber",
    "brave",
    "calm",
    "clever",
    "crisp",
    "dapper",
    "drifting",
    "eager",
    "fuzzy",
    "gentle",
    "golden",
    "hidden",
    "humble",
    "jolly",
    "keen",
    "lively",
    "lucky",
    "mellow",
    "misty",
    "nimble",
    "quiet",
    "rapid",
    "rustic",
    "silent",
    "silver",
    "sleepy",
    "snowy",
    "sunny",
    "swift",
    "tidy",
    "velvet",
    "wandering",
];

const NOUNS: &[&str] = &[
    "aspen", "badger", "brook", "cedar", "comet", "cove", "falcon", "fern", "fjord", "harbor", "heron", "lagoon",
    "lantern", "maple", "meadow", "otter", "pebble", "pine", "quartz", "raven", "reef", "ridge", "river", "sparrow",
    "summit", "thistle", "tundra", "valley", "willow", "wren", "yarrow", "zephyr",
];

/// An `adjective-noun` name that `taken` refuses for none, starting from a
/// random pick (`seed`). Once every pair is taken, a number goes on the end.
pub fn auto(seed: u64, taken: impl Fn(&str) -> bool) -> String {
    let pairs = (ADJECTIVES.len() * NOUNS.len()) as u64;
    let pair = |i: u64| {
        let i = ((seed % pairs) + i) % pairs;
        format!("{}-{}", ADJECTIVES[(i / NOUNS.len() as u64) as usize], NOUNS[(i % NOUNS.len() as u64) as usize])
    };
    if let Some(name) = (0..pairs).map(pair).find(|n| !taken(n)) {
        return name;
    }
    (2..).map(|n| format!("{}-{n}", pair(0))).find(|n| !taken(n)).expect("some number is free")
}

/// A random seed for [`auto`].
pub fn seed() -> u64 {
    u64::from_str_radix(&crate::platform::random_hex()[..16], 16).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_valid_and_never_one_already_taken() {
        let mut taken = std::collections::HashSet::new();
        for seed in 0..(ADJECTIVES.len() * NOUNS.len() + 3) as u64 {
            let name = auto(seed % 7, |n| taken.contains(n));
            crate::addr::check_name(&name).unwrap();
            assert!(taken.insert(name.clone()), "{name} given twice");
        }
        assert!(taken.iter().any(|n| n.ends_with("-2")), "every pair taken: numbered");
        assert_eq!(auto(6 * 32 + 3, |_| false), "drifting-cedar");
    }
}
