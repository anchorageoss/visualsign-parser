// Fixture-based tests for the SVM Governance preset, one mainnet fixture per vote
// instruction (see TESTING.md).

use super::*;
use crate::test_utils::{
    InstructionTestContext, assert_fixture, condensed_field, condensed_value, find_value,
    instruction_from_fixture, load_fixture, title_of, visualize, visualize_context,
};
use solana_instruction::{AccountMeta, Instruction};
use solana_pubkey::Pubkey;
use std::str::FromStr;
use visualsign::encodings::unescape_display_text;
use visualsign::{SignablePayloadField, SignablePayloadFieldPreviewLayout};

const FIXTURES: &str = "svm_governance";

pub(super) const FIXTURE_NAMES: [&str; 4] = [
    "cast_vote_split",
    "modify_vote_split",
    "cast_vote_override_for",
    "modify_vote_override_abstain",
];

pub(super) fn fixture(name: &str) -> Instruction {
    instruction_from_fixture(&load_fixture(FIXTURES, name))
}

pub(super) fn load_fixture_title(name: &str) -> String {
    load_fixture(FIXTURES, name)
        .expected_title
        .unwrap_or_else(|| panic!("{name}: fixture has no expected_title"))
}

fn render(instruction: &Instruction) -> SignablePayloadFieldPreviewLayout {
    visualize(&SvmGovernanceVisualizer, instruction)
}

/// Overwrites the three basis-point arguments, which follow the 8-byte discriminator.
pub(super) fn set_split(instruction: &mut Instruction, split: [u64; 3]) {
    for (i, basis_points) in split.iter().enumerate() {
        let start = 8 + 8 * i;
        instruction.data[start..start + 8].copy_from_slice(&basis_points.to_le_bytes());
    }
}

/// The stake leaf ends the data: voting wallet (32), stake account (32), active stake (8).
pub(super) fn set_leaf_wallet(instruction: &mut Instruction, wallet: &Pubkey) {
    let start = instruction.data.len() - 72;
    instruction.data[start..start + 32].copy_from_slice(wallet.as_ref());
}

/// An instruction the profile does not list: discriminator, then `args`, over fresh accounts.
fn idl_instruction(name: &str, args: &[u8]) -> Instruction {
    let idl = SVM_GOVERNANCE.idl().unwrap();
    let idl_instruction = idl.instructions.iter().find(|i| i.name == name).unwrap();
    let mut data = idl_instruction.discriminator.clone().unwrap();
    data.extend_from_slice(args);
    Instruction {
        program_id: Pubkey::from_str(SVM_GOVERNANCE_PROGRAM_ID).unwrap(),
        accounts: idl_instruction
            .accounts
            .iter()
            .map(|_| AccountMeta::new_readonly(Pubkey::new_unique(), false))
            .collect(),
        data,
    }
}

/// (address, name, badge) of a condensed `address_v2` row.
fn address_row(
    layout: &SignablePayloadFieldPreviewLayout,
    label: &str,
) -> (String, String, Option<String>) {
    let SignablePayloadField::AddressV2 { address_v2, .. } = condensed_field(layout, label) else {
        panic!("{label} must be an address_v2");
    };
    (
        address_v2.address.clone(),
        address_v2.name.clone(),
        address_v2.badge_text.clone(),
    )
}

fn condensed_labels(layout: &SignablePayloadFieldPreviewLayout) -> Vec<&str> {
    let condensed = layout.condensed.as_ref().expect("condensed view");
    condensed
        .fields
        .iter()
        .map(|f| f.signable_payload_field.label().as_str())
        .collect()
}

fn assert_generic_view(layout: &SignablePayloadFieldPreviewLayout, instruction_name: &str) {
    assert_eq!(
        title_of(layout),
        format!("{SVM_GOVERNANCE_DISPLAY_NAME}: {instruction_name}")
    );
    for label in ["Choice", "Proposal", "Stake account"] {
        assert!(
            condensed_value(layout, label).is_none(),
            "{instruction_name}: unexpected {label} row"
        );
    }
}

#[test]
fn test_every_vote_fixture() {
    for name in FIXTURE_NAMES {
        assert_fixture(&SvmGovernanceVisualizer, FIXTURES, name);
    }
}

/// A staker's vote names the program, the proposal, the choice with its breakdown, the
/// validator whose vote it overrides, and the signer's own stake account with its stake.
#[test]
fn test_vote_override_condensed_view_is_typed() {
    let layout = render(&fixture("cast_vote_override_for"));

    assert_eq!(
        condensed_labels(&layout),
        [
            "Program",
            "Action",
            "Signer",
            "Proposal",
            "Choice",
            "For",
            "Against",
            "Abstain",
            "Validator vote account",
            "Stake account",
            "Voting stake",
        ]
    );
    let (address, name, _) = address_row(&layout, "Program");
    assert_eq!(address, SVM_GOVERNANCE_PROGRAM_ID);
    assert_eq!(name, SVM_GOVERNANCE_DISPLAY_NAME);
    assert_eq!(
        condensed_value(&layout, "Action").unwrap(),
        "Cast vote override"
    );
    let (address, _, _) = address_row(&layout, "Signer");
    assert_eq!(address, "72637GRaNHntYs2BGKFojrXCf7bqQpq1XJHxqZgc87y7");
    let (address, _, badge) = address_row(&layout, "Proposal");
    assert_eq!(address, "AGHDQ6gjRFJPoyEcHuc4X7sbxJwyJfeKTb3UrGFzFNZD");
    assert_eq!(badge, None);

    assert_eq!(condensed_value(&layout, "Choice").unwrap(), "For");
    assert_eq!(condensed_value(&layout, "For").unwrap(), "100%");
    assert_eq!(condensed_value(&layout, "Against").unwrap(), "0%");
    assert_eq!(condensed_value(&layout, "Abstain").unwrap(), "0%");

    let (address, _, badge) = address_row(&layout, "Validator vote account");
    assert_eq!(address, "9RXDftY5xyhtYyzk4z7U9ddvBF2Z8DMfXmV6P6du9dxS");
    assert_eq!(badge, None);
    let (address, name, badge) = address_row(&layout, "Stake account");
    assert_eq!(address, "8zJis99sCF17S13YXpvvg3vEVN5A3sPQdp9B7s5rhJ9u");
    assert_eq!(name, "Signer's stake account");
    assert_eq!(badge, None);
    let stake = condensed_field(&layout, "Voting stake");
    let SignablePayloadField::AmountV2 { amount_v2, common } = stake else {
        panic!("Voting stake must be an amount_v2, got {stake:?}");
    };
    assert_eq!(amount_v2.amount, "119.874734061");
    assert_eq!(amount_v2.abbreviation.as_deref(), Some("SOL"));
    assert_eq!(common.fallback_text, "119.874734061 SOL");
}

/// A validator votes with the stake its vote account holds on-chain, so the instruction
/// names no stake account. Every part of a split shows as a percentage.
#[test]
fn test_validator_vote_shows_the_split_and_no_stake_rows() {
    let layout = render(&fixture("cast_vote_split"));

    assert_eq!(
        title_of(&layout),
        "Cast Validator Vote on Solana Governance Proposal"
    );
    assert_eq!(
        condensed_labels(&layout),
        [
            "Program",
            "Action",
            "Signer",
            "Proposal",
            "Choice",
            "For",
            "Against",
            "Abstain",
            "Validator vote account",
        ]
    );
    assert_eq!(condensed_value(&layout, "Choice").unwrap(), "Split");
    assert_eq!(condensed_value(&layout, "For").unwrap(), "0.23%");
    assert_eq!(condensed_value(&layout, "Against").unwrap(), "99.19%");
    assert_eq!(condensed_value(&layout, "Abstain").unwrap(), "0.58%");
}

/// The raw arguments stay available in the expanded view, proof and leaf included.
#[test]
fn test_expanded_view_keeps_every_argument() {
    let layout = render(&fixture("cast_vote_override_for"));
    assert_eq!(find_value(&layout, "for_votes_bp").unwrap(), "10000");
    let leaf = find_value(&layout, "stake_merkle_leaf").unwrap();
    assert!(leaf.contains("active_stake:119874734061"), "{leaf}");
    assert!(find_value(&layout, "stake_merkle_proof").is_some());
    assert!(find_value(&layout, "meta_merkle_proof").is_some());
}

/// A leaf whose voting wallet is not the signer is flagged; the program rejects such a vote.
#[test]
fn test_stake_of_another_wallet_is_third_party() {
    let mut instruction = fixture("cast_vote_override_for");
    set_leaf_wallet(&mut instruction, &Pubkey::new_unique());

    let layout = render(&instruction);

    assert_eq!(title_of(&layout), "Cast Vote on Solana Governance Proposal");
    let (_, name, badge) = address_row(&layout, "Stake account");
    assert_eq!(name, "Not the signer's stake account");
    assert_eq!(badge.as_deref(), Some("THIRD PARTY"));
    assert_eq!(
        condensed_value(&layout, "Voting stake (third party)").unwrap(),
        "119.874734061"
    );
    assert!(condensed_value(&layout, "Voting stake").is_none());
    assert!(condensed_value(&layout, "Stake account in proof").is_none());
}

/// A leaf for another stake account says nothing about the account the instruction passes:
/// the voting stake is shown with the account the leaf names, both unverified.
#[test]
fn test_leaf_for_another_stake_account_is_unverified() {
    let mut instruction = fixture("modify_vote_override_abstain");
    let leaf_account = instruction.accounts[6].pubkey; // `spl_stake_account`
    instruction.accounts[6].pubkey = Pubkey::new_unique();

    let layout = render(&instruction);

    assert_eq!(
        title_of(&layout),
        "Modify Vote on Solana Governance Proposal"
    );
    let (address, name, badge) = address_row(&layout, "Stake account");
    assert_eq!(address, instruction.accounts[6].pubkey.to_string());
    assert_eq!(name, "Ownership not verified");
    assert_eq!(badge.as_deref(), Some("UNVERIFIED"));
    let (address, name, badge) = address_row(&layout, "Stake account in proof");
    assert_eq!(address, leaf_account.to_string());
    assert_eq!(name, "Holds the voting stake below");
    assert_eq!(badge.as_deref(), Some("UNVERIFIED"));
    assert_eq!(
        condensed_value(&layout, "Voting stake (unverified)").unwrap(),
        "52.743017999"
    );
    assert!(condensed_value(&layout, "Voting stake").is_none());
}

/// Accounts in a lookup table stay visible and badged; none is dropped or guessed.
#[test]
fn test_accounts_in_a_lookup_table_are_unverified() {
    let instruction = fixture("cast_vote_override_for");
    for (position, label, name) in [
        (1, "Proposal", "Not resolved (address lookup table)"),
        (
            3,
            "Validator vote account",
            "Not resolved (address lookup table)",
        ),
        (6, "Stake account", "Ownership not verified"),
    ] {
        let mut data = InstructionTestContext::from_instruction(&instruction);
        data.compiled_mut().accounts[position] = 200;

        let layout = visualize_context(&SvmGovernanceVisualizer, &data);

        assert_eq!(title_of(&layout), "Cast Vote on Solana Governance Proposal");
        let (address, row_name, badge) = address_row(&layout, label);
        assert_eq!(address, "unresolved(200)", "{label}");
        assert_eq!(row_name, name, "{label}");
        assert_eq!(badge.as_deref(), Some("UNVERIFIED"), "{label}");
    }
}

/// The program rejects a split that does not total 100%; the view says so and still
/// shows each part.
#[test]
fn test_split_that_does_not_total_100_percent_is_flagged() {
    let mut instruction = fixture("cast_vote_split");
    set_split(&mut instruction, [6_000, 3_000, 0]);

    let layout = render(&instruction);

    assert_eq!(
        title_of(&layout),
        "Cast Validator Vote on Solana Governance Proposal"
    );
    assert_eq!(
        condensed_value(&layout, "Choice").unwrap(),
        "Invalid: the split does not total 100%"
    );
    assert_eq!(condensed_value(&layout, "For").unwrap(), "60%");
    assert_eq!(condensed_value(&layout, "Against").unwrap(), "30%");
    assert_eq!(condensed_value(&layout, "Abstain").unwrap(), "0%");
}

/// The stake proof must go to the one snapshot program; another key there keeps the
/// generic view.
#[test]
fn test_another_snapshot_program_keeps_generic_view() {
    let mut instruction = fixture("cast_vote_override_for");
    instruction.accounts[7].pubkey = Pubkey::new_unique(); // `snapshot_program`
    assert_generic_view(&render(&instruction), "cast_vote_override");
}

/// The generic view names no account by the IDL and lists every account by position.
fn assert_accounts_by_position(
    layout: &SignablePayloadFieldPreviewLayout,
    instruction: &Instruction,
) {
    for idl_name in ["signer", "proposal", "snapshot_program", "system_program"] {
        assert!(find_value(layout, idl_name).is_none(), "{idl_name} row");
    }
    for (index, account) in instruction.accounts.iter().enumerate() {
        let label = format!("Account {}", index + 1);
        assert_eq!(find_value(layout, &label), Some(account.pubkey.to_string()));
    }
    let past_end = format!("Account {}", instruction.accounts.len() + 1);
    assert!(find_value(layout, &past_end).is_none());
}

/// The account list of a later upstream build, one account more before `snapshot_program`:
/// the bundled IDL would misname every account after it, so no vote is claimed and no
/// account is named.
#[test]
fn test_account_list_of_a_later_build_keeps_generic_view() {
    for (name, position, instruction_name) in [
        ("cast_vote_split", 4, "cast_vote"),
        ("modify_vote_split", 4, "modify_vote"),
        ("cast_vote_override_for", 7, "cast_vote_override"),
        ("modify_vote_override_abstain", 7, "modify_vote_override"),
    ] {
        let mut instruction = fixture(name);
        let added = AccountMeta::new_readonly(Pubkey::new_unique(), false);
        instruction.accounts.insert(position, added);
        let layout = render(&instruction);
        assert_generic_view(&layout, instruction_name);
        assert_accounts_by_position(&layout, &instruction);
    }
}

/// An account after the IDL's last one leaves every fixed account in place, but the
/// bundled IDL does not describe it: no vote is claimed and the account stays visible.
#[test]
fn test_trailing_account_keeps_generic_view() {
    for (name, instruction_name) in [
        ("cast_vote_split", "cast_vote"),
        ("modify_vote_split", "modify_vote"),
        ("cast_vote_override_for", "cast_vote_override"),
        ("modify_vote_override_abstain", "modify_vote_override"),
    ] {
        let mut instruction = fixture(name);
        let added = AccountMeta::new_readonly(Pubkey::new_unique(), false);
        instruction.accounts.push(added);
        let layout = render(&instruction);
        assert_generic_view(&layout, instruction_name);
        assert_accounts_by_position(&layout, &instruction);
    }
}

#[test]
fn test_fewer_accounts_than_the_idl_lists_keeps_generic_view() {
    let mut instruction = fixture("modify_vote_split");
    instruction.accounts.pop();
    let layout = render(&instruction);
    assert_generic_view(&layout, "modify_vote");
    assert_accounts_by_position(&layout, &instruction);
}

/// Instructions outside the four votes keep the generic IDL view with their arguments.
#[test]
fn test_other_instructions_keep_generic_view() {
    assert_generic_view(
        &render(&idl_instruction("finalize_proposal", &[])),
        "finalize_proposal",
    );

    let mut args = 7_u64.to_le_bytes().to_vec();
    for text in ["Raise the limit", "https://github.com/example/proposals"] {
        args.extend_from_slice(&(text.len() as u32).to_le_bytes());
        args.extend_from_slice(text.as_bytes());
    }
    let layout = render(&idl_instruction("create_proposal", &args));
    assert_generic_view(&layout, "create_proposal");
    assert_eq!(
        condensed_value(&layout, "title").unwrap(),
        "Raise the limit"
    );
    assert!(
        find_value(&layout, "proposal").is_some(),
        "IDL account names"
    );
}

fn create_proposal_title(title: &str) -> String {
    let mut args = 7_u64.to_le_bytes().to_vec();
    for text in [title, ""] {
        args.extend_from_slice(&(text.len() as u32).to_le_bytes());
        args.extend_from_slice(text.as_bytes());
    }
    let layout = render(&idl_instruction("create_proposal", &args));
    let condensed = condensed_value(&layout, "title").unwrap();
    assert_eq!(find_value(&layout, "title").unwrap(), condensed);
    condensed
}

/// A proposal's title is signed text: escaped, never filtered, so two titles never look
/// the same.
#[test]
fn test_create_proposal_title_is_escaped() {
    let titles = [
        "Raise limit",
        "Raise \"limit\"\n",
        "Raise \\limit",
        "Raise  limit ",
        "Raise 50% limit",
    ];
    let shown: Vec<String> = titles.iter().map(|t| create_proposal_title(t)).collect();
    assert_eq!(
        shown,
        [
            "Raise limit",
            "Raise \"limit\"%0A",
            "Raise %5Climit",
            "Raise%20%20limit%20",
            "Raise 50%25 limit",
        ]
    );
    for (title, shown) in titles.iter().zip(&shown) {
        assert_eq!(unescape_display_text(shown).as_deref(), Some(*title));
    }
}

#[test]
fn test_unknown_discriminator_is_an_unknown_instruction() {
    let mut instruction = fixture("cast_vote_split");
    instruction.data[..8].copy_from_slice(&[0xFF; 8]);
    let layout = render(&instruction);
    assert_eq!(title_of(&layout), "SVM Governance: Unknown Instruction");
}
