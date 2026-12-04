//! Where the pinned schema came from, and how it deliberately differs from the SDK.
//!
//! Hyperliquid payloads carry no protocol version, so the parser pins its schema to one
//! release of the official hyperliquid-python-sdk: the user-signed EIP-712 field lists
//! ([`crate::user_signed::SPECS`]), the L1 action allowlist ([`crate::l1::ALLOWED_TYPES`])
//! and the `Agent` / `EIP712Domain` structs ([`crate::input::AGENT_FIELDS`],
//! [`crate::input::EIP712_DOMAIN_FIELDS`]).
//!
//! The parser is not a copy of the SDK: it refuses some actions the SDK can build, and
//! accepts a few the SDK has no builder for. Those differences are listed here so that
//! `src/tools/hyperliquid-drift` (run weekly by `.github/workflows/hyperliquid-sdk-drift.yml`)
//! can tell what the pinned SDK emits from the parser's pins alone, and report anything a
//! newer SDK release adds, removes or changes.
//!
//! To move the pin: regenerate `tests/vectors/vectors.json` with the new SDK, update the
//! specs and allowlist (or the lists below, for actions that stay refused), then update
//! [`SDK_VERSION`] and [`SDK_COMMIT`].

/// The hyperliquid-python-sdk release the pins are taken from (PyPI version and git tag).
pub const SDK_VERSION: &str = "0.24.0";

/// The upstream repository.
pub const SDK_REPO: &str = "hyperliquid-dex/hyperliquid-python-sdk";

/// The commit the `0.24.0` tag points to.
pub const SDK_COMMIT: &str = "2fdb18f9517675ea03695a0962bd19eece9c83f0";

/// L1 action `type` values the pinned SDK builds and the parser refuses on purpose.
pub const SDK_L1_TYPES_REFUSED: &[&str] = &[
    "setReferrer",
    "createSubAccount",
    "subAccountSpotTransfer",
    "CSignerAction",
    "CValidatorAction",
    "evmUserModify",
    "agentEnableDexAbstraction",
    "agentSetAbstraction",
    "gossipPriorityBid",
];

/// L1 action `type` values the parser accepts that the pinned SDK has no builder for.
/// Their shapes come from the official exchange-endpoint and HIP-4 docs.
pub const L1_TYPES_NOT_IN_SDK: &[&str] = &[
    "modify",
    "twapOrder",
    "twapCancel",
    "outcomeDeploy",
    "activateOutcomeDeployer",
];

/// User-signed `primaryType`s the pinned SDK signs and the parser refuses on purpose.
pub const SDK_PRIMARY_TYPES_REFUSED: &[&str] = &[
    "HyperliquidTransaction:SendMultiSig",
    "HyperliquidTransaction:UserDexAbstraction",
    "HyperliquidTransaction:UserSetAbstraction",
    "HyperliquidTransaction:ConvertToMultiSigUser",
];

/// User-signed `primaryType`s the parser accepts that the pinned SDK never signs.
/// `Hyperliquid:AcceptTerms` is signed by the Hyperliquid web app.
pub const PRIMARY_TYPES_NOT_IN_SDK: &[&str] = &["Hyperliquid:AcceptTerms"];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::l1::ALLOWED_TYPES;
    use crate::user_signed::SPECS;

    fn set<'a>(items: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
        items.into_iter().collect()
    }

    #[test]
    fn refused_lists_are_not_accepted() {
        let allowed = set(ALLOWED_TYPES.iter().copied());
        let specs = set(SPECS.iter().map(|s| s.primary_type));
        for t in SDK_L1_TYPES_REFUSED {
            assert!(!allowed.contains(t), "{t} is both allowed and refused");
        }
        for t in SDK_PRIMARY_TYPES_REFUSED {
            assert!(!specs.contains(t), "{t} is both pinned and refused");
        }
    }

    #[test]
    fn not_in_sdk_lists_are_accepted() {
        let allowed = set(ALLOWED_TYPES.iter().copied());
        let specs = set(SPECS.iter().map(|s| s.primary_type));
        for t in L1_TYPES_NOT_IN_SDK {
            assert!(allowed.contains(t), "{t} is not in ALLOWED_TYPES");
        }
        for t in PRIMARY_TYPES_NOT_IN_SDK {
            assert!(specs.contains(t), "{t} is not in SPECS");
        }
    }

    #[test]
    fn lists_have_no_duplicates() {
        for list in [
            SDK_L1_TYPES_REFUSED,
            L1_TYPES_NOT_IN_SDK,
            SDK_PRIMARY_TYPES_REFUSED,
            PRIMARY_TYPES_NOT_IN_SDK,
            ALLOWED_TYPES,
        ] {
            assert_eq!(set(list.iter().copied()).len(), list.len(), "{list:?}");
        }
    }

    #[test]
    fn commit_is_a_full_sha() {
        assert_eq!(SDK_COMMIT.len(), 40);
        assert!(SDK_COMMIT.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
