//! Shared rendering for programs where the signer splits a vote on a proposal across for,
//! against and abstain (SVM Governance); a preset declares one [`GovernanceProgram`].

use crate::core::family::{self, AccountRow, ActionView, ParsedInstruction};
use crate::core::{
    InstructionView, SolanaIntegrationConfigData, TransactionSummary, VisualizerContext,
    is_unresolved_placeholder,
};
use crate::utils::format_token_amount;
use std::collections::BTreeMap;
use visualsign::AnnotatedPayloadField;
use visualsign::errors::VisualSignError;
use visualsign::field_builders::{create_address_field, create_amount_field, create_text_field};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
pub(crate) mod test_support;

/// Basis points of a whole ballot.
const WHOLE_BALLOT_BP: u64 = 10_000;

/// One program rendered by a governance preset.
pub(crate) struct GovernanceProgram {
    pub program_id: &'static str,
    /// On-chain program name: the subtitle and the Program rows.
    pub display_name: &'static str,
    /// Product name substituted for `{program}` in titles.
    pub title_name: &'static str,
    /// IDL account names shared by every action.
    pub signer: &'static str,
    pub proposal: &'static str,
    /// (IDL account name, the one address valid there). Another key means the instruction
    /// is not laid out as this profile describes, so it keeps the generic view.
    pub fixed_accounts: &'static [(&'static str, &'static str)],
    pub actions: &'static [Action],
}

/// A vote instruction. Instructions not listed keep the generic IDL view.
pub(crate) struct Action {
    pub instruction: &'static str,
    /// Action row text, e.g. "Cast vote".
    pub label: &'static str,
    /// Title template; `{program}` is substituted. Names no choice: the Choice row carries it.
    pub title: &'static str,
    pub ballot: Ballot,
    /// Set when the vote draws on one stake account named by an instruction argument.
    pub stake: Option<StakeLeaf>,
    /// Extra instruction rows naming accounts: (label, IDL account name). Not hoisted.
    pub account_rows: &'static [(&'static str, &'static str)],
}

impl Action {
    pub(crate) const fn new(
        instruction: &'static str,
        label: &'static str,
        title: &'static str,
        ballot: Ballot,
    ) -> Self {
        Self {
            instruction,
            label,
            title,
            ballot,
            stake: None,
            account_rows: &[],
        }
    }

    pub(crate) const fn with_stake(self, stake: StakeLeaf) -> Self {
        Self {
            stake: Some(stake),
            ..self
        }
    }

    pub(crate) const fn with_account_rows(
        self,
        rows: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            account_rows: rows,
            ..self
        }
    }
}

/// The `u64` arguments splitting the vote, in basis points that must sum to 10,000.
#[derive(Clone, Copy)]
pub(crate) struct Ballot {
    pub for_arg: &'static str,
    pub against_arg: &'static str,
    pub abstain_arg: &'static str,
}

/// The struct argument naming the stake a vote draws on. The program proves it against its
/// stake snapshot, so a false leaf fails on-chain.
#[derive(Clone, Copy)]
pub(crate) struct StakeLeaf {
    pub arg: &'static str,
    /// Leaf fields: the wallet allowed to vote, the stake account and its voting stake.
    pub wallet_field: &'static str,
    pub account_field: &'static str,
    pub amount_field: &'static str,
    /// IDL account the leaf's stake account must equal.
    pub account: &'static str,
    /// Unit of `amount_field`.
    pub symbol: &'static str,
    pub decimals: u8,
}

impl GovernanceProgram {
    fn action(&self, instruction_name: &str) -> Option<&'static Action> {
        self.actions
            .iter()
            .find(|action| action.instruction == instruction_name)
    }
}

pub(crate) fn config_data(programs: &[GovernanceProgram]) -> SolanaIntegrationConfigData {
    family::config_data(programs.iter().map(|program| program.program_id))
}

pub(crate) fn visualize(
    programs: &[GovernanceProgram],
    context: &VisualizerContext,
) -> Result<AnnotatedPayloadField, VisualSignError> {
    visualize_with_summary(programs, context).map(|(field, _)| field)
}

pub(crate) fn transaction_summary(
    programs: &[GovernanceProgram],
    context: &VisualizerContext,
) -> Option<TransactionSummary> {
    visualize_with_summary(programs, context).ok()?.1
}

/// The instruction's field and, for a single recognized vote, its transaction summary.
pub(crate) fn visualize_with_summary(
    programs: &[GovernanceProgram],
    context: &VisualizerContext,
) -> Result<(AnnotatedPayloadField, Option<TransactionSummary>), VisualSignError> {
    let view = InstructionView::from_context(context);
    let program = programs
        .iter()
        .find(|program| program.program_id == view.program_id)
        .ok_or_else(|| {
            VisualSignError::DecodeError(format!(
                "program {} is not handled by this preset",
                view.program_id
            ))
        })?;
    family::visualize_with_summary(context, &view, program.display_name, |parsed| {
        let Some(vote) = Vote::from_parsed(program, parsed) else {
            return Ok(None);
        };
        Ok(Some(ActionView {
            title: vote.title(),
            condensed: vote.condensed_fields(&view.program_id)?,
            summary: vote.summary(parsed, &view.program_id, context),
        }))
    })
}

/// A decoded ballot. Any `u64` triple decodes; only one that sums to 10,000 is whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Split {
    for_bp: u64,
    against_bp: u64,
    abstain_bp: u64,
}

impl Split {
    /// The program rejects any other total, so only a whole ballot can name a transaction.
    fn is_whole(&self) -> bool {
        self.for_bp
            .checked_add(self.against_bp)
            .and_then(|sum| sum.checked_add(self.abstain_bp))
            == Some(WHOLE_BALLOT_BP)
    }

    /// The Choice row: the one choice holding the whole ballot, or "Split". Not "Vote",
    /// which IDLs use for the vote record account.
    fn headline(&self) -> &'static str {
        if !self.is_whole() {
            return "Invalid: the split does not total 100%";
        }
        match (self.for_bp, self.against_bp, self.abstain_bp) {
            (WHOLE_BALLOT_BP, _, _) => "For",
            (_, WHOLE_BALLOT_BP, _) => "Against",
            (_, _, WHOLE_BALLOT_BP) => "Abstain",
            _ => "Split",
        }
    }

    /// A ballot on one choice is named by the Choice row alone, with no percentages.
    fn fields(&self) -> Result<Vec<AnnotatedPayloadField>, VisualSignError> {
        let headline = self.headline();
        let mut fields = vec![create_text_field("Choice", headline)?];
        if matches!(headline, "For" | "Against" | "Abstain") {
            return Ok(fields);
        }
        fields.extend([
            create_text_field("For", &percent(self.for_bp))?,
            create_text_field("Against", &percent(self.against_bp))?,
            create_text_field("Abstain", &percent(self.abstain_bp))?,
        ]);
        Ok(fields)
    }
}

/// "100%", "99.19%", "0.23%": basis points with trailing zeros dropped.
fn percent(basis_points: u64) -> String {
    format!("{}%", format_token_amount(basis_points, 2))
}

/// Whether the stake a vote draws on is the signer's, per the leaf in the instruction.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StakeOwnership {
    Signer,
    /// The leaf names another wallet as the one allowed to vote. No summary is proposed.
    Other,
    /// Unresolved account, or a leaf for another stake account: badged UNVERIFIED, no summary.
    Unknown,
}

struct Stake {
    account: String,
    /// The stake account the leaf names: `amount` is its stake.
    leaf_account: String,
    ownership: StakeOwnership,
    amount: u64,
    leaf: StakeLeaf,
}

impl Stake {
    /// `None` when the leaf or the stake account is missing: generic view.
    fn resolve(
        leaf: StakeLeaf,
        signer: &str,
        args: &serde_json::Map<String, serde_json::Value>,
        named_accounts: &BTreeMap<String, String>,
    ) -> Option<Self> {
        let fields = args.get(leaf.arg)?.as_object()?;
        let wallet = fields.get(leaf.wallet_field)?.as_str()?;
        let leaf_account = fields.get(leaf.account_field)?.as_str()?;
        let amount = fields.get(leaf.amount_field)?.as_u64()?;
        let account = named_accounts.get(leaf.account)?.clone();
        let ownership = if is_unresolved_placeholder(&account) || leaf_account != account {
            StakeOwnership::Unknown
        } else if wallet == signer {
            StakeOwnership::Signer
        } else {
            StakeOwnership::Other
        };
        Some(Self {
            account,
            leaf_account: leaf_account.to_string(),
            ownership,
            amount,
            leaf,
        })
    }

    fn fields(&self) -> Result<Vec<AnnotatedPayloadField>, VisualSignError> {
        let (name, badge) = match self.ownership {
            StakeOwnership::Signer => ("Signer's stake account", None),
            StakeOwnership::Other => ("Not the signer's stake account", Some("THIRD PARTY")),
            StakeOwnership::Unknown => ("Ownership not verified", Some("UNVERIFIED")),
        };
        let mut fields = vec![create_address_field(
            "Stake account",
            &self.account,
            Some(name),
            None,
            None,
            badge,
        )?];
        if self.leaf_account != self.account {
            fields.push(create_address_field(
                "Stake account in proof",
                &self.leaf_account,
                Some("Holds the voting stake below"),
                None,
                None,
                Some("UNVERIFIED"),
            )?);
        }
        fields.push(self.amount_field()?);
        Ok(fields)
    }

    /// An amount row has no badge, so its label carries the stake account's badge.
    fn amount_field(&self) -> Result<AnnotatedPayloadField, VisualSignError> {
        let label = match self.ownership {
            StakeOwnership::Signer => "Voting stake",
            StakeOwnership::Other => "Voting stake (third party)",
            StakeOwnership::Unknown => "Voting stake (unverified)",
        };
        create_amount_field(
            label,
            &format_token_amount(self.amount, self.leaf.decimals),
            self.leaf.symbol,
        )
    }
}

struct Vote<'a> {
    program: &'a GovernanceProgram,
    action: &'static Action,
    signer: String,
    proposal: AccountRow,
    rows: Vec<AccountRow>,
    split: Split,
    stake: Option<Stake>,
}

impl<'a> Vote<'a> {
    /// `None` for other instructions and anything not decoded as the profile describes
    /// (account count not the IDL's, another key in a fixed account, missing argument).
    fn from_parsed(
        program: &'a GovernanceProgram,
        instruction: &ParsedInstruction,
    ) -> Option<Self> {
        if !instruction.accounts_match_idl {
            return None;
        }
        let action = program.action(&instruction.instruction_name)?;
        let accounts = &instruction.named_accounts;
        for (name, address) in program.fixed_accounts {
            if accounts.get(*name)? != address {
                return None;
            }
        }
        let signer = accounts.get(program.signer)?.clone();
        let args = &instruction.args;
        let split = Split {
            for_bp: args.get(action.ballot.for_arg)?.as_u64()?,
            against_bp: args.get(action.ballot.against_arg)?.as_u64()?,
            abstain_bp: args.get(action.ballot.abstain_arg)?.as_u64()?,
        };
        let stake = match action.stake {
            Some(leaf) => Some(Stake::resolve(leaf, &signer, args, accounts)?),
            None => None,
        };
        Some(Self {
            program,
            action,
            proposal: AccountRow::named("Proposal", program.proposal, accounts)?,
            rows: AccountRow::all_named(action.account_rows, accounts)?,
            signer,
            split,
            stake,
        })
    }

    /// Hoisted rows are reserved for a vote the program can accept as shown: a whole
    /// ballot, resolved accounts and, where a stake account votes, the signer's own.
    fn hoistable(&self) -> bool {
        self.split.is_whole()
            && self.proposal.resolved()
            && self.rows.iter().all(AccountRow::resolved)
            && self
                .stake
                .as_ref()
                .is_none_or(|stake| stake.ownership == StakeOwnership::Signer)
    }

    /// Only when the signer is the fee payer, since the hoisted From row names the fee payer.
    /// The accounts the vote draws on stay in the instruction rows.
    fn summary(
        &self,
        instruction: &ParsedInstruction,
        program_id: &str,
        context: &VisualizerContext,
    ) -> Option<TransactionSummary> {
        if self.signer != context.sender().account_key || !self.hoistable() {
            return None;
        }
        let mut fields = vec![
            self.program_field(program_id).ok()?,
            self.proposal.field().ok()?,
        ];
        fields.extend(self.split.fields().ok()?);
        if let Some(stake) = &self.stake {
            fields.push(stake.amount_field().ok()?);
        }
        fields.push(create_text_field("Instruction", &instruction.instruction_name).ok()?);
        Some(TransactionSummary {
            title: self.title(),
            subtitle: Some(self.program.display_name.to_string()),
            fields,
        })
    }

    fn title(&self) -> String {
        self.action
            .title
            .replace("{program}", self.program.title_name)
    }

    fn program_field(&self, program_id: &str) -> Result<AnnotatedPayloadField, VisualSignError> {
        create_address_field(
            "Program",
            program_id,
            Some(self.program.display_name),
            None,
            None,
            None,
        )
    }

    /// Ordered by what an approver confirms first: which proposal, which way, whose power.
    fn condensed_fields(
        &self,
        program_id: &str,
    ) -> Result<Vec<AnnotatedPayloadField>, VisualSignError> {
        let mut fields = vec![
            self.program_field(program_id)?,
            create_text_field("Action", self.action.label)?,
            create_address_field("Signer", &self.signer, None, None, None, None)?,
            self.proposal.field()?,
        ];
        fields.extend(self.split.fields()?);
        for row in &self.rows {
            fields.push(row.field()?);
        }
        if let Some(stake) = &self.stake {
            fields.extend(stake.fields()?);
        }
        Ok(fields)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_PROGRAM_ID: &str = "govYkyQ3ePtGULAtY6V75qjWE8UH4vCUVQ1W4HdCAZU";
    const VERIFIER: &str = "ncnwF8AgynRcdEnGLcprSQNaKvgSMTgk3yPRc8cf9Zf";
    const VOTER: &str = "72637GRaNHntYs2BGKFojrXCf7bqQpq1XJHxqZgc87y7";
    const STAKE_ACCOUNT: &str = "8zJis99sCF17S13YXpvvg3vEVN5A3sPQdp9B7s5rhJ9u";
    const OTHER_KEY: &str = "9RXDftY5xyhtYyzk4z7U9ddvBF2Z8DMfXmV6P6du9dxS";

    const BALLOT: Ballot = Ballot {
        for_arg: "for_bp",
        against_arg: "against_bp",
        abstain_arg: "abstain_bp",
    };
    const LEAF: StakeLeaf = StakeLeaf {
        arg: "leaf",
        wallet_field: "voting_wallet",
        account_field: "stake_account",
        amount_field: "active_stake",
        account: "stake",
        symbol: "SOL",
        decimals: 9,
    };
    const ACTIONS: &[Action] = &[
        Action::new("vote", "Cast vote", "Vote on {program} Proposal", BALLOT)
            .with_account_rows(&[("Validator", "validator")]),
        Action::new(
            "stake_vote",
            "Cast stake vote",
            "Vote on {program} Proposal",
            BALLOT,
        )
        .with_stake(LEAF),
    ];
    const PROGRAM: GovernanceProgram = GovernanceProgram {
        program_id: TEST_PROGRAM_ID,
        display_name: "Test Governance Program",
        title_name: "Test Governance",
        signer: "signer",
        proposal: "proposal",
        fixed_accounts: &[("verifier", VERIFIER)],
        actions: ACTIONS,
    };

    fn split(for_bp: u64, against_bp: u64, abstain_bp: u64) -> Split {
        Split {
            for_bp,
            against_bp,
            abstain_bp,
        }
    }

    fn instruction(name: &str, split: [u64; 3], leaf_wallet: &str) -> ParsedInstruction {
        let mut args = serde_json::Map::new();
        args.insert("for_bp".to_string(), json!(split[0]));
        args.insert("against_bp".to_string(), json!(split[1]));
        args.insert("abstain_bp".to_string(), json!(split[2]));
        args.insert(
            "leaf".to_string(),
            json!({
                "voting_wallet": leaf_wallet,
                "stake_account": STAKE_ACCOUNT,
                "active_stake": 119_874_734_061_u64,
            }),
        );
        ParsedInstruction {
            instruction_name: name.to_string(),
            discriminator: String::new(),
            args,
            named_accounts: BTreeMap::from([
                ("signer".to_string(), VOTER.to_string()),
                ("proposal".to_string(), OTHER_KEY.to_string()),
                ("validator".to_string(), OTHER_KEY.to_string()),
                ("stake".to_string(), STAKE_ACCOUNT.to_string()),
                ("verifier".to_string(), VERIFIER.to_string()),
            ]),
            accounts_complete: true,
            accounts_match_idl: true,
        }
    }

    #[test]
    fn test_percent_keeps_two_decimals_at_most() {
        assert_eq!(percent(10_000), "100%");
        assert_eq!(percent(9_919), "99.19%");
        assert_eq!(percent(6_600), "66%");
        assert_eq!(percent(23), "0.23%");
        assert_eq!(percent(0), "0%");
    }

    #[test]
    fn test_headline_names_the_one_choice_or_a_split() {
        assert_eq!(split(10_000, 0, 0).headline(), "For");
        assert_eq!(split(0, 10_000, 0).headline(), "Against");
        assert_eq!(split(0, 0, 10_000).headline(), "Abstain");
        assert_eq!(split(23, 9_919, 58).headline(), "Split");
    }

    fn labels(split: Split) -> Vec<String> {
        let fields = split.fields().unwrap();
        fields
            .iter()
            .map(|f| f.signable_payload_field.label().clone())
            .collect()
    }

    /// A ballot on one choice shows that choice alone; any other ballot shows each part.
    #[test]
    fn test_percentages_only_for_a_ballot_on_more_than_one_choice() {
        for ballot in [
            split(10_000, 0, 0),
            split(0, 10_000, 0),
            split(0, 0, 10_000),
        ] {
            assert_eq!(labels(ballot), ["Choice"], "{ballot:?}");
        }
        for ballot in [
            split(23, 9_919, 58),
            split(10_000, 1, 0),
            split(6_000, 3_000, 0),
        ] {
            assert_eq!(
                labels(ballot),
                ["Choice", "For", "Against", "Abstain"],
                "{ballot:?}"
            );
        }
    }

    /// A ballot the program rejects is never read as a choice, also when a term overflows.
    #[test]
    fn test_ballot_that_is_not_whole_is_invalid() {
        for ballot in [
            split(10_000, 1, 0),
            split(5_000, 0, 0),
            split(0, 0, 0),
            split(u64::MAX, 10_001, 0),
        ] {
            assert!(!ballot.is_whole(), "{ballot:?}");
            assert_eq!(ballot.headline(), "Invalid: the split does not total 100%");
        }
    }

    #[test]
    fn test_vote_without_a_stake_leaf_is_hoistable() {
        let vote = Vote::from_parsed(&PROGRAM, &instruction("vote", [23, 9_919, 58], VOTER));
        let vote = vote.unwrap();
        assert!(vote.stake.is_none());
        assert!(vote.hoistable());
        assert_eq!(vote.title(), "Vote on Test Governance Proposal");
    }

    #[test]
    fn test_invalid_ballot_is_shown_but_not_hoistable() {
        let parsed = instruction("vote", [10_000, 1, 0], VOTER);
        let vote = Vote::from_parsed(&PROGRAM, &parsed).unwrap();
        assert!(!vote.hoistable());
    }

    /// The leaf decides whose stake votes: the signer's, another wallet's, or unknown when
    /// it names another stake account than the instruction passes.
    #[test]
    fn test_stake_ownership_follows_the_leaf() {
        let own = instruction("stake_vote", [10_000, 0, 0], VOTER);
        let vote = Vote::from_parsed(&PROGRAM, &own).unwrap();
        assert_eq!(
            vote.stake.as_ref().unwrap().ownership,
            StakeOwnership::Signer
        );
        assert!(vote.hoistable());

        let other = instruction("stake_vote", [10_000, 0, 0], OTHER_KEY);
        let vote = Vote::from_parsed(&PROGRAM, &other).unwrap();
        assert_eq!(
            vote.stake.as_ref().unwrap().ownership,
            StakeOwnership::Other
        );
        assert!(!vote.hoistable());

        for stake_account in [OTHER_KEY, "unresolved(9)"] {
            let mut mismatched = instruction("stake_vote", [10_000, 0, 0], VOTER);
            mismatched
                .named_accounts
                .insert("stake".to_string(), stake_account.to_string());
            let vote = Vote::from_parsed(&PROGRAM, &mismatched).unwrap();
            assert_eq!(
                vote.stake.as_ref().unwrap().ownership,
                StakeOwnership::Unknown,
                "{stake_account}"
            );
            assert!(!vote.hoistable());
        }
    }

    /// A proposal or row in a lookup table is shown badged and blocks the summary.
    #[test]
    fn test_unresolved_rows_are_not_hoistable() {
        for name in ["proposal", "validator"] {
            let mut parsed = instruction("vote", [10_000, 0, 0], VOTER);
            parsed
                .named_accounts
                .insert(name.to_string(), "unresolved(7)".to_string());
            let vote = Vote::from_parsed(&PROGRAM, &parsed).unwrap();
            assert!(!vote.hoistable(), "{name}");
        }
    }

    /// Another key in a fixed account, a short account list, a missing argument or an
    /// instruction outside the profile: none is rendered as a vote.
    #[test]
    fn test_unrecognized_layouts_are_not_votes() {
        let mut moved = instruction("vote", [10_000, 0, 0], VOTER);
        moved
            .named_accounts
            .insert("verifier".to_string(), OTHER_KEY.to_string());
        assert!(Vote::from_parsed(&PROGRAM, &moved).is_none());

        let mut short = instruction("vote", [10_000, 0, 0], VOTER);
        short.accounts_complete = false;
        short.accounts_match_idl = false;
        assert!(Vote::from_parsed(&PROGRAM, &short).is_none());

        // An extra account after the IDL's last one keeps `accounts_complete` true.
        let mut trailing = instruction("vote", [10_000, 0, 0], VOTER);
        trailing.accounts_match_idl = false;
        assert!(Vote::from_parsed(&PROGRAM, &trailing).is_none());

        let mut no_leaf = instruction("stake_vote", [10_000, 0, 0], VOTER);
        no_leaf.args.remove("leaf");
        assert!(Vote::from_parsed(&PROGRAM, &no_leaf).is_none());

        let admin = instruction("update_config", [10_000, 0, 0], VOTER);
        assert!(Vote::from_parsed(&PROGRAM, &admin).is_none());
    }
}
