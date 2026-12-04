//! `hyperliquid-drift`: compares the Hyperliquid parser's pinned schema with what a
//! hyperliquid-python-sdk release signs.
//!
//! The parser (`visualsign-hyperliquid`) is fail-closed and pinned to one SDK release
//! (see its `sdk_pin` module). Hyperliquid payloads carry no protocol version, so this
//! tool is how we notice that a newer SDK signs something different. It reads the
//! release's `signing.py` and `exchange.py` (see [`upstream`]) and reports:
//!
//! - user-signed `primaryType`s added or removed upstream;
//! - changed EIP-712 field lists (name, type or order) of pinned primaryTypes;
//! - changed request `type` values of pinned user-signed actions;
//! - L1 action `type`s added or removed upstream;
//! - a changed `Agent` or `EIP712Domain` struct;
//! - `*_TYPES` lists no signer uses directly.

pub mod upstream;

use std::collections::BTreeSet;
use std::fmt::Write as _;

use visualsign_hyperliquid::{input, l1, sdk_pin, user_signed};

pub use upstream::{Fields, Upstream, scan};

/// The parser's pins, as plain data.
#[derive(Debug, Clone)]
pub struct Pins {
    pub sdk_version: String,
    pub sdk_commit: String,
    pub sdk_repo: String,
    /// Pinned user-signed specs: `(primaryType, request type, fields)`.
    pub user_signed: Vec<(String, String, Fields)>,
    /// The primaryTypes the pinned SDK signs.
    pub sdk_primary_types: BTreeSet<String>,
    /// The L1 action types the pinned SDK builds.
    pub sdk_l1_types: BTreeSet<String>,
    /// The L1 types the parser accepts.
    pub accepted_l1_types: BTreeSet<String>,
    pub agent: Fields,
    pub domain: Fields,
}

fn owned(fields: &[(&str, &str)]) -> Fields {
    fields
        .iter()
        .map(|(n, t)| (n.to_string(), t.to_string()))
        .collect()
}

fn strings<'a>(items: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    items.into_iter().map(str::to_string).collect()
}

impl Pins {
    /// The pins compiled into `visualsign-hyperliquid`.
    pub fn from_crate() -> Self {
        let specs = user_signed::SPECS;
        let accepted_primary = strings(specs.iter().map(|s| s.primary_type));
        let not_in_sdk = strings(sdk_pin::PRIMARY_TYPES_NOT_IN_SDK.iter().copied());
        let sdk_primary_types = accepted_primary
            .difference(&not_in_sdk)
            .cloned()
            .chain(strings(sdk_pin::SDK_PRIMARY_TYPES_REFUSED.iter().copied()))
            .collect();
        let accepted_l1_types = strings(l1::ALLOWED_TYPES.iter().copied());
        let l1_not_in_sdk = strings(sdk_pin::L1_TYPES_NOT_IN_SDK.iter().copied());
        let sdk_l1_types = accepted_l1_types
            .difference(&l1_not_in_sdk)
            .cloned()
            .chain(strings(sdk_pin::SDK_L1_TYPES_REFUSED.iter().copied()))
            .collect();
        Self {
            sdk_version: sdk_pin::SDK_VERSION.to_string(),
            sdk_commit: sdk_pin::SDK_COMMIT.to_string(),
            sdk_repo: sdk_pin::SDK_REPO.to_string(),
            user_signed: specs
                .iter()
                .map(|s| {
                    (
                        s.primary_type.to_string(),
                        s.action_type.to_string(),
                        owned(s.fields),
                    )
                })
                .collect(),
            sdk_primary_types,
            sdk_l1_types,
            accepted_l1_types,
            agent: owned(input::AGENT_FIELDS),
            domain: owned(input::EIP712_DOMAIN_FIELDS),
        }
    }
}

/// One changed list: what the parser pins and what upstream signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed<T> {
    pub what: String,
    pub pinned: T,
    pub upstream: T,
}

/// Everything that differs between upstream and the pins.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drift {
    pub new_primary_types: BTreeSet<String>,
    pub removed_primary_types: BTreeSet<String>,
    pub changed_fields: Vec<Changed<Fields>>,
    pub changed_request_types: Vec<Changed<String>>,
    pub new_l1_types: BTreeSet<String>,
    pub removed_l1_types: BTreeSet<String>,
    pub changed_structs: Vec<Changed<Fields>>,
    pub unused_lists: BTreeSet<String>,
}

impl Drift {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Compare what upstream signs with the pins.
pub fn compare(pins: &Pins, up: &Upstream) -> Drift {
    let upstream_primary: BTreeSet<String> = up.primary_types.keys().cloned().collect();
    let mut drift = Drift {
        new_primary_types: upstream_primary
            .difference(&pins.sdk_primary_types)
            .cloned()
            .collect(),
        removed_primary_types: pins
            .sdk_primary_types
            .difference(&upstream_primary)
            .cloned()
            .collect(),
        new_l1_types: up
            .l1_types
            .difference(&pins.sdk_l1_types)
            .cloned()
            .collect(),
        removed_l1_types: pins
            .sdk_l1_types
            .difference(&up.l1_types)
            .cloned()
            .collect(),
        unused_lists: up.unused_lists.clone(),
        ..Drift::default()
    };
    for (primary, request_type, fields) in &pins.user_signed {
        if let Some(upstream) = up.primary_types.get(primary)
            && upstream != fields
        {
            drift.changed_fields.push(Changed {
                what: primary.clone(),
                pinned: fields.clone(),
                upstream: upstream.clone(),
            });
        }
        for (t, p) in &up.user_signed_types {
            if p == primary && t != request_type {
                drift.changed_request_types.push(Changed {
                    what: primary.clone(),
                    pinned: request_type.clone(),
                    upstream: t.clone(),
                });
            }
        }
    }
    for (name, pinned, upstream) in [
        ("Agent", &pins.agent, &up.agent),
        ("EIP712Domain", &pins.domain, &up.domain),
    ] {
        if pinned != upstream {
            drift.changed_structs.push(Changed {
                what: name.to_string(),
                pinned: pinned.clone(),
                upstream: upstream.clone(),
            });
        }
    }
    drift
}

fn fields_inline(fields: &Fields) -> String {
    fields
        .iter()
        .map(|(n, t)| format!("`{n}: {t}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fields_table(out: &mut String, c: &Changed<Fields>) {
    let _ = writeln!(out, "#### `{}`\n", c.what);
    let _ = writeln!(out, "| # | pinned | upstream |\n|---|---|---|");
    for i in 0..c.pinned.len().max(c.upstream.len()) {
        let cell = |f: &Fields| {
            f.get(i)
                .map_or_else(|| "-".to_string(), |(n, t)| format!("`{n}: {t}`"))
        };
        let (p, u) = (cell(&c.pinned), cell(&c.upstream));
        let mark = if p == u { "" } else { " **changed**" };
        let _ = writeln!(out, "| {i} | {p} | {u}{mark} |");
    }
    out.push('\n');
}

fn list(out: &mut String, heading: &str, items: &BTreeSet<String>, note: impl Fn(&str) -> String) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(out, "{heading}\n");
    for item in items {
        let _ = writeln!(out, "- `{item}`{}", note(item));
    }
    out.push('\n');
}

/// The markdown report. `upstream_label` names the release compared (for example its tag).
pub fn report(pins: &Pins, up: &Upstream, drift: &Drift, upstream_label: &str) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Hyperliquid SDK drift check\n");
    let _ = writeln!(
        out,
        "Compared `{}` **{upstream_label}** (upstream) with the parser's pin **{}** (commit `{}`).\n",
        pins.sdk_repo, pins.sdk_version, pins.sdk_commit
    );
    if drift.is_empty() {
        let _ = writeln!(
            out,
            "**No drift.** Upstream signs the same schema the parser pins.\n"
        );
    } else {
        let _ = writeln!(
            out,
            "**Drift detected.** The parser is fail-closed, so new or changed actions are refused, \
             not misrendered. Decide for each item below whether to support it, refuse it on \
             purpose (`sdk_pin.rs`), or update the pinned fields; then regenerate the golden \
             vectors with the new SDK and move the pin.\n"
        );
    }

    list(
        &mut out,
        "### New user-signed primaryTypes upstream",
        &drift.new_primary_types,
        |p| {
            up.primary_types
                .get(p)
                .map(|f| format!(": {}", fields_inline(f)))
                .unwrap_or_default()
        },
    );
    list(
        &mut out,
        "### User-signed primaryTypes no longer signed upstream",
        &drift.removed_primary_types,
        |p| {
            if pins.user_signed.iter().any(|(pp, _, _)| pp == p) {
                " (the parser still accepts it)".into()
            } else {
                String::new()
            }
        },
    );
    if !drift.changed_fields.is_empty() {
        let _ = writeln!(out, "### Changed EIP-712 field lists\n");
        for c in &drift.changed_fields {
            fields_table(&mut out, c);
        }
    }
    if !drift.changed_request_types.is_empty() {
        let _ = writeln!(out, "### Changed user-signed request `type` values\n");
        for c in &drift.changed_request_types {
            let _ = writeln!(
                out,
                "- `{}`: pinned `{}`, upstream `{}`",
                c.what, c.pinned, c.upstream
            );
        }
        out.push('\n');
    }
    list(
        &mut out,
        "### New L1 action types upstream",
        &drift.new_l1_types,
        |_| String::new(),
    );
    list(
        &mut out,
        "### L1 action types no longer built upstream",
        &drift.removed_l1_types,
        |t| {
            if pins.accepted_l1_types.contains(t) {
                " (the parser still accepts it)".into()
            } else {
                String::new()
            }
        },
    );
    if !drift.changed_structs.is_empty() {
        let _ = writeln!(out, "### Changed `Agent` / `EIP712Domain` structs\n");
        for c in &drift.changed_structs {
            fields_table(&mut out, c);
        }
    }
    list(
        &mut out,
        "### Sign-type lists no signer uses directly",
        &drift.unused_lists,
        |_| " (check how upstream uses it)".into(),
    );

    let _ = writeln!(out, "<details><summary>What was compared</summary>\n");
    let _ = writeln!(
        out,
        "- {} `*_TYPES` lists and {} user-signed primaryTypes in `hyperliquid/utils/signing.py`",
        up.sign_type_lists.len(),
        up.primary_types.len()
    );
    let _ = writeln!(
        out,
        "- {} L1 action types and {} user-signed request types built in `hyperliquid/exchange.py`",
        up.l1_types.len(),
        up.user_signed_types.len()
    );
    let _ = writeln!(
        out,
        "- the `Agent` and `EIP712Domain` structs\n\nNot compared: the shape of L1 actions \
         (their msgpack fields), domain names and chain ids, and actions the SDK has no builder \
         for. Those are covered by the golden vectors when the pin moves.\n\n</details>"
    );
    out
}
