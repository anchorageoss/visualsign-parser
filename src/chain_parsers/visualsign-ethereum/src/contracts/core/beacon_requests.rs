//! Visualizer for the Pectra beacon request predeploys: EIP-7002 (execution
//! layer triggered withdrawals and exits) and EIP-7251 (consolidations).
//!
//! Their calldata is not ABI encoded: there is no selector, only a fixed
//! layout of validator pubkeys and an amount. Dispatch is by destination
//! address alone. Both contracts are deployed from a presigned keyless
//! transaction, so the address pins the code on every chain that has them.

use alloy_primitives::{Address, U256, address, utils::format_units};
use visualsign::SignablePayloadField;
use visualsign::field_builders::{
    create_amount_field, create_number_field, create_preview_layout, create_text_field,
};

/// EIP-7002 withdrawal request predeploy.
pub const WITHDRAWAL_REQUEST_PREDEPLOY: Address =
    address!("00000961Ef480Eb55e80D19ad83579A64c007002");
/// EIP-7251 consolidation request predeploy.
pub const CONSOLIDATION_REQUEST_PREDEPLOY: Address =
    address!("0000BBdDc7CE488642fb579F8B00f3a590007251");

const PUBKEY_LEN: usize = 48;
const WITHDRAWAL_REQUEST_LEN: usize = PUBKEY_LEN + 8;
const CONSOLIDATION_REQUEST_LEN: usize = PUBKEY_LEN * 2;

/// Decodes a call to either predeploy. Returns `None` for any other
/// destination or for calldata that does not have the exact request length,
/// so the caller keeps its raw fallback.
pub fn visualize(to: Address, input: &[u8]) -> Option<SignablePayloadField> {
    if to == WITHDRAWAL_REQUEST_PREDEPLOY && input.len() == WITHDRAWAL_REQUEST_LEN {
        visualize_withdrawal(input)
    } else if to == CONSOLIDATION_REQUEST_PREDEPLOY && input.len() == CONSOLIDATION_REQUEST_LEN {
        visualize_consolidation(input)
    } else {
        None
    }
}

fn pubkey_hex(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn gwei_to_eth(gwei: u64) -> Option<String> {
    let eth = format_units(U256::from(gwei), 9).ok()?;
    Some(if eth.contains('.') {
        eth.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        eth
    })
}

fn visualize_withdrawal(input: &[u8]) -> Option<SignablePayloadField> {
    let (pubkey, amount) = input.split_at(PUBKEY_LEN);
    let pubkey = pubkey_hex(pubkey);
    let gwei = u64::from_be_bytes(amount.try_into().ok()?);

    let mut fields = vec![
        create_text_field("Contract", "EIP-7002 Withdrawal Request Predeploy").ok()?,
        create_text_field("Validator Pubkey", &pubkey).ok()?,
    ];
    let (title, subtitle) = if gwei == 0 {
        fields.push(create_text_field("Request", "Full exit").ok()?);
        (
            "Validator Full Exit",
            format!("Full exit of validator {pubkey}"),
        )
    } else {
        let eth = gwei_to_eth(gwei)?;
        fields.push(create_text_field("Request", "Partial withdrawal").ok()?);
        fields.push(create_amount_field("Amount", &eth, "ETH").ok()?);
        fields.push(create_number_field("Amount (gwei)", &gwei.to_string(), "gwei").ok()?);
        (
            "Validator Partial Withdrawal",
            format!("Withdraw {eth} ETH ({gwei} gwei) from validator {pubkey}"),
        )
    };
    Some(create_preview_layout(title, subtitle, fields).signable_payload_field)
}

fn visualize_consolidation(input: &[u8]) -> Option<SignablePayloadField> {
    let (source, target) = input.split_at(PUBKEY_LEN);
    let contract =
        create_text_field("Contract", "EIP-7251 Consolidation Request Predeploy").ok()?;
    let source = pubkey_hex(source);
    let target = pubkey_hex(target);

    let field = if source == target {
        create_preview_layout(
            "Switch to Compounding Credentials",
            format!("Switch validator {source} to compounding (0x02) withdrawal credentials"),
            vec![
                contract,
                create_text_field("Validator Pubkey", &source).ok()?,
                create_text_field(
                    "Request",
                    "Switch to compounding (0x02) credentials, no balance moves",
                )
                .ok()?,
            ],
        )
    } else {
        create_preview_layout(
            "Validator Consolidation",
            format!("Move the entire balance of validator {source} to validator {target}"),
            vec![
                contract,
                create_text_field("Source Validator Pubkey", &source).ok()?,
                create_text_field("Target Validator Pubkey", &target).ok()?,
                create_text_field(
                    "Request",
                    "Consolidation: the source validator exits and its entire balance moves to the target",
                )
                .ok()?,
            ],
        )
    };
    Some(field.signable_payload_field)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const PUBKEY_A: &str = "81562d85df2e44e275afd8c89800cc9a9a89361dd3f5fe9d67c8f08a30b50345b8438ec83912d7857ac2e0bd8ae78fe1";
    const PUBKEY_B: &str = "a99a76ed7796f7be22d5b7e85deeb7c5677e88e511e0b337618f8c4eb61349b4bf2d153f649f7b53359fe8b94a38e44c";

    fn labeled(field: &SignablePayloadField) -> (String, String, Vec<(String, String)>) {
        let SignablePayloadField::PreviewLayout { preview_layout, .. } = field else {
            panic!("expected PreviewLayout, got {field:?}");
        };
        let fields = preview_layout
            .expanded
            .as_ref()
            .unwrap()
            .fields
            .iter()
            .map(|f| {
                let f = &f.signable_payload_field;
                let value = match f {
                    SignablePayloadField::TextV2 { text_v2, .. } => text_v2.text.clone(),
                    SignablePayloadField::AmountV2 { amount_v2, .. } => format!(
                        "{} {}",
                        amount_v2.amount,
                        amount_v2.abbreviation.clone().unwrap_or_default()
                    ),
                    SignablePayloadField::Number { number, .. } => number.number.clone(),
                    other => panic!("unexpected field {other:?}"),
                };
                (f.label().clone(), value)
            })
            .collect();
        (
            preview_layout.title.as_ref().unwrap().text.clone(),
            preview_layout.subtitle.as_ref().unwrap().text.clone(),
            fields,
        )
    }

    fn get<'a>(fields: &'a [(String, String)], label: &str) -> &'a str {
        &fields.iter().find(|(l, _)| l == label).unwrap().1
    }

    #[test]
    fn hoodi_partial_withdrawal() {
        let calldata = hex::decode(format!("{PUBKEY_A}00000000005749ff")).unwrap();
        let field = visualize(WITHDRAWAL_REQUEST_PREDEPLOY, &calldata).unwrap();
        let (title, subtitle, fields) = labeled(&field);
        assert_eq!(title, "Validator Partial Withdrawal");
        assert_eq!(
            subtitle,
            format!("Withdraw 0.005720575 ETH (5720575 gwei) from validator 0x{PUBKEY_A}")
        );
        assert_eq!(get(&fields, "Validator Pubkey"), format!("0x{PUBKEY_A}"));
        assert_eq!(get(&fields, "Request"), "Partial withdrawal");
        assert_eq!(get(&fields, "Amount"), "0.005720575 ETH");
        assert_eq!(get(&fields, "Amount (gwei)"), "5720575");
    }

    #[test]
    fn whole_eth_amount_has_no_trailing_zeros() {
        let calldata = hex::decode(format!("{PUBKEY_A}{:016x}", 32_000_000_000u64)).unwrap();
        let (_, _, fields) = labeled(&visualize(WITHDRAWAL_REQUEST_PREDEPLOY, &calldata).unwrap());
        assert_eq!(get(&fields, "Amount"), "32 ETH");
    }

    #[test]
    fn zero_amount_is_full_exit() {
        let calldata = hex::decode(format!("{PUBKEY_A}0000000000000000")).unwrap();
        let field = visualize(WITHDRAWAL_REQUEST_PREDEPLOY, &calldata).unwrap();
        let (title, subtitle, fields) = labeled(&field);
        assert_eq!(title, "Validator Full Exit");
        assert_eq!(subtitle, format!("Full exit of validator 0x{PUBKEY_A}"));
        assert_eq!(get(&fields, "Request"), "Full exit");
        assert!(fields.iter().all(|(l, _)| !l.starts_with("Amount")));
        assert!(!serde_json::to_string(&field).unwrap().contains("0 ETH"));
    }

    #[test]
    fn consolidation_between_validators() {
        let calldata = hex::decode(format!("{PUBKEY_A}{PUBKEY_B}")).unwrap();
        let (title, _, fields) =
            labeled(&visualize(CONSOLIDATION_REQUEST_PREDEPLOY, &calldata).unwrap());
        assert_eq!(title, "Validator Consolidation");
        assert_eq!(
            get(&fields, "Source Validator Pubkey"),
            format!("0x{PUBKEY_A}")
        );
        assert_eq!(
            get(&fields, "Target Validator Pubkey"),
            format!("0x{PUBKEY_B}")
        );
    }

    #[test]
    fn consolidation_to_self_is_switch_to_compounding() {
        let calldata = hex::decode(format!("{PUBKEY_A}{PUBKEY_A}")).unwrap();
        let (title, _, fields) =
            labeled(&visualize(CONSOLIDATION_REQUEST_PREDEPLOY, &calldata).unwrap());
        assert_eq!(title, "Switch to Compounding Credentials");
        assert_eq!(get(&fields, "Validator Pubkey"), format!("0x{PUBKEY_A}"));
        assert!(fields.iter().all(|(l, _)| !l.contains("Target")));
    }

    #[test]
    fn wrong_length_or_wrong_address_is_not_decoded() {
        let withdrawal = hex::decode(format!("{PUBKEY_A}00000000005749ff")).unwrap();
        let consolidation = hex::decode(format!("{PUBKEY_A}{PUBKEY_B}")).unwrap();
        for (to, input) in [
            (WITHDRAWAL_REQUEST_PREDEPLOY, &withdrawal[..55]),
            (WITHDRAWAL_REQUEST_PREDEPLOY, &consolidation[..]),
            (WITHDRAWAL_REQUEST_PREDEPLOY, &[][..]),
            (CONSOLIDATION_REQUEST_PREDEPLOY, &withdrawal[..]),
            (CONSOLIDATION_REQUEST_PREDEPLOY, &consolidation[..95]),
            (Address::repeat_byte(0x11), &withdrawal[..]),
            (Address::repeat_byte(0x11), &consolidation[..]),
        ] {
            assert!(visualize(to, input).is_none(), "{to} {}", input.len());
        }
    }
}
