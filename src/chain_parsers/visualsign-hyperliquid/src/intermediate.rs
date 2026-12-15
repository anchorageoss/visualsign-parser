//! Hyperliquid intermediate output: a Borsh-serialized, structured copy of the
//! verified action, attached to the conversion result alongside the
//! human-readable `SignablePayload` so a policy engine can check the action
//! itself and not its display text.
//!
//! [`HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION`] is the first field so a shape
//! change is a single, reviewable signal that forces mirrored decoders to update.
//!
//! Encoding rules:
//! - One envelope is one action, so there is one output and no command list.
//! - Every action the parser accepts has an output. L1 fields come from the same
//!   typed action whose msgpack re-encoding must equal the signed bytes, so they
//!   are complete and in wire order.
//! - `fields` holds one entry per scalar value. Its name is the dotted path from
//!   the action's root, with list positions as segments
//!   (`perpDeploy` → `setSubDeployers.subDeployers.0.user`). The action's `type`
//!   is in `action_type`, not in `fields`.
//! - Every list also has its own entry, before its elements, with `data_type`
//!   `list` and its length as the value, so an empty list is visible.
//! - Every value is the signed value, never a display string: strings and
//!   addresses as signed (case included), integers in base 10, booleans as
//!   `true` or `false`. A `null` has `data_type` `null` and an empty value.
//! - `data_type` is `string`, `address`, `uint64`, `int64`, `bool`, `null` or
//!   `list`. An action holding a map, a float or bytes is refused.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use borsh::{BorshDeserialize, BorshSerialize};

use crate::address::HexAddress;
use crate::flatten::flatten;
use crate::input::{L1Request, UserSignedRequest, hex_lower};
use crate::tx::HyperliquidTransaction;
use crate::user_signed::FieldValue;

/// Version of the `HyperliquidIntermediateOutput` Borsh schema. Bump on ANY
/// change to the shape below or to the encoding rules in the module docs.
pub const HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION: u16 = 1;

const L1_CHAIN_ID: u64 = 1337;

/// `kind` of an L1 action.
pub const KIND_L1: &str = "l1";
/// `kind` of a user-signed action.
pub const KIND_USER_SIGNED: &str = "userSigned";

/// Top-level Hyperliquid intermediate output.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct HyperliquidIntermediateOutput {
    /// Always [`HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION`]. First field so
    /// decoders can gate on it before reading the rest.
    pub schema_version: u16,
    /// [`KIND_L1`] or [`KIND_USER_SIGNED`].
    pub kind: String,
    /// L1: `Mainnet` or `Testnet`, from the signed `Agent.source`.
    /// User-signed: the signed `hyperliquidChain`.
    pub network: String,
    /// The EIP-712 domain `chainId` the action is signed under: always 1337
    /// for L1, the request's domain for a user-signed action.
    pub chain_id: u64,
    /// L1: the action's `type`. User-signed: the EIP-712 primary type without
    /// its `HyperliquidTransaction:` prefix.
    pub action_type: String,
    /// The one operation of a family that carries exactly one: the key under
    /// `perpDeploy`, `spotDeploy` and `activateOutcomeDeployer`, or under
    /// `outcomeDeploy.operation`. Empty for every other action.
    pub variant: String,
    /// The replay nonce: the envelope nonce bound into `connectionId` for an
    /// L1 action, the message's `nonce` or `time` field for a user-signed one.
    pub nonce: u64,
    /// L1 only: `0x`-prefixed lowercase hex, or empty when the action is not
    /// sent for a vault.
    pub vault_address: String,
    /// L1 only: base-10 milliseconds, or empty when the action does not expire.
    pub expires_after: String,
    pub fields: Vec<HyperliquidIntermediateField>,
}

/// One scalar value of the action.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct HyperliquidIntermediateField {
    pub name: String,
    pub data_type: String,
    pub value: String,
}

fn field(name: &str, data_type: &str, value: impl Into<String>) -> HyperliquidIntermediateField {
    HyperliquidIntermediateField {
        name: name.to_string(),
        data_type: data_type.to_string(),
        value: value.into(),
    }
}

fn string(name: &str, value: &str) -> HyperliquidIntermediateField {
    field(name, "string", value)
}

fn uint(name: &str, value: u64) -> HyperliquidIntermediateField {
    field(name, "uint64", value.to_string())
}

fn boolean(name: &str, value: bool) -> HyperliquidIntermediateField {
    field(name, "bool", if value { "true" } else { "false" })
}

fn address(name: &str, value: &HexAddress) -> HyperliquidIntermediateField {
    field(name, "address", value.as_str())
}

/// Build the intermediate output for a verified request.
///
/// # Errors
/// Returns a message naming the action when this module does not describe it.
pub fn build_intermediate_output(
    transaction: &HyperliquidTransaction,
) -> Result<HyperliquidIntermediateOutput, String> {
    match transaction {
        HyperliquidTransaction::L1(req) => l1_output(req),
        HyperliquidTransaction::UserSigned(req) => user_signed_output(req),
    }
}

fn l1_output(req: &L1Request) -> Result<HyperliquidIntermediateOutput, String> {
    let flat =
        flatten(req.action()).map_err(|e| unsupported(&format!("{}: {e}", req.action_type())))?;
    let variant = variant(req.action_type(), &flat.keys);
    let fields = flat
        .leaves
        .into_iter()
        .filter(|leaf| leaf.path != "type")
        .map(|leaf| field(&leaf.path, leaf.data_type, leaf.value))
        .collect();
    Ok(HyperliquidIntermediateOutput {
        schema_version: HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION,
        kind: KIND_L1.to_string(),
        network: if req.mainnet() { "Mainnet" } else { "Testnet" }.to_string(),
        chain_id: L1_CHAIN_ID,
        action_type: req.action_type().to_string(),
        variant,
        nonce: req.nonce(),
        vault_address: req
            .vault_address()
            .map(|v| format!("0x{}", hex_lower(v)))
            .unwrap_or_default(),
        expires_after: req
            .expires_after()
            .map(|v| v.to_string())
            .unwrap_or_default(),
        fields,
    })
}

fn variant(action_type: &str, keys: &[String]) -> String {
    let parent = match action_type {
        "perpDeploy" | "spotDeploy" | "activateOutcomeDeployer" => "",
        "outcomeDeploy" => "operation",
        _ => return String::new(),
    };
    keys.iter()
        .find_map(|key| match key.rsplit_once('.') {
            Some((p, name)) if p == parent => Some(name),
            None if parent.is_empty() && key != "type" => Some(key.as_str()),
            _ => None,
        })
        .unwrap_or_default()
        .to_string()
}

fn unsupported(what: &str) -> String {
    format!("intermediate output is not available for {what}")
}

fn user_signed_output(req: &UserSignedRequest) -> Result<HyperliquidIntermediateOutput, String> {
    let refuse = |why: &str| unsupported(&format!("{} {why}", req.spec_name()));
    let mut network = None;
    let mut nonce = None;
    let mut fields = Vec::with_capacity(req.fields().len());
    for (name, value) in req.fields() {
        match (*name, value) {
            ("hyperliquidChain", FieldValue::Str(chain)) => network = Some(chain.clone()),
            ("nonce" | "time", FieldValue::U64(v)) => {
                if nonce.is_some() {
                    return Err(refuse("with both nonce and time"));
                }
                nonce = Some(*v);
            }
            _ => {}
        }
        fields.push(match value {
            FieldValue::Str(v) => string(name, v),
            FieldValue::Address(v) => address(name, v),
            FieldValue::U64(v) => uint(name, *v),
            FieldValue::Bool(v) => boolean(name, *v),
        });
    }
    Ok(HyperliquidIntermediateOutput {
        schema_version: HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION,
        kind: KIND_USER_SIGNED.to_string(),
        network: network.ok_or_else(|| refuse("without hyperliquidChain"))?,
        chain_id: req.chain_id(),
        action_type: req.spec_name().to_string(),
        variant: String::new(),
        nonce: nonce.ok_or_else(|| refuse("without a nonce"))?,
        vault_address: String::new(),
        expires_after: String::new(),
        fields,
    })
}
