//! User-signed actions: plain EIP-712 with readable fields.
//!
//! Each allowlisted `primaryType` pins its EIP-712 field list exactly (names, types and
//! order, from hyperliquid-python-sdk 0.24.0 `utils/signing.py`). The message may also
//! carry the request's `type` and `signatureChainId`, which the SDK leaves in the dict
//! it signs; they are not part of the EIP-712 struct, so they must agree with the
//! signed data and are not displayed. Any other key is refused.
//!
//! Some addresses are signed as EIP-712 `string` (for example `destination` in
//! Withdraw); their declared type stays `string`, as the SDK signs it, and the value is
//! additionally checked to be an address (see [`crate::address`]).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::address::HexAddress;

/// One allowlisted user-signed action.
pub struct UserSignedSpec {
    /// Short name used in labels and errors.
    pub name: &'static str,
    /// The exact EIP-712 `primaryType`.
    pub primary_type: &'static str,
    /// Value of the request's `type` key for this action.
    pub action_type: &'static str,
    /// The pinned EIP-712 fields, in order.
    pub fields: &'static [(&'static str, &'static str)],
    /// `string` fields whose value must be an address.
    pub address_strings: &'static [&'static str],
    /// `string` fields whose value must be an address or empty.
    pub optional_address_strings: &'static [&'static str],
}

pub const SPECS: &[UserSignedSpec] = &[
    UserSignedSpec {
        name: "ApproveAgent",
        primary_type: "HyperliquidTransaction:ApproveAgent",
        action_type: "approveAgent",
        fields: &[
            ("hyperliquidChain", "string"),
            ("agentAddress", "address"),
            ("agentName", "string"),
            ("nonce", "uint64"),
        ],
        address_strings: &[],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "TokenDelegate",
        primary_type: "HyperliquidTransaction:TokenDelegate",
        action_type: "tokenDelegate",
        fields: &[
            ("hyperliquidChain", "string"),
            ("validator", "address"),
            ("wei", "uint64"),
            ("isUndelegate", "bool"),
            ("nonce", "uint64"),
        ],
        address_strings: &[],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "Withdraw",
        primary_type: "HyperliquidTransaction:Withdraw",
        action_type: "withdraw3",
        fields: &[
            ("hyperliquidChain", "string"),
            ("destination", "string"),
            ("amount", "string"),
            ("time", "uint64"),
        ],
        address_strings: &["destination"],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "UsdSend",
        primary_type: "HyperliquidTransaction:UsdSend",
        action_type: "usdSend",
        fields: &[
            ("hyperliquidChain", "string"),
            ("destination", "string"),
            ("amount", "string"),
            ("time", "uint64"),
        ],
        address_strings: &["destination"],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "SpotSend",
        primary_type: "HyperliquidTransaction:SpotSend",
        action_type: "spotSend",
        fields: &[
            ("hyperliquidChain", "string"),
            ("destination", "string"),
            ("token", "string"),
            ("amount", "string"),
            ("time", "uint64"),
        ],
        address_strings: &["destination"],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "SendAsset",
        primary_type: "HyperliquidTransaction:SendAsset",
        action_type: "sendAsset",
        fields: &[
            ("hyperliquidChain", "string"),
            ("destination", "string"),
            ("sourceDex", "string"),
            ("destinationDex", "string"),
            ("token", "string"),
            ("amount", "string"),
            ("fromSubAccount", "string"),
            ("nonce", "uint64"),
        ],
        address_strings: &["destination"],
        optional_address_strings: &["fromSubAccount"],
    },
    UserSignedSpec {
        name: "ApproveBuilderFee",
        primary_type: "HyperliquidTransaction:ApproveBuilderFee",
        action_type: "approveBuilderFee",
        fields: &[
            ("hyperliquidChain", "string"),
            ("maxFeeRate", "string"),
            ("builder", "address"),
            ("nonce", "uint64"),
        ],
        address_strings: &[],
        optional_address_strings: &[],
    },
    UserSignedSpec {
        name: "UsdClassTransfer",
        primary_type: "HyperliquidTransaction:UsdClassTransfer",
        action_type: "usdClassTransfer",
        fields: &[
            ("hyperliquidChain", "string"),
            ("amount", "string"),
            ("toPerp", "bool"),
            ("nonce", "uint64"),
        ],
        address_strings: &[],
        optional_address_strings: &[],
    },
    // Signed once when the Hyperliquid app first connects a wallet. It moves no funds.
    // Unlike the others, its primaryType has no `HyperliquidTransaction:` prefix.
    UserSignedSpec {
        name: "AcceptTerms",
        primary_type: "Hyperliquid:AcceptTerms",
        action_type: "acceptTerms",
        fields: &[("hyperliquidChain", "string"), ("time", "uint64")],
        address_strings: &[],
        optional_address_strings: &[],
    },
];

/// A typed message value, checked against its EIP-712 type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldValue {
    Str(String),
    /// An EIP-712 `address`, or a `string` the spec requires to hold an address.
    Address(HexAddress),
    U64(u64),
    Bool(bool),
}

pub fn spec_for(primary_type: &str) -> Option<&'static UserSignedSpec> {
    SPECS.iter().find(|s| s.primary_type == primary_type)
}

/// Check the message against the pinned field list and return the field values in order.
pub fn check_message(
    spec: &UserSignedSpec,
    chain_id: u64,
    message: &BTreeMap<String, Value>,
) -> Result<Vec<(&'static str, FieldValue)>, String> {
    for key in message.keys() {
        let known = spec.fields.iter().any(|(name, _)| name == key)
            || key == "type"
            || key == "signatureChainId";
        if !known {
            return Err(format!("unexpected field '{key}' in {} message", spec.name));
        }
    }
    if let Some(t) = message.get("type")
        && t.as_str() != Some(spec.action_type)
    {
        return Err(format!(
            "message type {t} does not match primaryType {} (expected \"{}\")",
            spec.name, spec.action_type
        ));
    }
    if let Some(sig_chain) = message.get("signatureChainId") {
        let parsed = sig_chain
            .as_str()
            .and_then(|s| s.strip_prefix("0x"))
            .and_then(|h| u64::from_str_radix(h, 16).ok());
        if parsed != Some(chain_id) {
            return Err(format!(
                "signatureChainId {sig_chain} does not match domain chainId {chain_id}"
            ));
        }
    }

    let mut out = Vec::with_capacity(spec.fields.len());
    for (name, ty) in spec.fields {
        let value = message
            .get(*name)
            .ok_or_else(|| format!("missing field '{name}' in {} message", spec.name))?;
        let typed = match *ty {
            "string" => value.as_str().map(|s| Ok(FieldValue::Str(s.to_string()))),
            "address" => value.as_str().map(|s| {
                HexAddress::parse(s)
                    .map(FieldValue::Address)
                    .map_err(|e| format!("field '{name}' is not a valid address: {e}"))
            }),
            "uint64" => value.as_u64().map(|n| Ok(FieldValue::U64(n))),
            "bool" => value.as_bool().map(|b| Ok(FieldValue::Bool(b))),
            _ => None,
        }
        .ok_or_else(|| format!("field '{name}' is not a valid {ty}: {value}"))??;
        let typed = match typed {
            FieldValue::Str(s) if spec.address_strings.contains(name) => {
                FieldValue::Address(address_string(spec, name, &s)?)
            }
            FieldValue::Str(s) if spec.optional_address_strings.contains(name) && !s.is_empty() => {
                FieldValue::Address(address_string(spec, name, &s)?)
            }
            other => other,
        };
        out.push((*name, typed));
    }
    Ok(out)
}

/// Check a `string` field that must hold an address; the string stays as signed.
fn address_string(spec: &UserSignedSpec, name: &str, value: &str) -> Result<HexAddress, String> {
    HexAddress::parse(value).map_err(|e| {
        format!(
            "field '{name}' in {} message is not an address: {e}",
            spec.name
        )
    })
}

/// Parse `valid_until <ms>` out of an agent name, as the Hyperliquid UI writes it.
///
/// Returns `Ok(None)` when the marker is absent, and an error when it is present but
/// not followed by a millisecond timestamp, so a garbled expiry is never shown as
/// "no expiry".
pub fn agent_valid_until(agent_name: &str) -> Result<Option<u64>, String> {
    const MARKER: &str = "valid_until ";
    let Some(idx) = agent_name.find(MARKER) else {
        return Ok(None);
    };
    let rest = &agent_name[idx + MARKER.len()..];
    let digits: &str = rest
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap_or("");
    // The marker must end the name: anything after the digits (including a second
    // marker) makes the expiry ambiguous.
    if digits.is_empty() || digits.len() != rest.len() {
        return Err(format!(
            "agentName has a malformed valid_until: '{agent_name}'"
        ));
    }
    digits
        .parse::<u64>()
        .map(Some)
        .map_err(|e| format!("agentName valid_until is not a u64: {e}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    }

    fn withdraw(destination: &str) -> BTreeMap<String, Value> {
        message(&[
            ("hyperliquidChain", json!("Mainnet")),
            ("destination", json!(destination)),
            ("amount", json!("1")),
            ("time", json!(1u64)),
        ])
    }

    const DEST: &str = "0x5e9ee1089755c3435139848e47e6635505d5a13a";

    #[test]
    fn string_destinations_are_checked_as_addresses() {
        // The declared EIP-712 type stays `string`, as the SDK signs it.
        for name in ["Withdraw", "UsdSend", "SpotSend", "SendAsset"] {
            let spec = SPECS.iter().find(|s| s.name == name).unwrap();
            assert!(spec.fields.contains(&("destination", "string")), "{name}");
            assert!(spec.address_strings.contains(&"destination"), "{name}");
        }
        let spec = spec_for("HyperliquidTransaction:Withdraw").unwrap();
        let fields = check_message(spec, 421_614, &withdraw(DEST)).unwrap();
        assert_eq!(
            fields[1],
            (
                "destination",
                FieldValue::Address(HexAddress::parse(DEST).unwrap())
            )
        );
    }

    #[test]
    fn malformed_destinations_are_refused() {
        let spec = spec_for("HyperliquidTransaction:Withdraw").unwrap();
        let bad = [
            "5e9ee1089755c3435139848e47e6635505d5a13a",
            "0x5e9ee1089755c3435139848e47e6635505d5a13",
            "0x5e9ee1089755c3435139848e47e6635505d5a13a00",
            "0x5e9ee1089755c3435139848e47e6635505d5a13z",
            " 0x5e9ee1089755c3435139848e47e6635505d5a13a",
            "0x5e9ee1089755c3435139848e47e6635505d5a13a ",
            "alice.hl",
            "",
        ];
        for d in bad {
            let err = check_message(spec, 421_614, &withdraw(d)).expect_err(d);
            assert!(err.contains("field 'destination'"), "{d:?}: {err}");
        }
    }

    #[test]
    fn from_sub_account_may_be_empty_or_an_address() {
        let spec = spec_for("HyperliquidTransaction:SendAsset").unwrap();
        let msg = |from: &str| {
            message(&[
                ("hyperliquidChain", json!("Mainnet")),
                ("destination", json!(DEST)),
                ("sourceDex", json!("")),
                ("destinationDex", json!("")),
                ("token", json!("USDC")),
                ("amount", json!("1")),
                ("fromSubAccount", json!(from)),
                ("nonce", json!(1u64)),
            ])
        };
        let empty = check_message(spec, 421_614, &msg("")).unwrap();
        assert_eq!(empty[6], ("fromSubAccount", FieldValue::Str(String::new())));
        let sub = check_message(spec, 421_614, &msg(DEST)).unwrap();
        assert!(matches!(sub[6], ("fromSubAccount", FieldValue::Address(_))));
        assert!(check_message(spec, 421_614, &msg("0x1234")).is_err());
    }

    #[test]
    fn valid_until_is_parsed() {
        assert_eq!(
            agent_valid_until("bot valid_until 1767225600000").unwrap(),
            Some(1_767_225_600_000)
        );
        assert_eq!(agent_valid_until("bot").unwrap(), None);
        assert_eq!(agent_valid_until("").unwrap(), None);
    }

    #[test]
    fn malformed_valid_until_is_refused() {
        assert!(agent_valid_until("bot valid_until ").is_err());
        assert!(agent_valid_until("bot valid_until 12x").is_err());
        assert!(agent_valid_until("valid_until 1 valid_until 2").is_err());
    }
}
