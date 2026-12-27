//! SPEC-008 §8.3 — build-graph validator for the tier manifest (`tiers.toml`).
//!
//! Reads tiers.toml, validates it against the features enabled for this
//! compilation (cargo exposes them as CARGO_FEATURE_<NAME> env vars), and
//! panics — failing the build — on any violation:
//!
//!   1. tier direction: a free feature may not depend on a paid feature
//!   2. acyclicity: no cycles in `depends`
//!   3. dangling references: every dep exists in the manifest
//!   4. cargo sync: every manifest entry is a cargo feature, every profile
//!      meta-feature lists only known features, every feature is reachable
//!      from the selected profile
//!
//! Minimal TOML subset parser: only `[features.<name>]` tables with string
//! `tier = "..."` and string-array `depends = [...]` keys (plus `#` comments).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::path::PathBuf;

/// One manifest entry.
#[derive(Debug)]
struct Entry {
    tier: String,
    depends: Vec<String>,
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=tiers.toml");
    println!("cargo:rerun-if-changed=Cargo.toml");

    let raw = std::fs::read_to_string(manifest_dir.join("tiers.toml"))
        .expect("tiers.toml must exist (SPEC-008 §8.1)");
    let manifest = parse_manifest(&raw);

    // Features enabled for this compilation: CARGO_FEATURE_SETUP, ...
    let enabled: BTreeSet<String> = env::vars()
        .filter_map(|(k, _)| {
            k.strip_prefix("CARGO_FEATURE_")
                .map(|f| f.to_ascii_lowercase().replace('_', "-"))
        })
        .collect();

    let cargo_features = parse_cargo_features(&manifest_dir.join("Cargo.toml"));

    let mut errors: Vec<String> = Vec::new();
    validate(&manifest, &enabled, &cargo_features, &mut errors);

    if !errors.is_empty() {
        let mut msg = String::from("SPEC-008 tier validation failed (rust-app/tiers.toml):\n");
        for e in &errors {
            let _ = writeln!(msg, "  - {e}");
        }
        panic!("{msg}");
    }

    // Emit the active profile stamp for --version / status (SPEC-008 §8.5).
    let tier = if enabled.contains("profile-paid") {
        "paid"
    } else if enabled.contains("profile-free") {
        "free"
    } else {
        "dev"
    };
    println!("cargo:rustc-env=MAIL_TIER={tier}");
}

/// Validate the manifest; append human-readable violations to `errors`.
fn validate(
    manifest: &BTreeMap<String, Entry>,
    enabled: &BTreeSet<String>,
    cargo_features: &BTreeMap<String, Option<Vec<String>>>,
    errors: &mut Vec<String>,
) {
    // 3. Dangling references + collect per-feature validity.
    for (name, entry) in manifest {
        for dep in &entry.depends {
            if !manifest.contains_key(dep) {
                errors.push(format!(
                    "dangling dependency: feature `{name}` depends on `{dep}`, which is not declared in tiers.toml"
                ));
            }
        }
        let tier = unquote(&entry.tier);
        if tier != "free" && tier != "paid" {
            errors.push(format!(
                "invalid tier for `{name}`: {} (must be \"free\" or \"paid\")",
                entry.tier
            ));
        }
    }

    // 2. Acyclicity (DFS with color marking).
    let mut color: BTreeMap<&str, u8> = BTreeMap::new(); // 0 white, 1 gray, 2 black
    for name in manifest.keys() {
        let name: &str = name;
        if !matches!(color.get(name), Some(1 | 2)) {
            let mut stack = vec![(name, false)];
            while let Some((node, processed)) = stack.pop() {
                if processed {
                    color.insert(node, 2);
                    continue;
                }
                if color.get(node) == Some(&2) {
                    continue;
                }
                color.insert(node, 1);
                stack.push((node, true));
                if let Some(entry) = manifest.get(node) {
                    for dep in &entry.depends {
                        match color.get(dep.as_str()) {
                            Some(1) => errors
                                .push(format!("dependency cycle involving `{node}` -> `{dep}`")),
                            None | Some(0) => stack.push((dep.as_str(), false)),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    // 1. Tier direction: free feature may not depend on paid feature.
    for (name, entry) in manifest {
        let tier = unquote(&entry.tier);
        if tier == "free" {
            for dep in &entry.depends {
                if manifest
                    .get(dep)
                    .is_some_and(|d| unquote(&d.tier) == "paid")
                {
                    errors.push(format!(
                        "tier violation: free feature `{name}` depends on paid feature `{dep}` (SPEC-008 §8.3 rule 1)"
                    ));
                }
            }
        }
    }

    // 4a. Cargo sync: every manifest entry exists as a cargo feature.
    for name in manifest.keys() {
        if !cargo_features.contains_key(name.as_str()) {
            errors.push(format!(
                "cargo sync: `{name}` is in tiers.toml but has no [features] entry in Cargo.toml"
            ));
        }
    }

    // 4b. Profile meta-features list only known features.
    for (profile, members) in cargo_features
        .iter()
        .filter(|(k, _)| k.starts_with("profile-"))
    {
        if let Some(members) = members {
            for m in members {
                let m = unquote(m);
                if !manifest.contains_key(&m) && !m.starts_with("profile-") {
                    errors.push(format!(
                        "cargo sync: profile `{profile}` lists `{m}`, which is not a tiers.toml feature"
                    ));
                }
            }
        }
    }

    // 4c. Reachability: when a profile is selected, every feature in it must
    // be enabled, and every manifest feature must be reachable from some
    // selected profile.
    let selected_profile = if enabled.contains("profile-paid") {
        Some("profile-paid")
    } else if enabled.contains("profile-free") {
        Some("profile-free")
    } else {
        None
    };
    let profile_members = selected_profile
        .and_then(|p| cargo_features.get(p))
        .and_then(|m| m.as_ref());
    if let (Some(profile), Some(members)) = (selected_profile, profile_members) {
        // Resolve transitively (profile-paid implies profile-free).
        let mut reached: BTreeSet<String> = BTreeSet::new();
        let mut queue: Vec<String> = Vec::new();
        for m in members {
            queue.push(unquote(m));
        }
        while let Some(f) = queue.pop() {
            if !reached.insert(f.clone()) {
                continue;
            }
            if let Some(sub) = cargo_features.get(&f).and_then(|m| m.as_ref()) {
                for s in sub {
                    let member = unquote(s);
                    // `dep:name` / `name?/feat` are cargo dependency edges,
                    // not feature names (SPEC-008 §8.1).
                    if member.starts_with("dep:") || member.contains('/') {
                        continue;
                    }
                    queue.push(member);
                }
            }
        }
        for f in &reached {
            if !enabled.contains(f) {
                errors.push(format!(
                    "cargo sync: profile `{profile}` includes `{f}` but it is not enabled for this build"
                ));
            }
        }
        // Reachability (SPEC-008 §8.3 rule 4): every *free* feature must be
        // reachable from any selected profile (paid ⊇ free). Paid features
        // are expected to be absent from profile-free — they still exist in
        // that build as paid_plan_required stubs (§8.4).
        for (name, entry) in manifest {
            let tier = unquote(&entry.tier);
            if tier == "free" && !reached.contains(name) {
                errors.push(format!(
                    "unreachable feature: free feature `{name}` is declared in tiers.toml but not included in `{profile}`"
                ));
            }
        }
    }
}

/// Parse the minimal tiers.toml subset into a map of feature entries.
fn parse_manifest(raw: &str) -> BTreeMap<String, Entry> {
    let mut map: BTreeMap<String, Entry> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in raw.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest.trim_end_matches(']').trim();
            let feat = name
                .strip_prefix("features.")
                .unwrap_or_else(|| panic!("tiers.toml: unexpected table [{name}] (only [features.<name>] is allowed, SPEC-008 §8.1)"));
            current = Some(feat.to_owned());
            map.insert(
                feat.to_owned(),
                Entry {
                    tier: String::new(),
                    depends: Vec::new(),
                },
            );
            continue;
        }
        let name = current
            .as_deref()
            .expect("tiers.toml: key outside any [features.*] table");
        let (key, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("tiers.toml: malformed line `{line}`"));
        let key = key.trim();
        let value = value.trim();
        match key {
            "tier" => map.get_mut(name).unwrap().tier = value.to_owned(),
            "depends" => {
                let inner = value
                    .strip_prefix('[')
                    .and_then(|v| v.strip_suffix(']'))
                    .unwrap_or_else(|| {
                        panic!("tiers.toml: `depends` must be a string array, got `{value}`")
                    });
                let deps: Vec<String> = inner
                    .split(',')
                    .map(|d| unquote(d.trim()).to_owned())
                    .filter(|d| !d.is_empty())
                    .collect();
                map.get_mut(name).unwrap().depends = deps;
            }
            other => {
                panic!("tiers.toml: unknown key `{other}` in feature `{name}` (only tier, depends)")
            }
        }
    }
    map
}

/// Parse Cargo.toml [features] table: feature name -> optional member list
/// (None = empty array, Some(list) = raw member strings).
fn parse_cargo_features(cargo_toml: &std::path::Path) -> BTreeMap<String, Option<Vec<String>>> {
    let raw = std::fs::read_to_string(cargo_toml).expect("Cargo.toml");
    let mut features: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    let mut in_features = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_features = trimmed == "[features]";
            continue;
        }
        if !in_features || trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let key = key.trim().to_owned();
            let value = value.trim();
            let members = if let Some(rest) = value.strip_prefix('[') {
                let inner = rest.trim_end_matches(']').trim_end_matches(']').trim();
                if inner.is_empty() {
                    None
                } else {
                    Some(
                        inner
                            .split(',')
                            .map(|m| m.trim().to_owned())
                            .filter(|m| !m.is_empty())
                            .collect(),
                    )
                }
            } else {
                None
            };
            features.insert(key, members);
        }
    }
    features
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').trim_matches('\'').to_owned()
}
