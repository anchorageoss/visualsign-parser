//! What every preset family shares: decoding with the program's registered IDL, the generic
//! and fallback views, and the preview layout around a family's own rows.

use crate::core::{
    InstructionView, NamedIdlAccounts, SolanaIntegrationConfigData, TransactionSummary,
    VisualizerContext, find_idl_instruction, format_arg_value, is_unresolved_placeholder,
    name_idl_accounts,
};
use crate::idl::builtin_programs::preset_idl_records;
use solana_parser::Idl;
use solana_parser::solana::idl_parser::parse_data_into_args;
use std::collections::BTreeMap;
use visualsign::encodings::escape_display_text;
use visualsign::errors::VisualSignError;
use visualsign::field_builders::{create_address_field, create_raw_data_field, create_text_field};
use visualsign::{
    AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
    SignablePayloadFieldListLayout, SignablePayloadFieldPreviewLayout, SignablePayloadFieldTextV2,
};

pub(crate) struct ParsedInstruction {
    pub instruction_name: String,
    pub discriminator: String,
    pub args: serde_json::Map<String, serde_json::Value>,
    pub named_accounts: BTreeMap<String, String>,
    /// False when the instruction has fewer accounts than the IDL lists (omitted
    /// optionals), so positional names may be misaligned.
    pub accounts_complete: bool,
    /// The account count equals the IDL's. Otherwise an added or missing account may shift
    /// every name after it, so the generic view shows accounts by position.
    pub accounts_match_idl: bool,
}

/// A family's semantic view of one instruction it recognizes.
pub(crate) struct ActionView {
    pub title: String,
    pub condensed: Vec<AnnotatedPayloadField>,
    pub summary: Option<TransactionSummary>,
}

/// An account a family names as a row; a lookup-table placeholder is shown badged.
pub(crate) struct AccountRow {
    label: &'static str,
    account: String,
}

impl AccountRow {
    /// `None` when the instruction has no account under the IDL name.
    pub(crate) fn named(
        label: &'static str,
        name: &str,
        named_accounts: &BTreeMap<String, String>,
    ) -> Option<Self> {
        Some(Self {
            label,
            account: named_accounts.get(name)?.clone(),
        })
    }

    /// One row per (label, IDL account name).
    pub(crate) fn all_named(
        rows: &[(&'static str, &'static str)],
        named_accounts: &BTreeMap<String, String>,
    ) -> Option<Vec<Self>> {
        rows.iter()
            .map(|&(label, name)| Self::named(label, name, named_accounts))
            .collect()
    }

    pub(crate) fn resolved(&self) -> bool {
        !is_unresolved_placeholder(&self.account)
    }

    pub(crate) fn field(&self) -> Result<AnnotatedPayloadField, VisualSignError> {
        if self.resolved() {
            create_address_field(self.label, &self.account, None, None, None, None)
        } else {
            create_address_field(
                self.label,
                &self.account,
                Some("Not resolved (address lookup table)"),
                None,
                None,
                Some("UNVERIFIED"),
            )
        }
    }
}

/// The IDL registered for `program_id` in `idl::builtin_programs`.
pub(crate) fn registered_idl(program_id: &str) -> Option<&'static Idl> {
    preset_idl_records().get(program_id)?.custom_idl.as_ref()
}

pub(crate) fn parse(
    program_id: &str,
    display_name: &str,
    data: &[u8],
    accounts: &[String],
) -> Result<ParsedInstruction, Box<dyn std::error::Error>> {
    if data.len() < 8 {
        return Err("Invalid instruction data length".into());
    }
    let idl =
        registered_idl(program_id).ok_or_else(|| format!("{display_name} IDL not available"))?;
    let instruction = find_idl_instruction(idl, data).ok_or_else(|| {
        format!(
            "no matching instruction discriminator found for instruction data: {}",
            hex::encode(data)
        )
    })?;
    let args = parse_data_into_args(data, instruction, idl).map_err(|e| {
        format!(
            "failed to parse instruction data for instruction '{}': {e}",
            instruction.name
        )
    })?;
    let NamedIdlAccounts {
        named: named_accounts,
        remaining,
        complete: accounts_complete,
    } = name_idl_accounts(instruction, accounts);
    Ok(ParsedInstruction {
        instruction_name: instruction.name.clone(),
        discriminator: hex::encode(instruction.discriminator.as_deref().unwrap_or_default()),
        args,
        named_accounts,
        accounts_complete,
        accounts_match_idl: accounts_complete && remaining.is_empty(),
    })
}

/// Registers every instruction of every program with the dispatcher.
pub(crate) fn config_data(
    program_ids: impl IntoIterator<Item = &'static str>,
) -> SolanaIntegrationConfigData {
    let programs = program_ids
        .into_iter()
        .map(|program_id| (program_id, BTreeMap::from([("*", vec!["*"])])))
        .collect();
    SolanaIntegrationConfigData { programs }
}

/// The instruction's field and summary. `recognize` returns `None` for an instruction the
/// family does not render (admin, not fully decoded): that one keeps the generic IDL view.
pub(crate) fn visualize_with_summary(
    context: &VisualizerContext,
    view: &InstructionView,
    display_name: &str,
    recognize: impl FnOnce(&ParsedInstruction) -> Result<Option<ActionView>, VisualSignError>,
) -> Result<(AnnotatedPayloadField, Option<TransactionSummary>), VisualSignError> {
    let data = context.data();
    let instruction_data_hex = hex::encode(data);
    let fallback_text = format!(
        "Program ID: {}\nData: {instruction_data_hex}",
        view.program_id
    );

    let (title, condensed_fields, mut expanded_fields, summary) =
        match parse(&view.program_id, display_name, data, &view.accounts) {
            Ok(parsed) => {
                let (title, condensed_fields, summary, names_apply) = match recognize(&parsed)? {
                    Some(action) => (action.title, action.condensed, action.summary, true),
                    None => (
                        format!("{display_name}: {}", parsed.instruction_name),
                        generic_condensed(display_name, &parsed)?,
                        None,
                        parsed.accounts_match_idl,
                    ),
                };
                let accounts = if names_apply {
                    AccountNames::Idl
                } else {
                    AccountNames::Position(&view.accounts)
                };
                let expanded_fields = expanded(&view.program_id, &parsed, accounts)?;
                (title, condensed_fields, expanded_fields, summary)
            }
            Err(e) => {
                let index = context.instruction_index();
                tracing::warn!("Failed to parse {display_name} instruction {index} with IDL: {e}");
                let status = || create_text_field("Status", "Unknown instruction type");
                (
                    format!("{display_name}: Unknown Instruction"),
                    vec![create_text_field("Program", display_name)?, status()?],
                    vec![
                        create_text_field("Program ID", &view.program_id)?,
                        status()?,
                    ],
                    None,
                )
            }
        };

    expanded_fields.push(create_raw_data_field(data, Some(instruction_data_hex))?);
    let preview_layout = SignablePayloadFieldPreviewLayout {
        title: Some(SignablePayloadFieldTextV2 { text: title }),
        subtitle: Some(SignablePayloadFieldTextV2 {
            text: String::new(),
        }),
        condensed: Some(SignablePayloadFieldListLayout {
            fields: condensed_fields,
        }),
        expanded: Some(SignablePayloadFieldListLayout {
            fields: expanded_fields,
        }),
    };

    let index = context.instruction_index() + 1;
    let field = AnnotatedPayloadField {
        static_annotation: None,
        dynamic_annotation: None,
        signable_payload_field: SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                label: format!("Instruction {index}"),
                fallback_text,
            },
            preview_layout,
        },
    };
    Ok((field, summary))
}

fn generic_condensed(
    display_name: &str,
    instruction: &ParsedInstruction,
) -> Result<Vec<AnnotatedPayloadField>, VisualSignError> {
    let mut fields = vec![
        create_text_field("Program", display_name)?,
        create_text_field("Instruction", &instruction.instruction_name)?,
    ];
    for (key, value) in &instruction.args {
        fields.push(create_text_field(key, &arg_text(value))?);
    }
    Ok(fields)
}

/// How the expanded view labels accounts.
enum AccountNames<'a> {
    /// By IDL name: the profile recognized the layout, or the count equals the IDL's.
    Idl,
    /// "Account 1", "Account 2", ...: every account the instruction passes.
    Position(&'a [String]),
}

fn expanded(
    program_id: &str,
    instruction: &ParsedInstruction,
    accounts: AccountNames,
) -> Result<Vec<AnnotatedPayloadField>, VisualSignError> {
    let mut fields = vec![
        create_text_field("Program ID", program_id)?,
        create_text_field("Instruction", &instruction.instruction_name)?,
        create_text_field("Discriminator", &instruction.discriminator)?,
    ];
    match accounts {
        AccountNames::Idl => {
            for (account_name, account_address) in &instruction.named_accounts {
                fields.push(create_text_field(account_name, account_address)?);
            }
        }
        AccountNames::Position(accounts) => {
            for (index, account_address) in accounts.iter().enumerate() {
                let label = format!("Account {}", index + 1);
                fields.push(create_text_field(&label, account_address)?);
            }
        }
    }
    for (key, value) in &instruction.args {
        fields.push(create_text_field(key, &arg_text(value))?);
    }
    Ok(fields)
}

/// Signed text is escaped, never filtered, so two different strings never look the same.
fn arg_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => escape_display_text(text),
        other => format_arg_value(other),
    }
}
