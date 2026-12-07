//! SVM Governance, the Solana Foundation's stake-weighted proposal voting: a validator votes
//! with its whole stake, and a staker overrides that vote for one stake account.
//!
//! IDL: `svmgov/cli/idls/svmgov_program.json` at tag `v0.6.0-40200` of
//! solana-foundation/solana-governance, the build mainnet runs. The fixtures predate it.

mod config;

use crate::core::governance::{self, Action, Ballot, GovernanceProgram, StakeLeaf};
use crate::core::{
    InstructionVisualizer, SolanaIntegrationConfig, TransactionSummary, VisualizerContext,
    VisualizerKind,
};
use config::SvmGovernanceConfig;
use visualsign::AnnotatedPayloadField;
use visualsign::errors::VisualSignError;

pub(crate) const SVM_GOVERNANCE_PROGRAM_ID: &str = "govYkyQ3ePtGULAtY6V75qjWE8UH4vCUVQ1W4HdCAZU";
pub(crate) const SVM_GOVERNANCE_DISPLAY_NAME: &str = "SVM Governance";

/// Verifies each vote's stake proof against the proposal's snapshot.
const SNAPSHOT_PROGRAM_ID: &str = "ncnwF8AgynRcdEnGLcprSQNaKvgSMTgk3yPRc8cf9Zf";
const SYSTEM_PROGRAM_ID: &str = "11111111111111111111111111111111";

const BALLOT: Ballot = Ballot {
    for_arg: "for_votes_bp",
    against_arg: "against_votes_bp",
    abstain_arg: "abstain_votes_bp",
};

/// The staker's leaf of the validator's stake tree; `active_stake` is in lamports.
const STAKE_LEAF: StakeLeaf = StakeLeaf {
    arg: "stake_merkle_leaf",
    wallet_field: "voting_wallet",
    account_field: "stake_account",
    amount_field: "active_stake",
    account: "spl_stake_account",
    symbol: "SOL",
    decimals: 9,
};

const VALIDATOR_ROW: &[(&str, &str)] = &[("Validator vote account", "spl_vote_account")];

/// A later upstream build adds an account before `snapshot_program`; until its IDL is
/// bundled, the fixed accounts send that layout to the generic view.
pub(crate) static SVM_GOVERNANCE: GovernanceProgram = GovernanceProgram {
    program_id: SVM_GOVERNANCE_PROGRAM_ID,
    display_name: SVM_GOVERNANCE_DISPLAY_NAME,
    title_name: "Solana Governance",
    signer: "signer",
    proposal: "proposal",
    fixed_accounts: &[
        ("snapshot_program", SNAPSHOT_PROGRAM_ID),
        ("system_program", SYSTEM_PROGRAM_ID),
    ],
    actions: &[
        Action::new(
            "cast_vote",
            "Cast validator vote",
            "Cast Validator Vote on {program} Proposal",
            BALLOT,
        )
        .with_account_rows(VALIDATOR_ROW),
        Action::new(
            "modify_vote",
            "Modify validator vote",
            "Modify Validator Vote on {program} Proposal",
            BALLOT,
        )
        .with_account_rows(VALIDATOR_ROW),
        Action::new(
            "cast_vote_override",
            "Cast vote override",
            "Cast Vote on {program} Proposal",
            BALLOT,
        )
        .with_stake(STAKE_LEAF)
        .with_account_rows(VALIDATOR_ROW),
        Action::new(
            "modify_vote_override",
            "Modify vote override",
            "Modify Vote on {program} Proposal",
            BALLOT,
        )
        .with_stake(STAKE_LEAF)
        .with_account_rows(VALIDATOR_ROW),
    ],
};

static SVM_GOVERNANCE_CONFIG: SvmGovernanceConfig = SvmGovernanceConfig;

pub struct SvmGovernanceVisualizer;

impl InstructionVisualizer for SvmGovernanceVisualizer {
    fn visualize_tx_commands(
        &self,
        context: &VisualizerContext,
    ) -> Result<AnnotatedPayloadField, VisualSignError> {
        governance::visualize(std::slice::from_ref(&SVM_GOVERNANCE), context)
    }

    fn get_config(&self) -> Option<&dyn SolanaIntegrationConfig> {
        Some(&SVM_GOVERNANCE_CONFIG)
    }

    fn kind(&self) -> VisualizerKind {
        VisualizerKind::Governance(SVM_GOVERNANCE_DISPLAY_NAME)
    }

    fn transaction_summary(&self, context: &VisualizerContext) -> Option<TransactionSummary> {
        governance::transaction_summary(std::slice::from_ref(&SVM_GOVERNANCE), context)
    }

    fn visualize_with_summary(
        &self,
        context: &VisualizerContext,
    ) -> Result<(AnnotatedPayloadField, Option<TransactionSummary>), VisualSignError> {
        governance::visualize_with_summary(std::slice::from_ref(&SVM_GOVERNANCE), context)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::core::governance::test_support::assert_profile_matches_idl;
    mod fixture_test;
    mod summary_test;

    #[test]
    fn test_svm_governance_idl_loads_with_8_byte_discriminators() {
        let idl = SVM_GOVERNANCE.idl().expect("IDL should load");
        assert!(!idl.instructions.is_empty(), "IDL should have instructions");
        for instruction in &idl.instructions {
            let disc = instruction.discriminator.as_ref().unwrap_or_else(|| {
                panic!("instruction {} missing discriminator", instruction.name)
            });
            assert_eq!(disc.len(), 8, "instruction {}", instruction.name);
        }
    }

    #[test]
    fn test_svm_governance_profile_matches_its_idl() {
        assert_profile_matches_idl(&SVM_GOVERNANCE);
    }

    /// Only the four vote instructions get the semantic view.
    #[test]
    fn test_svm_governance_actions_are_the_four_votes() {
        let names: Vec<&str> = SVM_GOVERNANCE
            .actions
            .iter()
            .map(|action| action.instruction)
            .collect();
        assert_eq!(
            names,
            [
                "cast_vote",
                "modify_vote",
                "cast_vote_override",
                "modify_vote_override",
            ]
        );
    }

    #[test]
    fn test_unknown_discriminator_and_short_data_return_errors() {
        let garbage_data = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09];
        let short_data = [0x01, 0x02, 0x03];
        assert!(SVM_GOVERNANCE.parse(&garbage_data, &[]).is_err());
        assert!(SVM_GOVERNANCE.parse(&short_data, &[]).is_err());
    }
}
