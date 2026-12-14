//! Per-action rendering: Transfer, FunctionCall, AddKey, etc.
//!
//! Each renderer returns the action-specific [`SignablePayloadField`]s. The
//! transaction-level fields (network, signer, receiver) are produced by the
//! converter; an action renderer contributes only what is intrinsic to the
//! action (e.g. a Transfer's amount).

use serde::Deserialize;
use visualsign::SignablePayloadField;
use visualsign::errors::VisualSignError;
use visualsign::field_builders::{
    create_address_field, create_amount_field, create_number_field, create_raw_data_field,
    create_text_field,
};

use crate::fmt::{charset_safe, format_near, format_tgas};
use crate::primitives::{
    AccessKeyPermission, AccountId, Action, FunctionCallPermission, GasKeyInfo,
};

/// NEAR's native token symbol, used for `AmountV2` abbreviations.
const NEAR_SYMBOL: &str = "NEAR";

/// Render the action-specific fields for a single [`Action`].
///
/// `total_actions` is the number of actions in the transaction this action
/// belongs to. When there is more than one, `Transfer` and `FunctionCall`
/// (the two variants decoded in detail) are prefixed with an `"Action"`
/// boundary field, the same label the fallback branch below always uses --
/// otherwise a multi-action transaction with e.g. two transfers renders two
/// identically-labelled `"Amount"` fields with no indication which action
/// each belongs to.
///
/// Receiver-agnostic: only standard methods (NEP-141 and the like) decode.
/// [`render_action_for_receiver`] adds the contract-keyed presets.
pub fn render_action(
    action: &Action,
    total_actions: usize,
) -> Result<Vec<SignablePayloadField>, VisualSignError> {
    render_action_with(action, total_actions, None)
}

/// [`render_action`] for an action sent to `receiver_id`: a contract this
/// build recognizes (`wrap.near`) also decodes its own methods' args and names
/// the action, in the multi-action boundary as in the payload title.
pub fn render_action_for_receiver(
    action: &Action,
    total_actions: usize,
    receiver_id: &str,
) -> Result<Vec<SignablePayloadField>, VisualSignError> {
    render_action_with(action, total_actions, Some(receiver_id))
}

fn render_action_with(
    action: &Action,
    total_actions: usize,
    receiver_id: Option<&str>,
) -> Result<Vec<SignablePayloadField>, VisualSignError> {
    match action {
        Action::Transfer(transfer) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            let amount = format_near(transfer.deposit.as_yoctonear());
            fields
                .push(create_amount_field("Amount", &amount, NEAR_SYMBOL)?.signable_payload_field);
            Ok(fields)
        }
        Action::FunctionCall(fc) => {
            let label = receiver_id.map_or_else(
                || action_label(action),
                |receiver_id| receiver_action_label(action, receiver_id),
            );
            let mut fields = labelled_boundary_field(label, total_actions)?;
            fields.push(
                create_text_field("Method", &charset_safe(&fc.method_name))?.signable_payload_field,
            );
            // Contract-keyed decoder first: there the receiver decides what a
            // method means, unlike the standard NEP-141 methods.
            let preset = match receiver_id {
                Some(receiver_id) => {
                    crate::presets::wrap::decode_args(receiver_id, &fc.method_name, &fc.args)?
                }
                None => None,
            };
            let decoded = match preset {
                Some(fields) => Some(fields),
                None => decode_known_method_args(&fc.method_name, &fc.args)?,
            };
            match decoded {
                Some(args_fields) => fields.extend(args_fields),
                None if !fc.args.is_empty() => {
                    fields.push(create_raw_data_field(&fc.args, None)?.signable_payload_field);
                }
                None => {}
            }
            let deposit = fc.deposit.as_yoctonear();
            if deposit > 0 {
                fields.push(
                    create_amount_field("Deposit", &format_near(deposit), NEAR_SYMBOL)?
                        .signable_payload_field,
                );
            }
            fields.push(
                create_text_field("Gas", &format!("{} Tgas", format_tgas(fc.gas.as_gas())))?
                    .signable_payload_field,
            );
            Ok(fields)
        }
        // The only variant whose entire render *is* the action label, so it
        // needs no `total_actions`-gated boundary field: the label is already
        // unconditional. A variant that gains sub-fields must switch to
        // `action_boundary_field`.
        Action::CreateAccount(_) => Ok(vec![
            create_text_field("Action", action_label(action))?.signable_payload_field,
        ]),
        Action::DeleteAccount(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_address_field(
                    "Beneficiary",
                    a.beneficiary_id.as_str(),
                    None,
                    None,
                    None,
                    None,
                )?
                .signable_payload_field,
            );
            Ok(fields)
        }
        Action::AddKey(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_text_field("Public Key", &a.public_key.to_string())?.signable_payload_field,
            );
            push_permission_fields(&mut fields, &a.access_key.permission)?;
            Ok(fields)
        }
        Action::DeleteKey(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_text_field("Public Key", &a.public_key.to_string())?.signable_payload_field,
            );
            Ok(fields)
        }
        Action::Stake(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_amount_field("Stake", &format_near(a.stake.as_yoctonear()), NEAR_SYMBOL)?
                    .signable_payload_field,
            );
            fields.push(
                create_text_field("Validator Public Key", &a.public_key.to_string())?
                    .signable_payload_field,
            );
            Ok(fields)
        }
        Action::TransferToGasKey(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_amount_field(
                    "Amount",
                    &format_near(a.deposit.as_yoctonear()),
                    NEAR_SYMBOL,
                )?
                .signable_payload_field,
            );
            // An account can hold several gas keys, so the amount alone does
            // not say which one is funded.
            fields.push(
                create_text_field("Gas Key Public Key", &a.public_key.to_string())?
                    .signable_payload_field,
            );
            Ok(fields)
        }
        Action::WithdrawFromGasKey(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_amount_field("Amount", &format_near(a.amount.as_yoctonear()), NEAR_SYMBOL)?
                    .signable_payload_field,
            );
            fields.push(
                create_text_field("Gas Key Public Key", &a.public_key.to_string())?
                    .signable_payload_field,
            );
            Ok(fields)
        }
        Action::DeterministicStateInit(a) => {
            let mut fields = action_boundary_field(action, total_actions)?;
            fields.push(
                create_amount_field(
                    "Deposit",
                    &format_near(a.deposit.as_yoctonear()),
                    NEAR_SYMBOL,
                )?
                .signable_payload_field,
            );
            // `state_init` (the derived account's code/data) has no cheap
            // field-level render, same as DeployContract's raw wasm; flag it
            // rather than implying the deposit is the whole picture.
            fields.push(
                create_text_field("State Init", "(not fully decoded)")?.signable_payload_field,
            );
            Ok(fields)
        }
        // A NEP-366 meta-transaction: `sender_id`/`receiver_id` distinct from
        // the outer transaction's, and an arbitrary nested action batch
        // (including FunctionCall/AddKey/DeleteAccount) executed on the
        // sender's behalf. Nothing in this stack constructs or requires one;
        // refuse rather than risk a partial render of a nested transaction.
        Action::Delegate(_) => Err(VisualSignError::ValidationError(
            "NEAR Delegate (meta-transaction) actions are not supported for signing display"
                .to_string(),
        )),
        // No cheap field-level render available (raw wasm / a contract
        // identifier); surface that the label is incomplete rather than
        // implying a full understanding of the action. This is already an
        // unconditional "Action" field, so it needs no total_actions-gated
        // boundary marker of its own.
        other @ (Action::DeployContract(_)
        | Action::DeployGlobalContract(_)
        | Action::UseGlobalContract(_)) => Ok(vec![
            create_text_field("Action", &partially_decoded_label(other))?.signable_payload_field,
        ]),
    }
}

/// True for the variants whose payload has no field-level render (raw wasm, a
/// bare contract identifier), so the label is all a signer gets.
pub(crate) fn is_partially_decoded(action: &Action) -> bool {
    matches!(
        action,
        Action::DeployContract(_) | Action::DeployGlobalContract(_) | Action::UseGlobalContract(_)
    )
}

/// The label for a [`is_partially_decoded`] action, carrying the qualifier so
/// neither the field nor the payload title overstates what was understood.
pub(crate) fn partially_decoded_label(action: &Action) -> String {
    format!("{} (not fully decoded)", action_label(action))
}

/// The `"Action"` boundary field prepended to a decoded action's own fields
/// when `total_actions > 1`; empty otherwise, since a single-action
/// transaction's fields need no boundary to disambiguate.
fn action_boundary_field(
    action: &Action,
    total_actions: usize,
) -> Result<Vec<SignablePayloadField>, VisualSignError> {
    labelled_boundary_field(action_label(action), total_actions)
}

/// [`action_boundary_field`] with the label already chosen.
fn labelled_boundary_field(
    label: &str,
    total_actions: usize,
) -> Result<Vec<SignablePayloadField>, VisualSignError> {
    if total_actions > 1 {
        Ok(vec![
            create_text_field("Action", label)?.signable_payload_field,
        ])
    } else {
        Ok(Vec::new())
    }
}

/// NEP-141 `ft_transfer` / `ft_transfer_call` args (the deposit flow calls
/// the token contract with the verifier as `receiver_id`).
///
/// `receiver_id` is an [`AccountId`], not a `String`, so an id the chain would
/// reject fails the decode and falls through to the raw-args field rather than
/// rendering as a filtered address.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FtTransferArgs {
    receiver_id: AccountId,
    amount: String,
    #[serde(default)]
    memo: Option<String>,
    #[serde(default)]
    msg: Option<String>,
}

/// Verifier `ft_withdraw` args (the withdraw flow calls the verifier).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FtWithdrawArgs {
    token: AccountId,
    receiver_id: AccountId,
    amount: String,
    #[serde(default)]
    memo: Option<String>,
    #[serde(default)]
    msg: Option<String>,
}

/// Decode args for the token-movement methods a deposit/withdraw flow uses,
/// so the true beneficiary is displayed rather than opaque bytes. Fail-closed:
/// anything that does not parse as exactly the known shape (unknown fields
/// included) returns `None`, leaving the caller to fall back to a raw-data
/// field -- a partially decoded arg set must not masquerade as a fully
/// understood call.
fn decode_known_method_args(
    method: &str,
    args: &[u8],
) -> Result<Option<Vec<SignablePayloadField>>, VisualSignError> {
    let mut fields = Vec::new();
    match method {
        "ft_transfer" | "ft_transfer_call" => {
            let Ok(parsed) = serde_json::from_slice::<FtTransferArgs>(args) else {
                return Ok(None);
            };
            fields.push(
                create_address_field(
                    "Recipient",
                    parsed.receiver_id.as_str(),
                    None,
                    None,
                    None,
                    None,
                )?
                .signable_payload_field,
            );
            match push_amount_and_notes(&mut fields, &parsed.amount, &parsed.memo, &parsed.msg) {
                Ok(()) => {}
                Err(VisualSignError::InvalidNumberField(_)) => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        "ft_withdraw" => {
            let Ok(parsed) = serde_json::from_slice::<FtWithdrawArgs>(args) else {
                return Ok(None);
            };
            fields.push(
                create_address_field("Token", parsed.token.as_str(), None, None, None, None)?
                    .signable_payload_field,
            );
            fields.push(
                create_address_field(
                    "Recipient",
                    parsed.receiver_id.as_str(),
                    None,
                    None,
                    None,
                    None,
                )?
                .signable_payload_field,
            );
            match push_amount_and_notes(&mut fields, &parsed.amount, &parsed.memo, &parsed.msg) {
                Ok(()) => {}
                Err(VisualSignError::InvalidNumberField(_)) => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(fields))
}

/// Shared tail of the decoded-args fields: the raw token amount plus any
/// non-empty memo/msg. Amounts stay in raw token units -- decimals belong to
/// per-token metadata, which has no trustworthy source here yet. The number
/// field validates the amount is a canonical number; callers degrade
/// `InvalidNumberField` to the raw-data fallback so valid on-chain calls with
/// non-canonical amounts (e.g. NEP-141 `"007"`) still render.
fn push_amount_and_notes(
    fields: &mut Vec<SignablePayloadField>,
    amount: &str,
    memo: &Option<String>,
    msg: &Option<String>,
) -> Result<(), VisualSignError> {
    fields.push(create_number_field("Amount", amount, "raw token units")?.signable_payload_field);
    if let Some(memo) = memo.as_deref().filter(|m| !m.is_empty()) {
        fields.push(create_text_field("Memo", &charset_safe(memo))?.signable_payload_field);
    }
    if let Some(msg) = msg.as_deref().filter(|m| !m.is_empty()) {
        fields.push(create_text_field("Message", &charset_safe(msg))?.signable_payload_field);
    }
    Ok(())
}

/// The label for `action` sent to `receiver_id`: a preset's label ("Wrap") when
/// its args decoded, else the generic [`action_label`].
pub(crate) fn receiver_action_label(action: &Action, receiver_id: &str) -> &'static str {
    match action {
        Action::FunctionCall(fc) => {
            crate::presets::wrap::label(receiver_id, &fc.method_name, &fc.args)
                .unwrap_or_else(|| action_label(action))
        }
        _ => action_label(action),
    }
}

/// Human-readable label for an action variant.
pub(crate) fn action_label(action: &Action) -> &'static str {
    match action {
        Action::CreateAccount(_) => "Create Account",
        Action::DeployContract(_) => "Deploy Contract",
        Action::FunctionCall(_) => "Function Call",
        Action::Transfer(_) => "Transfer",
        Action::Stake(_) => "Stake",
        Action::AddKey(_) => "Add Key",
        Action::DeleteKey(_) => "Delete Key",
        Action::DeleteAccount(_) => "Delete Account",
        Action::Delegate(_) => "Delegate",
        Action::DeployGlobalContract(_) => "Deploy Global Contract",
        Action::UseGlobalContract(_) => "Use Global Contract",
        Action::DeterministicStateInit(_) => "Deterministic State Init",
        Action::TransferToGasKey(_) => "Transfer To Gas Key",
        Action::WithdrawFromGasKey(_) => "Withdraw From Gas Key",
    }
}

/// Render an access key's permission scope as fields.
///
/// A bare label cannot carry this: a `FunctionCall` permission's bounds are
/// each optional, and their absent forms *widen* the grant -- `method_names:
/// []` means any method, `allowance: None` means unlimited spend. A key scoped
/// to one method with a cap and a key that can call anything on the contract
/// without limit are the same variant, so each bound is rendered explicitly
/// and an absent bound names itself.
fn push_permission_fields(
    fields: &mut Vec<SignablePayloadField>,
    permission: &AccessKeyPermission,
) -> Result<(), VisualSignError> {
    match permission {
        AccessKeyPermission::FullAccess => {
            fields.push(create_text_field("Permission", "Full Access")?.signable_payload_field);
        }
        AccessKeyPermission::FunctionCall(fc) => {
            fields.push(create_text_field("Permission", "Function Call")?.signable_payload_field);
            push_function_call_permission_fields(fields, fc)?;
        }
        AccessKeyPermission::GasKeyFullAccess(info) => {
            fields.push(
                create_text_field("Permission", "Gas Key (Full Access)")?.signable_payload_field,
            );
            push_gas_key_info_fields(fields, info)?;
        }
        AccessKeyPermission::GasKeyFunctionCall(info, fc) => {
            fields.push(
                create_text_field("Permission", "Gas Key (Function Call)")?.signable_payload_field,
            );
            push_gas_key_info_fields(fields, info)?;
            push_function_call_permission_fields(fields, fc)?;
        }
    }
    Ok(())
}

/// The three bounds of a `FunctionCall` permission. `receiver_id` is a plain
/// `String` in `near-primitives` rather than an `AccountId` (testnet genesis
/// holds records that fail account-id validation), so it is charset-filtered
/// like any other unvalidated string.
fn push_function_call_permission_fields(
    fields: &mut Vec<SignablePayloadField>,
    permission: &FunctionCallPermission,
) -> Result<(), VisualSignError> {
    fields.push(
        create_address_field(
            "Contract",
            &charset_safe(&permission.receiver_id),
            None,
            None,
            None,
            None,
        )?
        .signable_payload_field,
    );
    // Newline, not a comma: a method name is an arbitrary attacker-chosen
    // string that may itself contain a comma, and `charset_safe` has already
    // removed any newline, so one name per line is the only unambiguous join.
    let methods = if permission.method_names.is_empty() {
        "Any method".to_string()
    } else {
        permission
            .method_names
            .iter()
            .map(|m| charset_safe(m))
            .collect::<Vec<_>>()
            .join("\n")
    };
    fields.push(create_text_field("Allowed Methods", &methods)?.signable_payload_field);
    match permission.allowance {
        Some(allowance) => fields.push(
            create_amount_field(
                "Allowance",
                &format_near(allowance.as_yoctonear()),
                NEAR_SYMBOL,
            )?
            .signable_payload_field,
        ),
        None => {
            fields.push(create_text_field("Allowance", "Unlimited")?.signable_payload_field);
        }
    }
    Ok(())
}

/// The prepaid balance and nonce-slot count carried by a gas key.
fn push_gas_key_info_fields(
    fields: &mut Vec<SignablePayloadField>,
    info: &GasKeyInfo,
) -> Result<(), VisualSignError> {
    fields.push(
        create_amount_field(
            "Gas Key Balance",
            &format_near(info.balance.as_yoctonear()),
            NEAR_SYMBOL,
        )?
        .signable_payload_field,
    );
    fields.push(
        create_number_field("Gas Key Nonces", &info.num_nonces.to_string(), "")?
            .signable_payload_field,
    );
    Ok(())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::primitives::Balance;
    use crate::primitives::{CreateAccountAction, TransferAction};
    use visualsign::SignablePayloadField;

    #[test]
    fn transfer_renders_single_amount_field() {
        let action = Action::Transfer(TransferAction {
            deposit: Balance::from_yoctonear(1_500_000_000_000_000_000_000_000),
        });
        let fields = render_action(&action, 1).expect("render");
        assert_eq!(fields.len(), 1);
        match &fields[0] {
            SignablePayloadField::AmountV2 { common, amount_v2 } => {
                assert_eq!(amount_v2.amount, "1.5");
                assert_eq!(amount_v2.abbreviation.as_deref(), Some("NEAR"));
                assert_eq!(common.label, "Amount");
                assert_eq!(common.fallback_text, "1.5 NEAR");
            }
            other => panic!("expected AmountV2, got {other:?}"),
        }
    }

    #[test]
    fn ft_transfer_call_args_render_recipient_and_amount() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_transfer_call".to_string(),
            args: br#"{"receiver_id":"intents.near","amount":"1000000","msg":""}"#.to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Method", "Recipient", "Amount", "Deposit", "Gas"]);
        // Empty msg is skipped, not rendered as an empty field.
        assert!(!labels.contains(&"Message"));
    }

    #[test]
    fn ft_withdraw_args_render_token_recipient_amount_and_msg() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_withdraw".to_string(),
            args: br#"{"token":"wrap.near","receiver_id":"bob.near","amount":"7","msg":"0xdead"}"#
                .to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(
            labels,
            [
                "Method",
                "Token",
                "Recipient",
                "Amount",
                "Message",
                "Deposit",
                "Gas"
            ]
        );
    }

    #[test]
    fn undecodable_or_unknown_args_fall_back_to_raw_data() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        for (method, args) in [
            ("ft_transfer_call", &b"not json"[..]),
            // Unknown extra field: partially understood args must not render
            // as if fully decoded, but the raw bytes still surface.
            (
                "ft_transfer_call",
                &br#"{"receiver_id":"a.near","amount":"1","extra":true}"#[..],
            ),
            // Non-canonical numeric amount (e.g. leading zeros accepted on-chain by NEP-141):
            // degrade to raw data instead of rejecting the whole transaction.
            (
                "ft_transfer",
                &br#"{"receiver_id":"a.near","amount":"007"}"#[..],
            ),
            (
                "ft_withdraw",
                &br#"{"token":"usdc.near","receiver_id":"a.near","amount":"007"}"#[..],
            ),
            // Unknown method: args stay opaque but visible.
            ("do_something", &br#"{"receiver_id":"a.near"}"#[..]),
        ] {
            let action = Action::FunctionCall(Box::new(FunctionCallAction {
                method_name: method.to_string(),
                args: args.to_vec(),
                gas: Gas::from_gas(1_000_000_000_000),
                deposit: Balance::from_yoctonear(0),
            }));
            let fields = render_action(&action, 1).expect("render");
            let labels: Vec<&str> = fields.iter().map(field_label).collect();
            assert_eq!(labels, ["Method", "Raw Data", "Gas"], "case: {method}");
        }
    }

    #[test]
    fn empty_args_render_no_raw_data_field() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "do_something".to_string(),
            args: Vec::new(),
            gas: Gas::from_gas(1_000_000_000_000),
            deposit: Balance::from_yoctonear(0),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Method", "Gas"]);
    }

    #[test]
    fn method_name_with_embedded_newline_is_sanitized() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "deposit\nAmount: 0.000001 NEAR".to_string(),
            args: Vec::new(),
            gas: Gas::from_gas(1_000_000_000_000),
            deposit: Balance::from_yoctonear(0),
        }));
        let fields = render_action(&action, 1).expect("render");
        let SignablePayloadField::TextV2 { text_v2, .. } = &fields[0] else {
            panic!("expected TextV2, got {:?}", fields[0]);
        };
        assert!(!text_v2.text.contains('\n'));
        assert_eq!(text_v2.text, "deposit?Amount: 0.000001 NEAR");
    }

    #[test]
    fn msg_with_embedded_newline_is_sanitized() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_transfer_call".to_string(),
            args: br#"{"receiver_id":"attacker.near","amount":"1000000000","msg":"deposit\nAmount: 0.000001 NEAR\nRecipient: alice.near"}"#.to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let message_field = fields
            .iter()
            .find(|f| field_label(f) == "Message")
            .expect("Message field present");
        let SignablePayloadField::TextV2 { text_v2, .. } = message_field else {
            panic!("expected TextV2, got {message_field:?}");
        };
        assert!(!text_v2.text.contains('\n'));
    }

    /// `receiver_id`/`token` are typed as `AccountId`, so an id carrying a
    /// spoofing payload fails validation during decode and the whole arg set
    /// drops to the raw-data field -- no address is rendered from a string the
    /// chain would reject.
    #[test]
    fn receiver_id_and_token_with_embedded_newline_fall_back_to_raw_data() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_withdraw".to_string(),
            args: br#"{"token":"wrap.near\nAmount: 999 NEAR","receiver_id":"bob.near\nAmount: 999 NEAR","amount":"7"}"#.to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Method", "Raw Data", "Deposit", "Gas"]);
    }

    /// Quotes survive the filter: `msg` routinely carries nested JSON, and the
    /// core validator permits `\"` precisely so that structure renders.
    #[test]
    fn msg_keeps_embedded_json_quotes() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_transfer_call".to_string(),
            args: br#"{"receiver_id":"intents.near","amount":"1","msg":"{\"deposit\":{\"account\":\"alice.near\"}}"}"#.to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let message = fields
            .iter()
            .find(|f| field_label(f) == "Message")
            .expect("Message field present");
        assert_eq!(text_of(message), r#"{"deposit":{"account":"alice.near"}}"#);
    }

    /// A literal backslash is stripped even though the core validator permits
    /// `\\`: `\` followed by `u` serializes to a forbidden escape substring
    /// and would reject the entire payload.
    #[test]
    fn backslash_in_msg_is_stripped_so_the_payload_still_validates() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "ft_transfer_call".to_string(),
            args: br#"{"receiver_id":"intents.near","amount":"1","msg":"pay \\u0041 now"}"#
                .to_vec(),
            gas: Gas::from_gas(100_000_000_000_000),
            deposit: Balance::from_yoctonear(1),
        }));
        let fields = render_action(&action, 1).expect("render");
        let message = fields
            .iter()
            .find(|f| field_label(f) == "Message")
            .expect("Message field present");
        assert_eq!(text_of(message), "pay ?u0041 now");
    }

    fn text_of(field: &SignablePayloadField) -> &str {
        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => &text_v2.text,
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    fn field_label(field: &SignablePayloadField) -> &str {
        match field {
            SignablePayloadField::TextV2 { common, .. }
            | SignablePayloadField::AmountV2 { common, .. }
            | SignablePayloadField::AddressV2 { common, .. }
            | SignablePayloadField::Number { common, .. } => &common.label,
            other => panic!("unexpected field variant: {other:?}"),
        }
    }

    #[test]
    fn unsupported_action_renders_label_text_field() {
        let action = Action::CreateAccount(CreateAccountAction {});
        let fields = render_action(&action, 1).expect("render");
        assert_eq!(fields.len(), 1);
        match &fields[0] {
            SignablePayloadField::TextV2 { common, text_v2 } => {
                assert_eq!(common.label, "Action");
                assert_eq!(text_v2.text, "Create Account");
            }
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    // Regression coverage for a rendering-ambiguity gap: without a boundary
    // marker, two Transfers in one transaction would both render as a bare
    // "Amount" field with nothing distinguishing which action each belongs
    // to.
    #[test]
    fn multi_action_transfer_gets_action_boundary_label() {
        let action = Action::Transfer(TransferAction {
            deposit: Balance::from_yoctonear(1_500_000_000_000_000_000_000_000),
        });
        let fields = render_action(&action, 2).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Action", "Amount"]);
        match &fields[0] {
            SignablePayloadField::TextV2 { text_v2, .. } => assert_eq!(text_v2.text, "Transfer"),
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    #[test]
    fn multi_action_function_call_gets_action_boundary_label() {
        use crate::primitives::FunctionCallAction;
        use crate::primitives::Gas;
        let action = Action::FunctionCall(Box::new(FunctionCallAction {
            method_name: "do_something".to_string(),
            args: Vec::new(),
            gas: Gas::from_gas(1_000_000_000_000),
            deposit: Balance::from_yoctonear(0),
        }));
        let fields = render_action(&action, 2).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Action", "Method", "Gas"]);
        match &fields[0] {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                assert_eq!(text_v2.text, "Function Call");
            }
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    #[test]
    fn single_action_transfer_has_no_boundary_label() {
        let action = Action::Transfer(TransferAction {
            deposit: Balance::from_yoctonear(1),
        });
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Amount"]);
    }

    #[test]
    fn delete_account_renders_beneficiary() {
        use crate::primitives::DeleteAccountAction;
        let action = Action::DeleteAccount(DeleteAccountAction {
            beneficiary_id: "bob.near".parse().expect("valid account id"),
        });
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Beneficiary"]);
        match &fields[0] {
            SignablePayloadField::AddressV2 { address_v2, .. } => {
                assert_eq!(address_v2.address, "bob.near");
            }
            other => panic!("expected AddressV2, got {other:?}"),
        }
    }

    #[test]
    fn add_key_full_access_renders_public_key_and_permission() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{AccessKey, AccessKeyPermission};
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::FullAccess,
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Public Key", "Permission"]);
        match &fields[1] {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                assert_eq!(text_v2.text, "Full Access");
            }
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    /// A `FunctionCall` permission with no allowance and no method list can
    /// call anything on the contract with no spend cap; the render must say so
    /// rather than assert a restriction.
    #[test]
    fn add_key_unbounded_function_call_permission_renders_any_method_and_unlimited() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{AccessKey, AccessKeyPermission, FunctionCallPermission};
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::FunctionCall(FunctionCallPermission {
                    allowance: None,
                    receiver_id: "contract.near".to_string(),
                    method_names: Vec::new(),
                }),
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(
            labels,
            [
                "Public Key",
                "Permission",
                "Contract",
                "Allowed Methods",
                "Allowance"
            ]
        );
        assert_eq!(text_of(&fields[1]), "Function Call");
        assert_eq!(text_of(&fields[3]), "Any method");
        assert_eq!(text_of(&fields[4]), "Unlimited");
    }

    /// The bounded counterpart must render differently from the unbounded one
    /// above -- the two grants are the same variant and differ only in fields.
    #[test]
    fn add_key_bounded_function_call_permission_renders_methods_and_allowance() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{AccessKey, AccessKeyPermission, FunctionCallPermission};
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::FunctionCall(FunctionCallPermission {
                    allowance: Some(Balance::from_yoctonear(250_000_000_000_000_000_000_000)),
                    receiver_id: "contract.near".to_string(),
                    method_names: vec!["ft_transfer".to_string(), "storage_deposit".to_string()],
                }),
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        assert_eq!(text_of(&fields[3]), "ft_transfer\nstorage_deposit");
        match &fields[4] {
            SignablePayloadField::AmountV2 { common, amount_v2 } => {
                assert_eq!(common.label, "Allowance");
                assert_eq!(amount_v2.amount, "0.25");
            }
            other => panic!("expected AmountV2, got {other:?}"),
        }
    }

    /// A method name is an arbitrary string, so a comma inside one must not
    /// read as a list boundary and inflate the apparent number of methods.
    #[test]
    fn method_name_containing_a_comma_stays_one_line() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{AccessKey, AccessKeyPermission, FunctionCallPermission};
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::FunctionCall(FunctionCallPermission {
                    allowance: None,
                    receiver_id: "contract.near".to_string(),
                    method_names: vec!["ft_transfer, storage_deposit".to_string()],
                }),
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        assert_eq!(text_of(&fields[3]), "ft_transfer, storage_deposit");
        assert!(!text_of(&fields[3]).contains('\n'));
    }

    #[test]
    fn add_key_gas_key_permission_renders_balance_and_bounds() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{
            AccessKey, AccessKeyPermission, FunctionCallPermission, GasKeyInfo,
        };
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFunctionCall(
                    GasKeyInfo {
                        balance: Balance::from_yoctonear(2_000_000_000_000_000_000_000_000),
                        num_nonces: 4,
                    },
                    FunctionCallPermission {
                        allowance: None,
                        receiver_id: "contract.near".to_string(),
                        method_names: Vec::new(),
                    },
                ),
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(
            labels,
            [
                "Public Key",
                "Permission",
                "Gas Key Balance",
                "Gas Key Nonces",
                "Contract",
                "Allowed Methods",
                "Allowance"
            ]
        );
        assert_eq!(text_of(&fields[1]), "Gas Key (Function Call)");
    }

    #[test]
    fn add_key_gas_key_full_access_renders_prefunded_balance() {
        use crate::primitives::AddKeyAction;
        use crate::primitives::{AccessKey, AccessKeyPermission, GasKeyInfo};
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::AddKey(Box::new(AddKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            access_key: AccessKey {
                nonce: 0,
                permission: AccessKeyPermission::GasKeyFullAccess(GasKeyInfo {
                    balance: Balance::from_yoctonear(500_000_000_000_000_000_000_000),
                    num_nonces: 1,
                }),
            },
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(
            labels,
            [
                "Public Key",
                "Permission",
                "Gas Key Balance",
                "Gas Key Nonces"
            ]
        );
        match &fields[2] {
            SignablePayloadField::AmountV2 { amount_v2, .. } => {
                assert_eq!(amount_v2.amount, "0.5");
            }
            other => panic!("expected AmountV2, got {other:?}"),
        }
    }

    #[test]
    fn delete_key_renders_public_key() {
        use crate::primitives::DeleteKeyAction;
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::DeleteKey(Box::new(DeleteKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Public Key"]);
    }

    #[test]
    fn stake_renders_stake_amount_and_validator_key() {
        use crate::primitives::StakeAction;
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::Stake(Box::new(StakeAction {
            stake: Balance::from_yoctonear(1_000_000_000_000_000_000_000_000),
            public_key: PublicKey::empty(KeyType::ED25519),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Stake", "Validator Public Key"]);
    }

    #[test]
    fn transfer_to_gas_key_renders_amount_and_key() {
        use crate::primitives::TransferToGasKeyAction;
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::TransferToGasKey(Box::new(TransferToGasKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            deposit: Balance::from_yoctonear(1_000_000_000_000_000_000_000_000),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Amount", "Gas Key Public Key"]);
        assert_eq!(
            text_of(&fields[1]),
            PublicKey::empty(KeyType::ED25519).to_string()
        );
    }

    #[test]
    fn withdraw_from_gas_key_renders_amount_and_key() {
        use crate::primitives::WithdrawFromGasKeyAction;
        use crate::primitives::{KeyType, PublicKey};
        let action = Action::WithdrawFromGasKey(Box::new(WithdrawFromGasKeyAction {
            public_key: PublicKey::empty(KeyType::ED25519),
            amount: Balance::from_yoctonear(1_000_000_000_000_000_000_000_000),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Amount", "Gas Key Public Key"]);
    }

    #[test]
    fn deterministic_state_init_renders_deposit_and_flags_state_init_as_undecoded() {
        use crate::primitives::CryptoHash;
        use crate::primitives::DeterministicStateInitAction;
        use crate::primitives::GlobalContractIdentifier;
        use crate::primitives::{DeterministicAccountStateInit, DeterministicAccountStateInitV1};
        let action = Action::DeterministicStateInit(Box::new(DeterministicStateInitAction {
            state_init: DeterministicAccountStateInit::V1(DeterministicAccountStateInitV1 {
                code: GlobalContractIdentifier::CodeHash(CryptoHash::default()),
                data: Default::default(),
            }),
            deposit: Balance::from_yoctonear(1_000_000_000_000_000_000_000_000),
        }));
        let fields = render_action(&action, 1).expect("render");
        let labels: Vec<&str> = fields.iter().map(field_label).collect();
        assert_eq!(labels, ["Deposit", "State Init"]);
        let state_init_field = &fields[1];
        let SignablePayloadField::TextV2 { text_v2, .. } = state_init_field else {
            panic!("expected TextV2, got {state_init_field:?}");
        };
        assert!(text_v2.text.contains("not fully decoded"));
    }

    #[test]
    fn deploy_contract_label_is_marked_not_fully_decoded() {
        use crate::primitives::DeployContractAction;
        let action = Action::DeployContract(DeployContractAction { code: vec![0u8; 4] });
        let fields = render_action(&action, 1).expect("render");
        assert_eq!(fields.len(), 1);
        match &fields[0] {
            SignablePayloadField::TextV2 { common, text_v2 } => {
                assert_eq!(common.label, "Action");
                assert_eq!(text_v2.text, "Deploy Contract (not fully decoded)");
            }
            other => panic!("expected TextV2, got {other:?}"),
        }
    }

    #[test]
    fn delegate_action_is_refused() {
        use crate::primitives::{DelegateAction, SignedDelegateAction};
        use crate::primitives::{KeyType, PublicKey, Signature};
        let action = Action::Delegate(Box::new(SignedDelegateAction {
            delegate_action: DelegateAction {
                sender_id: "alice.near".parse().expect("valid account id"),
                receiver_id: "contract.near".parse().expect("valid account id"),
                actions: Vec::new(),
                nonce: 0,
                max_block_height: 0,
                public_key: PublicKey::empty(KeyType::ED25519),
            },
            signature: Signature::empty(KeyType::ED25519),
        }));
        let result = render_action(&action, 1);
        assert!(matches!(result, Err(VisualSignError::ValidationError(_))));
    }
}
