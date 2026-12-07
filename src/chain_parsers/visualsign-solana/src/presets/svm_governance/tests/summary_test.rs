// Transaction-level behaviour of the SVM Governance preset: when one vote names the whole
// payload (title, subtitle, hoisted rows), and the cases in which it must not.

use super::fixture_test::{FIXTURE_NAMES, fixture, load_fixture_title, set_leaf_wallet, set_split};
use super::*;
use crate::core::{SolanaTransactionWrapper, SolanaVisualSignConverter};
use crate::intermediate::{RegisteredSource, SolanaIntermediateOutput};
use crate::test_utils::{
    assert_no_summary, legacy_transaction_b64, payload_for, payload_from_b64, preview_titles,
    top_level_labels, top_level_value, v0_transaction_b64,
};
use solana_compute_budget_interface::ComputeBudgetInstruction;
use solana_message::AddressLookupTableAccount;
use solana_pubkey::Pubkey;
use visualsign::vsptrait::{Transaction as _, VisualSignConverter, VisualSignOptions};

const OVERRIDE_TITLE: &str = "Cast Vote on Solana Governance Proposal";

/// A wallet's vote: a durable-nonce advance, two compute-budget requests and the vote. The
/// first three are infrastructure, so the vote names the transaction.
#[test]
fn test_vote_override_with_nonce_and_compute_budget_gets_summary() {
    let vote = fixture("cast_vote_override_for");
    let payer = vote.accounts[0].pubkey;
    let nonce_account = Pubkey::new_unique();
    let advance_nonce =
        solana_system_interface::instruction::advance_nonce_account(&nonce_account, &payer);
    let compute_limit = ComputeBudgetInstruction::set_compute_unit_limit(500_000);
    let compute_price = ComputeBudgetInstruction::set_compute_unit_price(5_000_000);

    let payload = payload_for(&[advance_nonce, compute_limit, compute_price, vote], &payer);

    assert_eq!(payload.title, OVERRIDE_TITLE);
    assert_eq!(
        payload.subtitle.as_deref(),
        Some(SVM_GOVERNANCE_DISPLAY_NAME)
    );
    // (`starts_with`: the diagnostics feature appends lint rows after these.)
    let labels = top_level_labels(&payload);
    assert!(
        labels.starts_with(&[
            "Network",
            "From",
            "Program",
            "Proposal",
            "Choice",
            "For",
            "Against",
            "Abstain",
            "Validator vote account",
            "Stake account",
            "Voting stake",
            "Instruction",
            "Priority fee",
            "Max Fee (default)",
            "Instruction 1",
        ]),
        "unexpected top-level layout: {labels:?}"
    );
    assert_eq!(
        top_level_value(&payload, "From").unwrap(),
        payer.to_string()
    );
    assert_eq!(
        top_level_value(&payload, "Proposal").unwrap(),
        "AGHDQ6gjRFJPoyEcHuc4X7sbxJwyJfeKTb3UrGFzFNZD"
    );
    assert_eq!(top_level_value(&payload, "Choice").unwrap(), "For");
    assert_eq!(top_level_value(&payload, "For").unwrap(), "100%");
    assert_eq!(
        top_level_value(&payload, "Validator vote account").unwrap(),
        "9RXDftY5xyhtYyzk4z7U9ddvBF2Z8DMfXmV6P6du9dxS"
    );
    assert_eq!(
        top_level_value(&payload, "Stake account").unwrap(),
        "8zJis99sCF17S13YXpvvg3vEVN5A3sPQdp9B7s5rhJ9u"
    );
    assert_eq!(
        top_level_value(&payload, "Voting stake").unwrap(),
        "119.874734061"
    );
    assert_eq!(
        top_level_value(&payload, "Instruction").unwrap(),
        "cast_vote_override"
    );
    payload
        .validate_charset()
        .expect("payload must be ASCII-clean");
}

/// A validator's vote hoists the split and no stake rows.
#[test]
fn test_validator_vote_hoists_the_split() {
    let vote = fixture("cast_vote_split");
    let payer = vote.accounts[0].pubkey;

    let payload = payload_for(&[vote], &payer);

    assert_eq!(
        payload.title,
        "Cast Validator Vote on Solana Governance Proposal"
    );
    let labels = top_level_labels(&payload);
    assert!(
        labels.starts_with(&[
            "Network",
            "From",
            "Program",
            "Proposal",
            "Choice",
            "For",
            "Against",
            "Abstain",
            "Validator vote account",
            "Instruction",
            "Max Fee (default)",
            "Instruction 1",
        ]),
        "unexpected top-level layout: {labels:?}"
    );
    assert_eq!(top_level_value(&payload, "Choice").unwrap(), "Split");
    assert_eq!(top_level_value(&payload, "For").unwrap(), "0.23%");
    assert_eq!(top_level_value(&payload, "Against").unwrap(), "99.19%");
    assert_eq!(top_level_value(&payload, "Abstain").unwrap(), "0.58%");
    payload.validate_charset().unwrap();
}

/// Every vote signed by its fee payer proposes a summary with its own title; a renamed IDL
/// argument or account would surface here as a default title.
#[test]
fn test_each_vote_proposes_a_summary() {
    for name in FIXTURE_NAMES {
        let instruction = fixture(name);
        let payer = instruction.accounts[0].pubkey;
        let payload = payload_for(&[instruction], &payer);
        assert_eq!(payload.title, load_fixture_title(name), "{name}");
        assert_eq!(
            payload.subtitle.as_deref(),
            Some(SVM_GOVERNANCE_DISPLAY_NAME),
            "{name}"
        );
        assert!(
            top_level_value(&payload, "Choice").is_some(),
            "{name}: hoisted Choice row"
        );
        payload.validate_charset().unwrap();
    }
}

/// A vote drawn on another wallet's stake must not be hoisted: default title, and the
/// instruction keeps its semantic view with the badged row.
#[test]
fn test_stake_of_another_wallet_keeps_default_title() {
    let mut vote = fixture("cast_vote_override_for");
    let payer = vote.accounts[0].pubkey;
    set_leaf_wallet(&mut vote, &Pubkey::new_unique());

    let payload = payload_for(&[vote], &payer);

    assert_no_summary(&payload, "Solana Transaction");
    let titles = preview_titles(&payload);
    assert!(
        titles.iter().any(|t| t == OVERRIDE_TITLE),
        "instruction keeps its semantic view, got {titles:?}"
    );
}

#[test]
fn test_split_that_does_not_total_100_percent_keeps_default_title() {
    let mut vote = fixture("cast_vote_override_for");
    let payer = vote.accounts[0].pubkey;
    set_split(&mut vote, [10_000, 1, 0]);

    let payload = payload_for(&[vote], &payer);

    assert_no_summary(&payload, "Solana Transaction");
    assert_eq!(preview_titles(&payload)[0], OVERRIDE_TITLE);
}

/// A v0 vote whose validator vote account sits in a lookup table keeps its semantic view
/// with the badged row, but an unresolved account is never hoisted: default title.
#[test]
fn test_v0_vote_with_validator_in_lookup_table_keeps_default_title() {
    let vote = fixture("cast_vote_override_for");
    let payer = vote.accounts[0].pubkey;
    let table = AddressLookupTableAccount {
        key: Pubkey::new_unique(),
        addresses: vec![vote.accounts[3].pubkey], // `spl_vote_account`
    };

    let payload = payload_from_b64(&v0_transaction_b64(&[vote], &payer, &[table]));

    assert_no_summary(&payload, "Solana V0 Transaction");
    let titles = preview_titles(&payload);
    assert!(
        titles.iter().any(|t| t == OVERRIDE_TITLE),
        "instruction keeps its semantic view, got {titles:?}"
    );
}

/// A relayed transaction: the fee payer is not the voter. The hoisted From row would name
/// the relayer, so no summary is proposed.
#[test]
fn test_relayed_vote_keeps_default_title() {
    let vote = fixture("cast_vote_override_for");
    let relayer = Pubkey::new_unique();

    let payload = payload_for(&[vote], &relayer);

    assert_no_summary(&payload, "Solana Transaction");
    assert_eq!(preview_titles(&payload)[0], OVERRIDE_TITLE);
}

/// A vote with an account after the IDL's last one is not a vote the bundled IDL describes.
#[test]
fn test_vote_with_trailing_account_keeps_default_title() {
    let mut vote = fixture("cast_vote_override_for");
    let payer = vote.accounts[0].pubkey;
    let added = Pubkey::new_unique();
    vote.accounts
        .push(solana_instruction::AccountMeta::new_readonly(added, false));

    let payload = payload_for(&[vote], &payer);

    assert_no_summary(&payload, "Solana Transaction");
    let titles = preview_titles(&payload);
    assert!(
        titles
            .iter()
            .any(|t| t == "SVM Governance: cast_vote_override"),
        "instruction keeps the generic view, got {titles:?}"
    );
}

/// Two votes in one transaction are two actions.
#[test]
fn test_two_votes_keep_default_title() {
    let first = fixture("cast_vote_split");
    let second = fixture("modify_vote_split");
    let payer = first.accounts[0].pubkey;

    let payload = payload_for(&[first, second], &payer);

    assert_no_summary(&payload, "Solana Transaction");
}

/// The machine-readable intermediate output decodes the vote through the preset IDL and
/// agrees with the human view.
#[test]
fn test_intermediate_output_registers_the_program() {
    for (name, instruction_name) in [
        ("cast_vote_split", "cast_vote"),
        ("cast_vote_override_for", "cast_vote_override"),
    ] {
        let instruction = fixture(name);
        let payer = instruction.accounts[0].pubkey;
        let wrapper =
            SolanaTransactionWrapper::from_string(&legacy_transaction_b64(&[instruction], &payer))
                .unwrap();

        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(
                wrapper,
                VisualSignOptions {
                    include_intermediate_output: true,
                    decode_transfers: true,
                    ..VisualSignOptions::default()
                },
            )
            .unwrap();

        let bytes = result.intermediate_output.expect("intermediate output");
        let decoded: SolanaIntermediateOutput = borsh::from_slice(&bytes).unwrap();
        assert_eq!(decoded.instructions.len(), 1, "{name}");
        let ix = &decoded.instructions[0];
        assert_eq!(ix.program_key, SVM_GOVERNANCE_PROGRAM_ID, "{name}");
        assert_eq!(ix.registered_source, RegisteredSource::Preset, "{name}");
        let parsed = ix.parsed_instruction_data.as_ref().expect("IDL decode");
        assert_eq!(parsed.instruction_name, instruction_name, "{name}");
        assert!(
            parsed.named_accounts.contains_key("proposal"),
            "{name}: named accounts {:?}",
            parsed.named_accounts
        );
        assert_eq!(result.payload.title, load_fixture_title(name), "{name}");
    }
}
