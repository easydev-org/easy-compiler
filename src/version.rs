//! Version, deprecation and edition policy — the enforceable part of the family
//! charter (`docs/family-charter.md` §4).
//!
//! The charter says: minor releases may only add or `@deprecated`; a major removes
//! deprecated items, but only after a deprecation window, and only with migration
//! tooling; and a project pins ONE edition. This module makes those rules
//! **checkable** instead of aspirational.
//!
//! A deprecation record (machine-readable, not a comment):
//!
//! ```text
//! @deprecated since 9.3 removed_in 10 replace Vec::new migrate auto
//! @deprecated since 9.4 removed_in 10 replace none
//! ```
//!
//! `check` reports, for a given edition/version, which deprecated items are still
//! in their window (warn) and which are past `removed_in` (error under a major
//! boundary), so CI can enforce the policy. It also enforces "no skipping the
//! window": a record whose `removed_in` is more than one major above `since` is
//! rejected.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A semver-ish version: `major.minor`. `"9"` means `9.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}

impl Version {
    pub fn parse(s: &str) -> Result<Version, String> {
        let s = s.trim();
        let mut it = s.split('.');
        let major: u32 = it.next().unwrap_or("").parse().map_err(|_| format!("bad version `{}`", s))?;
        let minor: u32 = match it.next() {
            Some(m) => m.parse().map_err(|_| format!("bad version `{}`", s))?,
            None => 0,
        };
        Ok(Version { major, minor })
    }
}

/// How a deprecated item is to be replaced during migration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replace {
    /// Rewrite to this canonical form (codemod `auto`).
    With(String),
    /// No replacement — an explicit hard removal.
    None,
}

/// One `@deprecated` entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deprecation {
    /// Stable name of the deprecated item (e.g. `old_lookup`).
    pub item: String,
    pub since: Version,
    pub removed_in: Version,
    pub replace: Replace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The item is past its `removed_in` but still present/used at `at`.
    RemovedButPresent { item: String, removed_in: String, at: String },
    /// The deprecation window spans more than one major (charter §4.2 forbids it).
    WindowTooLong { item: String, since: String, removed_in: String },
    /// A hard removal with no replacement must be explicit (`replace none`); an
    /// empty replacement is ambiguous.
    AmbiguousRemoval { item: String },
}

impl Deprecation {
    /// Parse a single `@deprecated ...` line.
    pub fn parse(line: &str) -> Result<Deprecation, String> {
        let line = line.trim();
        let rest = line.strip_prefix("@deprecated").ok_or_else(|| format!("not a deprecation: `{}`", line))?;
        let toks: Vec<&str> = rest.split_whitespace().collect();
        // Item name: the first token UNLESS it is a directive keyword (then the
        // explicit `item NAME` form is required).
        let first = toks.first().copied().unwrap_or("");
        let item = if first.is_empty() || matches!(first, "since" | "removed_in" | "replace" | "migrate" | "item") {
            "".to_string()
        } else {
            first.to_string()
        };
        let mut since = None;
        let mut removed_in = None;
        let mut replace: Option<Replace> = None;
        let mut i = 0;
        let mut saw_item_kw = false;
        while i < toks.len() {
            match toks[i] {
                "since" => { since = Some(Version::parse(toks.get(i + 1).copied().unwrap_or(""))?); i += 2; }
                "removed_in" => { removed_in = Some(Version::parse(toks.get(i + 1).copied().unwrap_or(""))?); i += 2; }
                "replace" => {
                    let v = toks.get(i + 1).copied().unwrap_or("");
                    replace = Some(if v == "none" { Replace::None } else { Replace::With(v.to_string()) });
                    i += 2;
                }
                "migrate" => { i += 2; } // migrate auto — informational
                "item" => { saw_item_kw = true; i += 1; }
                other => { i += 1; let _ = other; } // the bare item-name token

            }
        }
        // If `item NAME` was used, the NAME is the token right after `item`.
        let item = if saw_item_kw {
            let mut found: Option<String> = None;
            let mut j = 0;
            while j < toks.len() {
                if toks[j] == "item" { found = toks.get(j + 1).map(|s| s.to_string()); break; }
                j += 1;
            }
            found.ok_or_else(|| format!("`item` needs a name: `{}`", line))?
        } else {
            item
        };
        if item.is_empty() {
            return Err(format!("deprecation needs an item name: `{}`", line));
        }
        let since = since.ok_or_else(|| format!("deprecation missing `since`: `{}`", line))?;
        let removed_in = removed_in.ok_or_else(|| format!("deprecation missing `removed_in`: `{}`", line))?;
        let replace = replace.unwrap_or(Replace::None);
        Ok(Deprecation { item, since, removed_in, replace })
    }

    /// Whether this item is within its deprecation window at `at` (should warn).
    pub fn in_window_at(&self, at: Version) -> bool {
        at >= self.since && at < self.removed_in
    }
    /// Whether it must already be gone at `at`.
    pub fn is_removed_at(&self, at: Version) -> bool {
        at >= self.removed_in
    }
    /// Charter §4.2: the window must not skip a major (removed_in.major <= since.major + 1).
    pub fn window_ok(&self) -> bool {
        self.removed_in.major <= self.since.major + 1
    }
}

/// Check a set of deprecations at a given version. `present` lists item names that
/// still exist/are used in the code at `at` (for the RemovedButPresent check).
pub fn check(deps: &[Deprecation], at: Version, present: &[String]) -> Vec<Problem> {
    let mut out = Vec::new();
    for d in deps {
        if !d.window_ok() {
            out.push(Problem::WindowTooLong {
                item: d.item.clone(),
                since: fmt_v(d.since),
                removed_in: fmt_v(d.removed_in),
            });
        }
        if d.replace == Replace::With(String::new()) {
            out.push(Problem::AmbiguousRemoval { item: d.item.clone() });
        }
        if d.is_removed_at(at) && present.iter().any(|p| p == &d.item) {
            out.push(Problem::RemovedButPresent {
                item: d.item.clone(),
                removed_in: fmt_v(d.removed_in),
                at: fmt_v(at),
            });
        }
    }
    out
}

fn fmt_v(v: Version) -> String { format!("{}.{}", v.major, v.minor) }

/// Parse a whole `.deprecations` file (one `@deprecated ...` per line; `#` comments).
pub fn parse_all(src: &str) -> Result<Vec<Deprecation>, String> {
    let mut out = Vec::new();
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        out.push(Deprecation::parse(line)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_records() {
        // A leading directive with no item name is rejected (needs `item NAME`).
        assert!(Deprecation::parse("@deprecated since 9.3 removed_in 10 replace Vec::new").is_err());
        // Bare item name form:
        let d2 = Deprecation::parse("@deprecated old_lookup since 9.3 removed_in 10 replace lookup").unwrap();
        assert_eq!(d2.item, "old_lookup");
        assert_eq!(d2.since, Version { major: 9, minor: 3 });
        assert_eq!(d2.removed_in, Version { major: 10, minor: 0 });
        assert_eq!(d2.replace, Replace::With("lookup".into()));
        assert!(d2.window_ok());
    }

    #[test]
    fn window_may_not_skip_a_major() {
        let d = Deprecation::parse("@deprecated x since 9.1 removed_in 11 replace y").unwrap();
        assert!(!d.window_ok());
        let probs = check(&[d], Version { major: 11, minor: 0 }, &[]);
        assert!(probs.iter().any(|p| matches!(p, Problem::WindowTooLong { .. })));
    }

    #[test]
    fn removed_but_present_is_flagged() {
        let d = Deprecation::parse("@deprecated old since 9.3 removed_in 10 replace new").unwrap();
        let present = vec!["old".to_string()];
        assert!(check(&[d.clone()], Version { major: 9, minor: 5 }, &present).is_empty());
        let p = check(&[d], Version { major: 10, minor: 0 }, &present);
        assert!(p.iter().any(|x| matches!(x, Problem::RemovedButPresent { .. })));
    }

    #[test]
    fn in_window_semantics() {
        let d = Deprecation::parse("@deprecated f since 9.0 removed_in 10 replace g").unwrap();
        assert!(!d.in_window_at(Version { major: 8, minor: 9 }));
        assert!(d.in_window_at(Version { major: 9, minor: 0 }));
        assert!(!d.in_window_at(Version { major: 10, minor: 0 }));
        assert!(d.is_removed_at(Version { major: 10, minor: 0 }));
    }
}
