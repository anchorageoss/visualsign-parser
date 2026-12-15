//! Governance test helper: the check that a profile names only arguments and accounts its
//! IDL has.

use super::GovernanceProgram;
use crate::core::family::{self, ParsedInstruction};
use solana_parser::Idl;
use solana_parser::solana::structs::{IdlType, IdlTypeDefinitionType};

impl GovernanceProgram {
    pub(crate) fn idl(&self) -> Option<&'static Idl> {
        family::registered_idl(self.program_id)
    }

    pub(crate) fn parse(
        &self,
        data: &[u8],
        accounts: &[String],
    ) -> Result<ParsedInstruction, Box<dyn std::error::Error>> {
        family::parse(self.program_id, self.display_name, data, accounts)
    }
}

/// Every argument and account a profile names must exist in its IDL in the shape the
/// renderer reads; a mismatch would otherwise degrade silently to the generic view.
pub(crate) fn assert_profile_matches_idl(program: &GovernanceProgram) {
    let idl = program
        .idl()
        .unwrap_or_else(|| panic!("{} IDL should load", program.display_name));
    for action in program.actions {
        let context = format!("{} {}", program.display_name, action.instruction);
        let instruction = idl
            .instructions
            .iter()
            .find(|i| i.name == action.instruction)
            .unwrap_or_else(|| panic!("{context}: not in the IDL"));
        let has_account = |name: &str| instruction.accounts.iter().any(|a| a.name == name);
        let arg_type = |name: &str| {
            let arg = instruction.args.iter().find(|a| a.name == name);
            arg.map(|a| a.r#type.clone())
                .unwrap_or_else(|| panic!("{context}: no arg {name}"))
        };

        for name in [program.signer, program.proposal] {
            assert!(has_account(name), "{context}: no account {name}");
        }
        for (name, _) in program.fixed_accounts {
            assert!(has_account(name), "{context}: no account {name}");
        }
        for (_, name) in action.account_rows {
            assert!(has_account(name), "{context}: no account {name}");
        }

        let ballot = action.ballot;
        for name in [ballot.for_arg, ballot.against_arg, ballot.abstain_arg] {
            assert_eq!(arg_type(name), IdlType::U64, "{context}: arg {name}");
        }

        let Some(leaf) = action.stake else {
            continue;
        };
        assert!(
            has_account(leaf.account),
            "{context}: no account {}",
            leaf.account
        );
        let IdlType::Defined(defined) = arg_type(leaf.arg) else {
            panic!("{context}: arg {} is not a struct", leaf.arg);
        };
        let definition = idl.types.iter().find(|t| t.name == defined.to_string());
        let Some(IdlTypeDefinitionType::Struct { fields }) = definition.map(|t| &t.r#type) else {
            panic!("{context}: {defined} is not a struct in the IDL");
        };
        for (name, expected) in [
            (leaf.wallet_field, IdlType::PublicKey),
            (leaf.account_field, IdlType::PublicKey),
            (leaf.amount_field, IdlType::U64),
        ] {
            let field = fields.iter().find(|f| f.name == name);
            assert_eq!(
                field.map(|f| &f.r#type),
                Some(&expected),
                "{context}: {defined} field {name}"
            );
        }
    }
}
