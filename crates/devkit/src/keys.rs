//! The top-level keys brokkr claims, read from brokkr's own
//! `top-level-keys.toml`, vendored verbatim under
//! `crates/devkit/fixtures/brokkr-host/`. Host classification (`hosts.rs`)
//! and the user-layer allow-list (`compose.rs`) both read this table, so a
//! refreshed copy of the file is the whole update when brokkr claims a new
//! key; nothing here is a hand copy of brokkr's constants.
//!
//! Loading checks what the rest of the crate relies on, and refuses a fixture
//! that breaks it, so a refresh that needs code to change fails every test
//! that loads a config instead of passing on a wrong reading:
//!
//! - every claim is one this module knows, and no key is claimed twice;
//! - every `user_keys` entry is either `always` and not a key this crate reads
//!   (`project`, `include`, `host`, `data`), or `user_only`. Registry
//!   ownership, candidate recomposition and lock revalidation all assume the
//!   user layer can never add a host or a dataset; a `value` or `host_shaped`
//!   user key could do that by holding a table, and an unclaimed one would be
//!   a legacy host outright;
//! - the `host_shaped` and `user_only` keys are exactly the ones this crate
//!   handles (`HANDLED`), since their handling is per key.
use std::sync::LazyLock;

/// How brokkr claims one top-level key (the fixture's `claim`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Claim {
    /// Never a hostname section, whatever its value.
    Always,
    /// Claimed only as a non-table value; a table is a hostname section.
    Value,
    /// brokkr reads a table under the name as a hostname section when it
    /// loads as a host config. Deciding that needs brokkr's whole typed host
    /// schema, which this crate does not port, so here the key is always
    /// reserved and a host of that name is spelled `[host.<name>]`; asking
    /// for such a host beside the top-level table refuses (`hosts::select`).
    /// This is a deliberate divergence, recorded in `reference/datasets.md`.
    HostShaped,
    /// A non-table value belongs to the user-wide config, which takes it out
    /// before composition, and a project layer setting one is refused. A
    /// table under the name is a hostname section.
    UserOnly,
}

#[derive(Debug)]
pub(crate) struct Keys {
    claims: Vec<(String, Claim)>,
    user: Vec<String>,
}

const FIXTURE: &str = include_str!("../fixtures/brokkr-host/top-level-keys.toml");

/// Keys this crate reads out of the composed config. The user layer must
/// never supply one.
const READ_HERE: &[&str] = &["project", "include", "host", "data"];

static KEYS: LazyLock<Keys> = LazyLock::new(|| {
    #[expect(
        clippy::expect_used,
        reason = "the vendored fixture is compiled in, and the devkit unit tests \
                  load these same bytes, so a fixture that fails to load fails the gate"
    )]
    parse(FIXTURE).expect("vendored top-level-keys.toml")
});

/// brokkr's claim on top-level `key`, if it claims it.
pub(crate) fn claim(key: &str) -> Option<Claim> {
    KEYS.claim(key)
}

/// The only top-level keys the user-wide config may carry.
pub(crate) fn user_keys() -> &'static [String] {
    &KEYS.user
}

/// Every key brokkr claims with `claim`.
pub(crate) fn claimed(claim: Claim) -> impl Iterator<Item = &'static str> {
    KEYS.claims
        .iter()
        .filter(move |(_, c)| *c == claim)
        .map(|(name, _)| name.as_str())
}

impl Keys {
    fn claim(&self, key: &str) -> Option<Claim> {
        self.claims
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, claim)| *claim)
    }
}

pub(crate) fn parse(text: &str) -> Result<Keys, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut claims: Vec<(String, Claim)> = Vec::new();
    for entry in table
        .get("key")
        .and_then(toml::Value::as_array)
        .ok_or("no [[key]] entries")?
    {
        let field = |field: &str| {
            entry
                .get(field)
                .and_then(toml::Value::as_str)
                .ok_or_else(|| format!("a [[key]] entry has no string '{field}'"))
        };
        let name = field("name")?;
        let claim = match field("claim")? {
            "always" => Claim::Always,
            "value" => Claim::Value,
            "host_shaped" => Claim::HostShaped,
            "user_only" => Claim::UserOnly,
            other => return Err(format!("key '{name}' has unknown claim '{other}'")),
        };
        if claims.iter().any(|(n, _)| n == name) {
            return Err(format!("key '{name}' is claimed twice"));
        }
        claims.push((name.to_owned(), claim));
    }
    let user: Vec<String> = table
        .get("user_keys")
        .and_then(toml::Value::as_array)
        .ok_or("no user_keys array")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or("user_keys holds a non-string")
        })
        .collect::<Result<_, _>>()?;
    let keys = Keys { claims, user };
    for key in &keys.user {
        match keys.claim(key) {
            Some(Claim::Always) if !READ_HERE.contains(&key.as_str()) => {}
            Some(Claim::UserOnly) => {}
            other => {
                return Err(format!(
                    "user key '{key}' (claim {other:?}) could reach the host or dataset \
                     tables this crate reads from the composed config"
                ));
            }
        }
    }
    for (claim, handled) in HANDLED {
        let got: Vec<&str> = keys
            .claims
            .iter()
            .filter(|(_, c)| c == claim)
            .map(|(name, _)| name.as_str())
            .collect();
        if got != *handled {
            return Err(format!(
                "the {claim:?} keys are {got:?}, but this crate handles exactly {handled:?}; \
                 a new one needs code, not only a refreshed fixture"
            ));
        }
    }
    Ok(keys)
}

/// The claims whose handling is specific to the key, with the keys handled.
/// A `host_shaped` key is reserved outright here (a judged divergence for
/// `program`, not a rule to extend silently), and a `user_only` key's type
/// check and discard are written for `results_server`.
const HANDLED: &[(Claim, &[&str])] = &[
    (Claim::HostShaped, &["program"]),
    (Claim::UserOnly, &["results_server"]),
];
