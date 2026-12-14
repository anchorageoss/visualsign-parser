//! Fallback visualizer for unknown/unsupported programs
//! This visualizer provides a best-effort display for programs that don't have dedicated visualizers
//! If an IDL is available for the program, it will attempt to decode using the IDL first

mod config;
use crate::core::{
    InstructionVisualizer, ProgramRef, SolanaIntegrationConfig, VisualizerContext, VisualizerKind,
    name_idl_accounts, resolve_account_display, resolve_program_display,
};
use config::UnknownProgramConfig;
use solana_parser::{SolanaParsedInstructionData, parse_instruction_with_idl};
use std::collections::BTreeMap;
use visualsign::errors::VisualSignError;
use visualsign::{
    AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
    SignablePayloadFieldPreviewLayout, SignablePayloadFieldTextV2,
};

// Create a static instance that we can reference
static UNKNOWN_PROGRAM_CONFIG: UnknownProgramConfig = UnknownProgramConfig;

pub struct UnknownProgramVisualizer;

impl InstructionVisualizer for UnknownProgramVisualizer {
    fn can_handle(&self, _context: &VisualizerContext) -> bool {
        true // catch-all: handles everything including unresolved program_ids
    }

    fn visualize_tx_commands(
        &self,
        context: &VisualizerContext,
    ) -> Result<AnnotatedPayloadField, VisualSignError> {
        let idl_registry = context.idl_registry();

        // Try IDL parsing only if program_id is resolvable
        if let ProgramRef::Resolved(program_id) = context.program_id()
            && idl_registry.has_idl(program_id)
            && let Ok(field) = try_idl_parsing(context, idl_registry)
        {
            return Ok(field);
        }

        create_unknown_program_preview_layout(context)
    }

    fn get_config(&self) -> Option<&dyn SolanaIntegrationConfig> {
        Some(&UNKNOWN_PROGRAM_CONFIG)
    }

    fn kind(&self) -> VisualizerKind {
        VisualizerKind::Payments("UnknownProgram")
    }
}

/// Attempt to parse instruction using IDL from solana_parser
fn try_idl_parsing(
    context: &VisualizerContext,
    idl_registry: &crate::idl::IdlRegistry,
) -> Result<AnnotatedPayloadField, VisualSignError> {
    let program_id = match context.program_id() {
        ProgramRef::Resolved(pk) => pk,
        ProgramRef::Unresolved { .. } => {
            return Err(VisualSignError::MissingData(
                "No program_id resolved".into(),
            ));
        }
    };

    let program_name = idl_registry.get_program_name(program_id);
    let idl_name = idl_registry.get_idl_name(program_id);

    // Try to parse the instruction with IDL.
    // `parsed_result` carries the upstream parsed payload alongside a locally-built
    // `BTreeMap` of named accounts so iteration order at render time is deterministic
    // (the upstream `SolanaParsedInstructionData.named_accounts` is a `HashMap`).
    let parsed_result = try_parse_with_idl(context, idl_registry);
    let instruction_data_hex = hex::encode(context.data());

    // Format program display as "UserName (name: idl_name)" if IDL name exists
    let program_display = if let Some(idl_name) = &idl_name {
        format!("{program_name} (name: {idl_name})")
    } else {
        program_name.clone()
    };

    let mut condensed_fields = vec![AnnotatedPayloadField {
        signable_payload_field: SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: program_display.clone(),
                label: "Program".to_string(),
            },
            text_v2: SignablePayloadFieldTextV2 {
                text: program_display,
            },
        },
        static_annotation: None,
        dynamic_annotation: None,
    }];

    let mut expanded_fields = vec![
        AnnotatedPayloadField {
            signable_payload_field: SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: program_id.to_string(),
                    label: "Program ID".to_string(),
                },
                text_v2: SignablePayloadFieldTextV2 {
                    text: program_id.to_string(),
                },
            },
            static_annotation: None,
            dynamic_annotation: None,
        },
        AnnotatedPayloadField {
            signable_payload_field: SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: instruction_data_hex.clone(),
                    label: "Instruction Data".to_string(),
                },
                text_v2: SignablePayloadFieldTextV2 {
                    text: instruction_data_hex.clone(),
                },
            },
            static_annotation: None,
            dynamic_annotation: None,
        },
    ];

    // Add parsed instruction fields if IDL parsing succeeded
    match parsed_result {
        Ok((parsed, named_accounts)) => {
            // Add instruction name to condensed view
            condensed_fields.push(AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: parsed.instruction_name.clone(),
                        label: "Instruction".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: parsed.instruction_name.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            });

            // Add instruction name to expanded view
            expanded_fields.push(AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: parsed.instruction_name.clone(),
                        label: "Instruction".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: parsed.instruction_name.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            });

            // Add discriminator
            expanded_fields.push(AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: parsed.discriminator.clone(),
                        label: "Discriminator".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: parsed.discriminator.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            });

            // Add named accounts (e.g., mint, depositor_token_account, etc.).
            // Iterate the local BTreeMap rather than `parsed.named_accounts`, which is
            // the upstream `HashMap` and would render fields in non-deterministic order.
            for (account_name, account_address) in &named_accounts {
                expanded_fields.push(AnnotatedPayloadField {
                    signable_payload_field: SignablePayloadField::TextV2 {
                        common: SignablePayloadFieldCommon {
                            fallback_text: account_address.clone(),
                            label: account_name.clone(),
                        },
                        text_v2: SignablePayloadFieldTextV2 {
                            text: account_address.clone(),
                        },
                    },
                    static_annotation: None,
                    dynamic_annotation: None,
                });
            }

            // Add each argument as a separate field in condensed view
            for (key, value) in &parsed.program_call_args {
                condensed_fields.push(AnnotatedPayloadField {
                    signable_payload_field: SignablePayloadField::TextV2 {
                        common: SignablePayloadFieldCommon {
                            fallback_text: value.to_string(),
                            label: key.clone(),
                        },
                        text_v2: SignablePayloadFieldTextV2 {
                            text: value.to_string(),
                        },
                    },
                    static_annotation: None,
                    dynamic_annotation: None,
                });
            }
        }
        Err(_) => {
            expanded_fields.push(AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: "IDL parsing failed - showing raw data".to_string(),
                        label: "Status".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "IDL parsing failed - showing raw data".to_string(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            });
        }
    }

    let condensed = visualsign::SignablePayloadFieldListLayout {
        fields: condensed_fields,
    };
    let expanded = visualsign::SignablePayloadFieldListLayout {
        fields: expanded_fields,
    };

    let preview_layout = SignablePayloadFieldPreviewLayout {
        title: Some(SignablePayloadFieldTextV2 {
            text: format!("{program_name} (IDL)"),
        }),
        subtitle: Some(SignablePayloadFieldTextV2 {
            text: String::new(),
        }),
        condensed: Some(condensed),
        expanded: Some(expanded),
    };

    Ok(AnnotatedPayloadField {
        static_annotation: None,
        dynamic_annotation: None,
        signable_payload_field: SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                label: format!("Instruction {}", context.instruction_index() + 1),
                fallback_text: format!("Program ID: {program_id}\nData: {instruction_data_hex}"),
            },
            preview_layout,
        },
    })
}

fn create_unknown_program_preview_layout(
    context: &VisualizerContext,
) -> Result<AnnotatedPayloadField, VisualSignError> {
    use visualsign::field_builders::*;

    let program_id_str = resolve_program_display(context);
    let instruction_data_hex = hex::encode(context.data());

    // Condensed view - just the essentials
    let condensed_fields = vec![create_text_field("Program", &program_id_str)?];

    // Expanded view - adds instruction data
    let expanded_fields = vec![
        create_text_field("Program ID", &program_id_str)?,
        create_text_field("Instruction Data", &instruction_data_hex)?,
    ];

    let condensed = visualsign::SignablePayloadFieldListLayout {
        fields: condensed_fields,
    };
    let expanded = visualsign::SignablePayloadFieldListLayout {
        fields: expanded_fields,
    };

    let preview_layout = SignablePayloadFieldPreviewLayout {
        title: Some(visualsign::SignablePayloadFieldTextV2 {
            text: program_id_str.clone(),
        }),
        subtitle: Some(visualsign::SignablePayloadFieldTextV2 {
            text: String::new(),
        }),
        condensed: Some(condensed),
        expanded: Some(expanded),
    };

    Ok(AnnotatedPayloadField {
        static_annotation: None,
        dynamic_annotation: None,
        signable_payload_field: SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                label: format!("Instruction {}", context.instruction_index() + 1),
                fallback_text: format!(
                    "Program ID: {program_id_str}\nData: {instruction_data_hex}"
                ),
            },
            preview_layout,
        },
    })
}

/// Try to parse instruction using the parse_instruction_with_idl function.
///
/// Returns both the upstream parsed payload and a locally-built `BTreeMap` of named
/// accounts. We deliberately do NOT write the named accounts back into
/// `parsed.named_accounts` (a `HashMap` at the FFI boundary): the rendering path needs
/// stable iteration order, so callers should iterate the returned `BTreeMap` instead.
fn try_parse_with_idl(
    context: &VisualizerContext,
    idl_registry: &crate::idl::IdlRegistry,
) -> Result<(SolanaParsedInstructionData, BTreeMap<String, String>), Box<dyn std::error::Error>> {
    let program_id = match context.program_id() {
        ProgramRef::Resolved(pk) => pk,
        ProgramRef::Unresolved { .. } => return Err("No program_id resolved".into()),
    };
    let program_id_str = program_id.to_string();
    let instruction_data = context.data();

    // Try to get the IDL for this program
    let idl = idl_registry
        .get_idl(&program_id_str)
        .ok_or("No IDL found for program")?;

    // Parse the instruction with the IDL
    let parsed: SolanaParsedInstructionData =
        parse_instruction_with_idl(instruction_data, &program_id_str, &idl)?;

    // Name the instruction's accounts against the IDL, flattening account groups
    // (composite `Accounts` structs) so members and the accounts after a group
    // land on the right addresses. Caller-supplied IDLs are the ones most likely
    // to contain groups, so pairing top-level entries by position is not safe.
    let named_accounts = idl
        .instructions
        .iter()
        .find(|inst| {
            inst.discriminator
                .as_ref()
                .is_some_and(|disc| instruction_data.get(..disc.len()) == Some(disc.as_slice()))
        })
        .map(|idl_instruction| {
            let accounts: Vec<String> = (0..context.num_accounts())
                .map(|index| resolve_account_display(context, index))
                .collect();
            name_idl_accounts(idl_instruction, &accounts).named
        })
        .unwrap_or_default();

    Ok((parsed, named_accounts))
}
