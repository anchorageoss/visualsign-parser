//! Solana intermediate output for downstream policy engines.
//!
//! This is a Borsh-serialized mirror of [`solana_parser::SolanaMetadata`]
//! shaped to match the per-instruction attributes that a downstream policy
//! engine evaluates against (account keys, program keys, transfers, and the
//! decoded instruction args). The schema is deliberately kept stable in Rust
//! so the parser and the consumer share one definition; the bytes emitted here
//! are placed verbatim into `ParsedTransactionPayload.intermediate_output`.
//!
//! Downstream consumers mirror these types and decode the bytes;
//! [`SOLANA_INTERMEDIATE_SCHEMA_VERSION`] is the first field so a shape change
//! is a single, reviewable signal that forces the mirrored decoder to update.
//!
//! Differences from `solana_parser::SolanaMetadata`:
//! - `signatures` is dropped (unsigned txs have none).
//! - `native_instruction_decoder` is added: the native decoding this build has.
//! - `max_fee_lamports` is added: the fee cap the payload renders as "Max Fee".
//! - All maps use `BTreeMap` so Borsh encoding is byte-deterministic.
//! - `program_call_args` is emitted as a canonical JSON string
//!   (`program_call_args_json`), as is each `jsonParsed` decode (`parsed_json`),
//!   because `serde_json::Value` does not implement
//!   `BorshSerialize`. Keys are alphabetized at *every* nesting level: the
//!   `serde_json::Value` tree is walked and re-keyed into sorted order, so the
//!   output is independent of `serde_json`'s `preserve_order` build feature
//!   (which is enabled transitively elsewhere in the workspace and would
//!   otherwise serialize nested objects in insertion order).

use std::collections::BTreeMap;
use std::str::FromStr;

use borsh::{BorshDeserialize, BorshSerialize};
use serde_json::Value;
use solana_message::compiled_instruction::CompiledInstruction;
use solana_message::v0::LoadedAddresses;
use solana_message::{AccountKeys, VersionedMessage};
use solana_parser::solana::idl_parser::construct_idl_records_map;
#[cfg(feature = "simulation")]
use solana_parser::solana::idl_parser::{
    create_accounts_map, find_instruction_by_discriminator_ref, parse_data_into_args,
    resolve_idl_ref,
};
use solana_parser::solana::structs::{
    self as parser, IdlParseError, IdlSource, SolanaMetadata, SolanaParsedInstructionData,
};
#[cfg(feature = "simulation")]
use solana_parser::solana::structs::{
    AccountAddress, Idl, IdlField, IdlInstruction, IdlTypeDefinitionType,
};
use solana_parser::{CustomIdlConfig, parse_transaction_with_idl_records};
use solana_pubkey::Pubkey;
use solana_transaction::versioned::VersionedTransaction;
use visualsign::canonical_json;
use visualsign::errors::VisualSignError;
use visualsign::vsptrait::TransactionParseError;

use crate::idl::IdlRegistry;

mod native_instruction_data;

use native_instruction_data::NativeDecode;

/// How an account read through a lookup table is named in `named_accounts`,
/// on the IDL path (`solana_parser`) and the native one alike.
const ADDRESS_TABLE_LOOKUP: &str = "ADDRESS_TABLE_LOOKUP";

/// Why a `Native` instruction's program cannot be decoded at all. Shared by
/// the outer and inner paths so consumers see one marker for it.
const UNSUPPORTED_NATIVE_PROGRAM: &str = "program has no native decoder";

/// Version of the `SolanaIntermediateOutput` Borsh schema. Bump on ANY change
/// to the shape below. Mirrored decoders assert this value, so a bump makes a
/// schema drift fail loudly instead of silently misparsing.
pub const SOLANA_INTERMEDIATE_SCHEMA_VERSION: u16 = 5;

/// Native decoding available in this build. This is independent of whether
/// any particular instruction is valid or supported by the decoder.
///
/// Schema v5 adds this tag immediately after the version. Mirrored consumers
/// must read it before decoding the account keys and instruction collections.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[borsh(use_discriminant = true)]
pub enum SolanaNativeInstructionDecoder {
    /// `json-parsed` is disabled; only Compute Budget uses a local decoder.
    ComputeBudgetOnly = 0,
    /// Solana's `jsonParsed` decoder and the local Compute Budget decoder.
    JsonParsed = 1,
}

const NATIVE_INSTRUCTION_DECODER: SolanaNativeInstructionDecoder = if cfg!(feature = "json-parsed")
{
    SolanaNativeInstructionDecoder::JsonParsed
} else {
    SolanaNativeInstructionDecoder::ComputeBudgetOnly
};

/// Top-level Solana intermediate output. Mirrors `solana_parser::SolanaMetadata`
/// minus `signatures`, plus `native_instruction_decoder` and `max_fee_lamports`.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaIntermediateOutput {
    /// Always [`SOLANA_INTERMEDIATE_SCHEMA_VERSION`]. First field so decoders
    /// can gate on it before reading the rest.
    pub schema_version: u16,
    /// Build capability: distinguishes an unavailable `jsonParsed` decoder
    /// from rejection of malformed instructions in `solana_json_parse_error`.
    pub native_instruction_decoder: SolanaNativeInstructionDecoder,
    pub account_keys: Vec<String>,
    pub program_keys: Vec<String>,
    pub instructions: Vec<SolanaIntermediateInstruction>,
    pub transfers: Vec<SolTransfer>,
    pub spl_transfers: Vec<SplTransfer>,
    pub recent_blockhash: String,
    pub address_table_lookups: Vec<SolanaAddressTableLookup>,
    pub simulated_instructions: Vec<SolanaSimulatedInstruction>,
    /// Why the caller's `simulated_transaction_result` could not be read.
    /// `None` means it was read or none was sent, and `simulated_instructions`
    /// is authoritative -- empty there means the simulation genuinely had no
    /// inner instructions.
    pub simulation_error: Option<SolanaSimulationError>,
    /// The fee cap the payload renders as "Max Fee": the caller's, or the parser default.
    /// The parser has already checked that the fee the transaction commits to is within it.
    pub max_fee_lamports: u64,
}

/// Why a caller-supplied `simulateTransaction` result could not be read. The
/// detail is logged at WARN; these variants are the wire contract.
///
/// Discriminants start at 1 so 0 is not a value this type can hold: a decoder
/// that renders `Option::None` as the zero value (borsh-go v0.3.1 does) can
/// then tell an absent error from `InvalidBase64`.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[borsh(use_discriminant = true)]
pub enum SolanaSimulationError {
    InvalidBase64 = 1,
    /// Usually the whole JSON-RPC envelope where the bare `result` was expected.
    InvalidJson = 2,
    /// `value.err` was set, so the trace is partial and was dropped.
    SimulationFailed = 3,
    CallerIdlRecordsUnusable = 4,
    /// An inner instruction arrived compiled. `simulateTransaction` parses inner
    /// instructions whatever the transaction encoding, so the input was not one
    /// of its results.
    CompiledInstruction = 5,
    /// An inner instruction's data was not valid base58, which the RPC never
    /// emits.
    InvalidInstructionData = 6,
    /// The parser was built without the `simulation` feature.
    SimulationUnsupported = 7,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaIntermediateInstruction {
    pub program_key: String,
    pub accounts: Vec<SolanaAccount>,
    pub instruction_data_hex: String,
    pub address_table_lookups: Vec<SolanaSingleAddressTableLookup>,
    /// The IDL decode, or for a `Native` program the native decode (empty
    /// `idl_source`). `None` when neither applies; the `*_error` fields say why.
    pub parsed_instruction_data: Option<SolanaParsedInstructionDataIo>,
    pub idl_parse_error: Option<SolanaIdlParseError>,
    /// Where `program_key` was registered, if at all -- see [`RegisteredSource`].
    pub registered_source: RegisteredSource,
    /// Solana's `jsonParsed` decode of a `Native` instruction, or the parser's
    /// own for Compute Budget. `None` for other programs or on error.
    pub solana_json_parsed_data: Option<SolanaJsonParsedInstructionDataIo>,
    /// Why a `Native` instruction has no `parsed_instruction_data`: unsupported
    /// program, decoder rejection, or an unmapped decode. `None` otherwise.
    pub solana_json_parse_error: Option<String>,
}

/// Where a program ID was recognized. Decodability is a separate question --
/// `system`, `spl_token`, `token_2022`, `compute_budget`,
/// `associated_token_account`, `stakepool` and `swig_wallet` are all registered
/// and ship no IDL -- so read `parsed_instruction_data`, `solana_json_parsed_data`,
/// `solana_rpc_parsed_data`, `idl_parse_error` and `solana_json_parse_error` for
/// that.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisteredSource {
    /// Matched `idl::builtin_programs`'s `NATIVE_PROGRAM_NAMES` list (native
    /// runtime / core SPL programs).
    Native,
    /// Matched an in-crate preset visualizer's program ID, or an IDL compiled in ahead
    /// of its preset (see `idl::builtin_programs::preset_program_ids`)
    Preset,
    /// Matched a program known only via `solana_parser::ProgramType`
    ThirdParty,
    /// Matched only via caller-provided `idl_mappings`.
    CallerSupplied,
    /// Matched none of the above; nothing was found at all.
    Unregistered,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaSimulatedInstruction {
    /// Index of the outer instruction this was invoked under. A grouping key,
    /// not a unique one: every instruction in a CPI group shares it.
    pub index: u32,
    /// `0` when the RPC omitted it. Inner instructions are CPIs, so a real
    /// value is always >= 2.
    pub stack_height: u32,
    pub program_key: String,
    /// Empty when `solana_rpc_parsed_data` is set: that response shape carries
    /// its account keys inside `parsed`, under per-program field names.
    pub accounts: Vec<String>,
    /// Empty when `solana_rpc_parsed_data` is set: the RPC consumes the
    /// instruction data to produce `parsed` and does not return it.
    pub instruction_data_hex: String,
    pub registered_source: RegisteredSource,
    /// The IDL decode, or for a `Native` program the same native decode as a
    /// top-level instruction gets. `None` when neither applies.
    pub parsed_instruction_data: Option<SolanaParsedInstructionDataIo>,
    /// The RPC's own jsonParsed decode, for the programs it returns that way.
    /// `None` for partially-decoded instructions.
    pub solana_rpc_parsed_data: Option<SolanaRpcParsedInstructionDataIo>,
    pub idl_parse_error: Option<SolanaIdlParseError>,
    /// Why a `Native` instruction has no `parsed_instruction_data`, as on
    /// [`SolanaIntermediateInstruction`]. `None` otherwise.
    pub solana_json_parse_error: Option<String>,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaAccount {
    pub account_key: String,
    pub signer: bool,
    pub writable: bool,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolTransfer {
    pub from: String,
    pub to: String,
    pub amount: String,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SplTransfer {
    pub from: String,
    pub to: String,
    pub amount: String,
    pub owner: String,
    pub signers: Vec<String>,
    pub token_mint: Option<String>,
    pub decimals: Option<String>,
    pub fee: Option<String>,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaSingleAddressTableLookup {
    pub address_table_key: String,
    pub index: i32,
    pub writable: bool,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaAddressTableLookup {
    pub address_table_key: String,
    pub writable_indexes: Vec<i32>,
    pub readonly_indexes: Vec<i32>,
}

#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaParsedInstructionDataIo {
    pub instruction_name: String,
    pub discriminator: String,
    pub named_accounts: BTreeMap<String, String>,
    /// Canonical JSON string with alphabetized keys at every nesting level.
    /// Built by recursively re-keying the `serde_json::Value` tree into sorted
    /// order, so byte-identical inputs produce byte-identical encodings
    /// regardless of `serde_json`'s `preserve_order` build feature.
    pub program_call_args_json: String,
    /// `"BuiltIn"` (with the inner program-type discriminant collapsed) or
    /// `"Custom"`. Empty when no IDL was used.
    pub idl_source: String,
    pub idl_hash: String,
}

/// The RPC's own jsonParsed decode of a simulated instruction, as returned for
/// recognized programs.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaRpcParsedInstructionDataIo {
    pub program: String,
    pub parsed_json: String,
}

/// A top-level instruction decoded by Solana's own `jsonParsed` decoder, run
/// by the parser.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub struct SolanaJsonParsedInstructionDataIo {
    /// The decoder's program name, e.g. `system`, `spl-token`.
    pub program: String,
    /// Canonical JSON, keys alphabetized at every level. `{"info":..,"type":..}`
    /// for a typed instruction; a bare string for SPL Memo.
    pub parsed_json: String,
}

/// Why IDL decode failed for an instruction, when it was attempted at all.
/// Mirrors `solana_parser::solana::structs::IdlParseError`, flattened for
/// Borsh (that upstream type carries no Borsh derive). `None` on
/// `parsed_instruction_data`/`solana_rpc_parsed_data`'s siblings means either decode
/// succeeded or no IDL was available to attempt against in the first place --
/// distinct from an attempt that ran and failed, which this type identifies.
#[derive(BorshSerialize, BorshDeserialize, Debug, Clone, PartialEq, Eq)]
pub enum SolanaIdlParseError {
    /// The instruction data could not be decoded into the IDL's argument
    /// types (e.g. an unknown enum variant in the data).
    DataParseError {
        instruction_name: String,
        error: String,
    },
    /// The accounts list could not be mapped to the IDL's named accounts.
    AccountsMapError {
        instruction_name: String,
        error: String,
    },
    /// No instruction (or, for an Anchor event CPI, no event) in the IDL
    /// matched the discriminator bytes -- the program is known, but this
    /// specific call isn't one it documents.
    DiscriminatorNotFound(String),
    /// The IDL itself could not be resolved (missing, malformed, etc.).
    IdlResolutionError(String),
}

// -- From impls --------------------------------------------------------------

impl From<&parser::SolanaAccount> for SolanaAccount {
    fn from(value: &parser::SolanaAccount) -> Self {
        Self {
            account_key: value.account_key.clone(),
            signer: value.signer,
            writable: value.writable,
        }
    }
}

impl From<&parser::SolTransfer> for SolTransfer {
    fn from(value: &parser::SolTransfer) -> Self {
        Self {
            from: value.from.clone(),
            to: value.to.clone(),
            amount: value.amount.clone(),
        }
    }
}

impl From<&parser::SplTransfer> for SplTransfer {
    fn from(value: &parser::SplTransfer) -> Self {
        Self {
            from: value.from.clone(),
            to: value.to.clone(),
            amount: value.amount.clone(),
            owner: value.owner.clone(),
            signers: value.signers.clone(),
            token_mint: value.token_mint.clone(),
            decimals: value.decimals.clone(),
            fee: value.fee.clone(),
        }
    }
}

impl From<&parser::SolanaSingleAddressTableLookup> for SolanaSingleAddressTableLookup {
    fn from(value: &parser::SolanaSingleAddressTableLookup) -> Self {
        Self {
            address_table_key: value.address_table_key.clone(),
            index: value.index,
            writable: value.writable,
        }
    }
}

impl From<&parser::SolanaAddressTableLookup> for SolanaAddressTableLookup {
    fn from(value: &parser::SolanaAddressTableLookup) -> Self {
        Self {
            address_table_key: value.address_table_key.clone(),
            writable_indexes: value.writable_indexes.clone(),
            readonly_indexes: value.readonly_indexes.clone(),
        }
    }
}

fn idl_source_string(source: &IdlSource) -> String {
    match source {
        IdlSource::BuiltIn(_) => "BuiltIn".to_string(),
        IdlSource::Preset => "Preset".to_string(),
        IdlSource::Custom => "Custom".to_string(),
    }
}

fn canonical_args_json(args: &serde_json::Map<String, Value>) -> String {
    // Canonicalized at every nesting level by the shared helper. Serializing a
    // Map<String, Value> never fails; on the off-chance it does we fall back to
    // an empty object so the surrounding borsh encoding stays well-formed.
    canonical_json::to_canonical_string(&Value::Object(args.clone()))
        .unwrap_or_else(|_| "{}".to_string())
}

impl From<&SolanaParsedInstructionData> for SolanaParsedInstructionDataIo {
    fn from(value: &SolanaParsedInstructionData) -> Self {
        let named_accounts: BTreeMap<String, String> = value
            .named_accounts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        Self {
            instruction_name: value.instruction_name.clone(),
            discriminator: value.discriminator.clone(),
            named_accounts,
            program_call_args_json: canonical_args_json(&value.program_call_args),
            idl_source: idl_source_string(&value.idl_source),
            idl_hash: value.idl_hash.clone(),
        }
    }
}

impl From<&IdlParseError> for SolanaIdlParseError {
    fn from(value: &IdlParseError) -> Self {
        match value {
            IdlParseError::DataParseError {
                instruction_name,
                error,
            } => Self::DataParseError {
                instruction_name: instruction_name.clone(),
                error: error.clone(),
            },
            IdlParseError::AccountsMapError {
                instruction_name,
                error,
            } => Self::AccountsMapError {
                instruction_name: instruction_name.clone(),
                error: error.clone(),
            },
            IdlParseError::DiscriminatorNotFound(msg) => Self::DiscriminatorNotFound(msg.clone()),
            IdlParseError::IdlResolutionError(msg) => Self::IdlResolutionError(msg.clone()),
        }
    }
}

/// Not a `From` impl: `registered_source` needs the caller IDL keys and the
/// native decode the compiled form, which `parser::SolanaInstruction` lacks.
fn build_intermediate_instruction(
    value: &parser::SolanaInstruction,
    compiled: Option<(&CompiledMessage<'_>, &CompiledInstruction)>,
    caller_idl_program_ids: &BTreeMap<String, CustomIdlConfig>,
) -> SolanaIntermediateInstruction {
    let registered_source =
        crate::idl::builtin_programs::registered_source(&value.program_key, caller_idl_program_ids);
    let idl_decode = value
        .parsed_instruction
        .as_ref()
        .map(SolanaParsedInstructionDataIo::from);
    let (solana_json_parsed_data, parsed_instruction_data, solana_json_parse_error) =
        if registered_source == RegisteredSource::Native {
            decode_native_outer(value, compiled, idl_decode)
        } else {
            (None, idl_decode, None)
        };
    SolanaIntermediateInstruction {
        program_key: value.program_key.clone(),
        accounts: value.accounts.iter().map(SolanaAccount::from).collect(),
        instruction_data_hex: value.instruction_data_hex.clone(),
        address_table_lookups: value
            .address_table_lookups
            .iter()
            .map(SolanaSingleAddressTableLookup::from)
            .collect(),
        registered_source,
        parsed_instruction_data,
        idl_parse_error: value
            .idl_parse_error
            .as_ref()
            .map(SolanaIdlParseError::from),
        solana_json_parsed_data,
        solana_json_parse_error,
    }
}

/// A `Native` top-level instruction's `jsonParsed` decode and, unless an IDL
/// decoded it, its `parsed_instruction_data`; every failure is reported.
fn decode_native_outer(
    value: &parser::SolanaInstruction,
    compiled: Option<(&CompiledMessage<'_>, &CompiledInstruction)>,
    idl_decode: Option<SolanaParsedInstructionDataIo>,
) -> (
    Option<SolanaJsonParsedInstructionDataIo>,
    Option<SolanaParsedInstructionDataIo>,
    Option<String>,
) {
    // An IDL decode already explains the instruction; no error is reported beside it.
    let unexplained = |error: String| idl_decode.is_none().then_some(error);
    let data = match visualsign::encodings::decode_hex(&value.instruction_data_hex) {
        Ok(data) => data,
        Err(e) => {
            let error = unexplained(format!("invalid instruction data hex: {e}"));
            return (None, idl_decode, error);
        }
    };
    let decoded = match run_native_decoder(value, compiled, &data) {
        Ok(decoded) => decoded,
        Err(error) => {
            let error = unexplained(error);
            return (None, idl_decode, error);
        }
    };
    let json_parsed = SolanaJsonParsedInstructionDataIo {
        program: decoded.program,
        parsed_json: decoded.parsed.to_string(),
    };
    if idl_decode.is_some() {
        return (Some(json_parsed), idl_decode, None);
    }
    let mapped =
        native_instruction_data::from_json_parsed(&value.program_key, &decoded.parsed, Some(&data));
    match mapped {
        Ok(parsed) => (Some(json_parsed), Some(parsed), None),
        Err(error) => {
            tracing::warn!(program_key = %value.program_key, %error, "native instruction decode could not be mapped");
            (Some(json_parsed), None, Some(error))
        }
    }
}

/// Runs the native decoder. With the compiled form, lookup-table accounts are
/// positioned and come out as [`ADDRESS_TABLE_LOOKUP`]; without it they fail.
fn run_native_decoder(
    value: &parser::SolanaInstruction,
    compiled: Option<(&CompiledMessage<'_>, &CompiledInstruction)>,
    data: &[u8],
) -> Result<NativeDecode, String> {
    if !native_instruction_data::is_decodable(&value.program_key) {
        tracing::debug!(program_key = %value.program_key, error = UNSUPPORTED_NATIVE_PROGRAM, "native instruction not decoded");
        return Err(UNSUPPORTED_NATIVE_PROGRAM.to_string());
    }
    let program_id = match Pubkey::from_str(&value.program_key) {
        Ok(program_id) => program_id,
        // Unreachable: every decodable program ID is a valid pubkey. Reported
        // rather than dropped all the same.
        Err(e) => return Err(format!("invalid program key: {e}")),
    };

    let decoded = match compiled {
        Some((message, instruction)) => message.decode(&program_id, instruction),
        None if !value.address_table_lookups.is_empty() => {
            let error = "instruction reads an account through an address lookup table".to_string();
            tracing::debug!(program_key = %value.program_key, %error, "native instruction not decoded");
            return Err(error);
        }
        None => {
            let accounts: Vec<String> = value
                .accounts
                .iter()
                .map(|account| account.account_key.clone())
                .collect();
            decode_rebuilt(&program_id, &accounts, data.to_vec())
        }
    };
    decoded.map_err(|error| {
        tracing::warn!(program_key = %value.program_key, %error, "native instruction could not be decoded");
        error
    })
}

/// Decodes resolved account keys plus data by rebuilding the compiled form:
/// account `i` is key `i`, and the program is the key after the last account.
fn decode_rebuilt(
    program_id: &Pubkey,
    accounts: &[String],
    data: Vec<u8>,
) -> Result<NativeDecode, String> {
    let mut keys = accounts
        .iter()
        .map(|account| {
            Pubkey::from_str(account).map_err(|e| format!("invalid account key {account}: {e}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let too_many = || {
        format!(
            "{} accounts exceed the 255 a compiled instruction can index",
            keys.len()
        )
    };
    let account_indexes = (0..keys.len())
        .map(|i| u8::try_from(i).map_err(|_| too_many()))
        .collect::<Result<Vec<_>, _>>()?;
    let program_id_index = u8::try_from(keys.len()).map_err(|_| too_many())?;
    keys.push(*program_id);
    let instruction = CompiledInstruction {
        program_id_index,
        accounts: account_indexes,
        data,
    };
    native_instruction_data::decode(program_id, &instruction, &AccountKeys::new(&keys, None))
}

/// Compiled instructions with keys the decoder can index: the static keys, then
/// one placeholder per lookup-table slot (writable first, then read-only).
struct CompiledMessage<'a> {
    instructions: &'a [CompiledInstruction],
    static_keys: &'a [Pubkey],
    placeholders: LoadedAddresses,
    /// A second, different placeholder per slot: a decode is run under both,
    /// and only the strings that differ came from a lookup-table account.
    shadow_placeholders: LoadedAddresses,
}

impl<'a> CompiledMessage<'a> {
    fn new(message: &'a VersionedMessage) -> Self {
        let (writable, readonly) = message
            .address_table_lookups()
            .unwrap_or_default()
            .iter()
            .fold((0, 0), |(writable, readonly), lookup| {
                (
                    writable + lookup.writable_indexes.len(),
                    readonly + lookup.readonly_indexes.len(),
                )
            });
        let placeholders = |set: u8| {
            let placeholder = move |slot: usize| {
                Pubkey::new_from_array(
                    solana_sha256_hasher::hashv(&[
                        b"visualsign:address-table-lookup",
                        &[set],
                        &slot.to_le_bytes(),
                    ])
                    .to_bytes(),
                )
            };
            LoadedAddresses {
                writable: (0..writable).map(placeholder).collect(),
                readonly: (writable..writable + readonly).map(placeholder).collect(),
            }
        };
        Self {
            instructions: message.instructions(),
            static_keys: message.static_account_keys(),
            placeholders: placeholders(0),
            shadow_placeholders: placeholders(1),
        }
    }

    /// Decodes with the lookup-table slots filled, then masks every value that
    /// changes when the slots are filled differently: the lookup-table accounts.
    fn decode(
        &self,
        program_id: &Pubkey,
        instruction: &CompiledInstruction,
    ) -> Result<NativeDecode, String> {
        let keys = AccountKeys::new(self.static_keys, Some(&self.placeholders));
        let mut decoded = native_instruction_data::decode(program_id, instruction, &keys)?;
        if self.placeholders.is_empty() {
            return Ok(decoded);
        }
        let shadow_keys = AccountKeys::new(self.static_keys, Some(&self.shadow_placeholders));
        let shadow = native_instruction_data::decode(program_id, instruction, &shadow_keys)?;
        mask_differences(&mut decoded.parsed, &shadow.parsed);
        Ok(decoded)
    }
}

/// Rewrites every string in `value` that differs from `shadow` to
/// [`ADDRESS_TABLE_LOOKUP`]; the two trees have the same shape.
fn mask_differences(value: &mut Value, shadow: &Value) {
    match (value, shadow) {
        (Value::String(key), Value::String(other)) if key != other => {
            *key = ADDRESS_TABLE_LOOKUP.to_string();
        }
        (Value::Object(map), Value::Object(other)) => {
            for (name, item) in map.iter_mut() {
                if let Some(counterpart) = other.get(name) {
                    mask_differences(item, counterpart);
                }
            }
        }
        (Value::Array(items), Value::Array(other)) => {
            for (item, counterpart) in items.iter_mut().zip(other) {
                mask_differences(item, counterpart);
            }
        }
        _ => {}
    }
}

/// Decodes a `Native` inner instruction the RPC returned with its data and
/// accounts, through the same decoder and mapping as the top-level path.
#[cfg(feature = "simulation")]
fn decode_native_inner(
    program_id: &str,
    accounts: &[String],
    data: &[u8],
) -> Result<SolanaParsedInstructionDataIo, String> {
    if !native_instruction_data::is_decodable(program_id) {
        return Err(UNSUPPORTED_NATIVE_PROGRAM.to_string());
    }
    let program = Pubkey::from_str(program_id).map_err(|e| format!("invalid program key: {e}"))?;
    let decoded = decode_rebuilt(&program, accounts, data.to_vec())?;
    native_instruction_data::from_json_parsed(program_id, &decoded.parsed, Some(data))
}

/// Unmarshals the raw `simulateTransaction` RPC bytes and IDL-decodes every inner
/// instruction across all groups in one pass, returning a flat, borsh-ready list.
///
/// On any problem the list comes back empty with a [`SolanaSimulationError`]
/// saying why, so "we could not read this" stays distinguishable from "there was
/// nothing to find". A simulation with no `innerInstructions` is the latter.
#[cfg(feature = "simulation")]
pub(crate) fn parse_and_decode_simulated_instructions(
    raw_json: &[u8],
    idl_registry: &IdlRegistry,
) -> (
    Vec<SolanaSimulatedInstruction>,
    Option<SolanaSimulationError>,
) {
    let response: solana_rpc_client_types::response::Response<
        solana_rpc_client_types::response::RpcSimulateTransactionResult,
    > = match serde_json::from_slice(raw_json) {
        Ok(response) => response,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "simulated_transaction_result is not a simulateTransaction result"
            );
            return (Vec::new(), Some(SolanaSimulationError::InvalidJson));
        }
    };

    if let Some(err) = &response.value.err {
        tracing::warn!(
            error = ?err,
            "simulated transaction reverted; dropping its partial inner-instruction trace"
        );
        return (Vec::new(), Some(SolanaSimulationError::SimulationFailed));
    }

    let Some(inner_instructions) = response.value.inner_instructions else {
        return (Vec::new(), None);
    };
    decode_inner_instructions(inner_instructions, idl_registry)
}

/// Without the `simulation` feature a supplied simulation cannot be read.
#[cfg(not(feature = "simulation"))]
pub(crate) fn parse_and_decode_simulated_instructions(
    _raw_json: &[u8],
    _idl_registry: &IdlRegistry,
) -> (
    Vec<SolanaSimulatedInstruction>,
    Option<SolanaSimulationError>,
) {
    tracing::warn!("simulated_transaction_result supplied but the `simulation` feature is off");
    (
        Vec::new(),
        Some(SolanaSimulationError::SimulationUnsupported),
    )
}

/// Builds one [`SolanaSimulatedInstruction`] per inner instruction across every
/// outer instruction's `UiInnerInstructions` entry, from the raw `simulateTransaction`
/// RPC shape
#[cfg(feature = "simulation")]
fn decode_inner_instructions(
    inner_instructions: Vec<solana_transaction_status::UiInnerInstructions>,
    idl_registry: &IdlRegistry,
) -> (
    Vec<SolanaSimulatedInstruction>,
    Option<SolanaSimulationError>,
) {
    use solana_transaction_status::{UiInstruction, UiParsedInstruction};

    let configs = idl_registry.get_all_configs();
    // Caller records only. Presets come from the process-wide cache and the
    // builtins from `solana_parser`'s own; `lookup_idl_record` layers the three
    // per program rather than merging them into one map, so neither the ~2.0 MB
    // of preset IDLs nor the builtins are cloned per request.
    //
    // Defensive: the static path rejects the request over the same records
    // before this runs.
    let Some(caller_records) = caller_idl_records(configs) else {
        tracing::warn!("caller-supplied IDLs could not be built into records");
        return (
            Vec::new(),
            Some(SolanaSimulationError::CallerIdlRecordsUnusable),
        );
    };

    let mut simulated_instructions = Vec::new();

    for entry in inner_instructions {
        let outer_index = u32::from(entry.index);

        for ui_instruction in entry.instructions {
            let UiInstruction::Parsed(parsed) = ui_instruction else {
                tracing::warn!(
                    "unexpected compiled inner instruction in simulated_transaction_result; \
                     simulateTransaction does not return this shape"
                );
                return (Vec::new(), Some(SolanaSimulationError::CompiledInstruction));
            };

            match parsed {
                UiParsedInstruction::PartiallyDecoded(decoded) => {
                    let accounts = decoded.accounts;
                    let Ok(data) = bs58::decode(&decoded.data).into_vec() else {
                        tracing::warn!(
                            program_id = %decoded.program_id,
                            "inner instruction data is not valid base58"
                        );
                        return (
                            Vec::new(),
                            Some(SolanaSimulationError::InvalidInstructionData),
                        );
                    };
                    let (parsed_instruction_data, idl_parse_error) =
                        parse_partially_decoded_instruction_idl(
                            &decoded.program_id,
                            &decoded.data,
                            &accounts,
                            &caller_records,
                        );
                    let registered_source = crate::idl::builtin_programs::registered_source(
                        &decoded.program_id,
                        configs,
                    );
                    // An IDL decode wins when one exists, as on the top-level path.
                    let (parsed_instruction_data, solana_json_parse_error) = if registered_source
                        == RegisteredSource::Native
                        && parsed_instruction_data.is_none()
                    {
                        match decode_native_inner(&decoded.program_id, &accounts, &data) {
                            Ok(parsed) => (Some(parsed), None),
                            Err(error) => {
                                tracing::warn!(
                                    program_id = %decoded.program_id,
                                    %error,
                                    "native inner instruction could not be decoded"
                                );
                                (None, Some(error))
                            }
                        }
                    } else {
                        (parsed_instruction_data, None)
                    };

                    simulated_instructions.push(SolanaSimulatedInstruction {
                        index: outer_index,
                        stack_height: decoded.stack_height.unwrap_or(0),
                        program_key: decoded.program_id,
                        accounts,
                        instruction_data_hex: hex::encode(&data),
                        registered_source,
                        parsed_instruction_data,
                        solana_rpc_parsed_data: None,
                        idl_parse_error,
                        solana_json_parse_error,
                    });
                }
                UiParsedInstruction::Parsed(rpc_parsed) => {
                    let parsed = canonical_json::canonicalize(&rpc_parsed.parsed);
                    let parsed_json = parsed.to_string();
                    let program = rpc_parsed.program.clone();
                    let registered_source = crate::idl::builtin_programs::registered_source(
                        &rpc_parsed.program_id,
                        configs,
                    );
                    // No instruction data to check against: the RPC consumed it.
                    let (parsed_instruction_data, solana_json_parse_error) =
                        if registered_source == RegisteredSource::Native {
                            match native_instruction_data::from_json_parsed(
                                &rpc_parsed.program_id,
                                &parsed,
                                None,
                            ) {
                                Ok(parsed) => (Some(parsed), None),
                                Err(error) => {
                                    tracing::warn!(
                                        program_id = %rpc_parsed.program_id,
                                        %error,
                                        "RPC-parsed inner instruction could not be mapped"
                                    );
                                    (None, Some(error))
                                }
                            }
                        } else {
                            (None, None)
                        };

                    simulated_instructions.push(SolanaSimulatedInstruction {
                        index: outer_index,
                        stack_height: rpc_parsed.stack_height.unwrap_or(0),
                        program_key: rpc_parsed.program_id,
                        accounts: Vec::new(),
                        instruction_data_hex: String::new(),
                        registered_source,
                        parsed_instruction_data,
                        solana_rpc_parsed_data: Some(SolanaRpcParsedInstructionDataIo {
                            program,
                            parsed_json,
                        }),
                        idl_parse_error: None,
                        solana_json_parse_error,
                    });
                }
            }
        }
    }

    (simulated_instructions, None)
}

/// Resolves one program's `IdlRecord` across the three sources, in the same
/// precedence order the old single merged map encoded: a caller-supplied record
/// wins, then a preset, then a `solana_parser` builtin.
///
/// Layered rather than merged so the preset records (~2.0 MB) and the builtins
/// are borrowed from their process-wide caches instead of being cloned into a
/// fresh map on every request.
#[cfg(feature = "simulation")]
fn lookup_idl_record<'a>(
    program_id: &str,
    caller_records: &'a BTreeMap<String, solana_parser::solana::structs::IdlRecord>,
) -> Option<&'a solana_parser::solana::structs::IdlRecord> {
    if let Some(record) = caller_records.get(program_id) {
        return Some(record);
    }
    if let Some(record) = crate::idl::builtin_programs::preset_idl_record(program_id) {
        return Some(record);
    }
    builtin_idl_records().get(program_id)
}

/// Builds `IdlRecord`s for the caller-supplied IDLs alone.
///
/// `construct_idl_records_map` always prepends `solana_parser`'s builtins, so
/// the builtin entries it returns are dropped here -- [`builtin_idl_records`]
/// already holds them, cached. `None` signals that a caller IDL failed to parse.
#[allow(clippy::disallowed_types)]
fn caller_idl_records(
    configs: &BTreeMap<String, CustomIdlConfig>,
) -> Option<BTreeMap<String, solana_parser::solana::structs::IdlRecord>> {
    if configs.is_empty() {
        return Some(BTreeMap::new());
    }
    let records = construct_idl_records_map(Some(
        configs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    ))
    .ok()?;
    Some(
        records
            .into_iter()
            .filter(|(program_id, _)| configs.contains_key(program_id))
            .collect(),
    )
}

/// The `IdlRecord` map for one request: builtins and presets from their
/// process-wide caches, caller-supplied IDLs layered on top.
///
/// `solana_parser::parse_transaction_with_idl_records` takes the map by value,
/// so the static path has to materialize one. It only ever looks a record up
/// by an instruction's program id, so when the message decodes only the
/// records for the programs its instructions invoke are cloned. Cloning every
/// cached record (each with its parsed `Idl` and IDL JSON) and dropping them
/// again was most of the per-request cost of the intermediate output. If the
/// message doesn't decode here, every record is passed, as before.
///
/// The filter is complete because a program id is always a static account key:
/// Solana's v0 sanitize rejects a `program_id_index` loaded from a lookup table
/// (`solana-message`, `VersionedMessage::sanitize`), and `solana_parser`
/// re-checks the same bound before any IDL lookup. `versioned_message` does not
/// call `sanitize`, so on this path it is `solana_parser`'s check that holds.
/// `build_idl_record_map_*` tests pin both branches.
///
/// Precedence matches [`lookup_idl_record`]: caller, then preset, then builtin.
#[allow(clippy::disallowed_types)]
fn build_idl_record_map(
    caller_records: &BTreeMap<String, solana_parser::solana::structs::IdlRecord>,
    message: Option<&VersionedMessage>,
) -> std::collections::HashMap<String, solana_parser::solana::structs::IdlRecord> {
    let wanted: Option<std::collections::BTreeSet<String>> = message.map(|message| {
        let keys = message.static_account_keys();
        message
            .instructions()
            .iter()
            .filter_map(|ix| keys.get(usize::from(ix.program_id_index)))
            .map(ToString::to_string)
            .collect()
    });
    let is_wanted =
        |program_id: &String| wanted.as_ref().is_none_or(|keys| keys.contains(program_id));

    let mut records = std::collections::HashMap::new();
    for (program_id, record) in builtin_idl_records() {
        if is_wanted(program_id) {
            records.insert(program_id.clone(), record.clone());
        }
    }
    let preset_ids: Vec<&str> = match wanted.as_ref() {
        Some(keys) => keys.iter().map(String::as_str).collect(),
        None => crate::idl::builtin_programs::preset_idl_program_ids().collect(),
    };
    for program_id in preset_ids {
        if let Some(record) = crate::idl::builtin_programs::preset_idl_record(program_id) {
            records.insert(program_id.to_string(), record.clone());
        }
    }
    for (program_id, record) in caller_records {
        if is_wanted(program_id) {
            records.insert(program_id.clone(), record.clone());
        }
    }
    records
}

/// `solana_parser`'s own builtin records, built once per process.
///
/// `construct_custom_idl_records_map` takes no arguments and returns the same
/// 21 records every call, so there is nothing per-request about it.
fn builtin_idl_records() -> &'static BTreeMap<String, solana_parser::solana::structs::IdlRecord> {
    static BUILTIN_IDL_RECORDS: std::sync::OnceLock<
        BTreeMap<String, solana_parser::solana::structs::IdlRecord>,
    > = std::sync::OnceLock::new();
    BUILTIN_IDL_RECORDS.get_or_init(|| {
        solana_parser::construct_custom_idl_records_map()
            .map(|records| records.into_iter().collect())
            .unwrap_or_default()
    })
}

/// Prefix of every Anchor `emit_cpi!` self-call: `sha256("anchor:event")[..8]` as a
/// little-endian u64. `event discriminator ++ borsh(event)` follows it.
#[cfg(feature = "simulation")]
const ANCHOR_EVENT_CPI_SENTINEL: [u8; 8] = [0xe4, 0x45, 0xa5, 0x2e, 0x51, 0xcb, 0x9a, 0x1d];

/// `solana_parser::Idl` drops `events`, so they are re-read from the raw IDL JSON.
/// TODO: add `events` to `solana_parser::Idl` upstream and drop this re-parse.
#[derive(serde::Deserialize)]
#[cfg(feature = "simulation")]
struct IdlEvent {
    name: String,
    /// Absent in legacy (pre-Anchor 0.30) IDLs, which derive it from the name.
    #[serde(default)]
    discriminator: Vec<u8>,
    /// Inline in legacy IDLs; modern IDLs keep them in a same-named `types` struct.
    #[serde(default)]
    fields: Option<Vec<IdlField>>,
}

#[cfg(feature = "simulation")]
impl IdlEvent {
    /// Anchor derives an omitted event discriminator as `sha256("event:<name>")[..8]`.
    fn resolved_discriminator(&self) -> Vec<u8> {
        if !self.discriminator.is_empty() {
            return self.discriminator.clone();
        }
        let seed = format!("event:{}", self.name);
        let hash = solana_sha256_hasher::hash(seed.as_bytes()).to_bytes();
        hash[..8].to_vec()
    }
}

#[derive(serde::Deserialize)]
#[cfg(feature = "simulation")]
struct IdlEvents {
    #[serde(default)]
    events: Vec<IdlEvent>,
}

/// Decodes the `event discriminator ++ borsh(event)` payload that follows the sentinel.
/// Matched by discriminator in `events`; fields are inline or in a same-named `types` struct.
#[cfg(feature = "simulation")]
fn parse_anchor_event_cpi(
    event_data: &[u8],
    idl: &Idl,
    idl_json: Option<&str>,
    idl_hash: &str,
    idl_source: &IdlSource,
) -> Result<SolanaParsedInstructionDataIo, SolanaIdlParseError> {
    let idl_json = idl_json.ok_or_else(|| {
        SolanaIdlParseError::IdlResolutionError("IDL JSON is not available".to_string())
    })?;
    let events: IdlEvents = serde_json::from_str(idl_json).map_err(|e| {
        SolanaIdlParseError::IdlResolutionError(format!("IDL events are malformed: {e}"))
    })?;
    // Anchor 0.31+ permits custom-length event discriminators, so match by each one's length.
    let event = events
        .events
        .into_iter()
        .find(|event| event_data.starts_with(&event.resolved_discriminator()))
        .ok_or_else(|| {
            SolanaIdlParseError::DiscriminatorNotFound(format!(
                "no matching event discriminator found for anchor event cpi data: {:?}",
                hex::encode(event_data)
            ))
        })?;
    let discriminator = event.resolved_discriminator();
    let fields = match event.fields {
        Some(fields) => fields,
        None => idl
            .types
            .iter()
            .find(|type_def| type_def.name == event.name)
            .and_then(|type_def| match &type_def.r#type {
                IdlTypeDefinitionType::Struct { fields } => Some(fields.clone()),
                _ => None,
            })
            .ok_or_else(|| SolanaIdlParseError::DataParseError {
                instruction_name: event.name.clone(),
                error: "event has no struct type in IDL".to_string(),
            })?,
    };
    // Shaped as an instruction to reuse the borsh args decoder; events have no accounts.
    let instruction = IdlInstruction {
        name: event.name,
        discriminator: Some(discriminator.clone()),
        accounts: Vec::new(),
        args: fields,
    };
    let args = parse_data_into_args(event_data, &instruction, idl).map_err(|e| {
        SolanaIdlParseError::DataParseError {
            instruction_name: instruction.name.clone(),
            error: e.to_string(),
        }
    })?;
    Ok(SolanaParsedInstructionDataIo {
        instruction_name: instruction.name,
        discriminator: hex::encode(discriminator),
        named_accounts: BTreeMap::new(),
        program_call_args_json: canonical_args_json(&args),
        idl_source: idl_source_string(idl_source),
        idl_hash: idl_hash.to_string(),
    })
}

/// The raw JSON of the IDL a record resolved to, for the `events` that
/// `solana_parser::Idl` drops. Preset records don't keep their JSON on the
/// heap, so theirs comes from the binary; built-in IDLs are embedded too.
fn resolved_idl_json<'a>(
    idl_record: &'a solana_parser::solana::structs::IdlRecord,
    idl_source: &IdlSource,
) -> Option<&'a str> {
    match idl_source {
        IdlSource::BuiltIn(program_type) => Some(program_type.idl_json()),
        _ => idl_record
            .custom_idl_json
            .as_deref()
            .or_else(|| crate::idl::builtin_programs::preset_idl_json(&idl_record.program_id)),
    }
}

/// IDL-decodes one `PartiallyDecoded` instruction's raw data, using the exact same
/// resolution chain the top-level static decoder's private `parse_idl` uses internally.
/// The record is resolved by [`lookup_idl_record`], mirroring `parse_idl`'s
/// `custom_idls.get(program_key)`. Returns `(None, None)` when `program_id` has
/// no `IdlRecord` at all -- nothing was available to attempt against, distinct
/// from an attempt that ran and failed (`(None, Some(err))`).
#[cfg(feature = "simulation")]
fn parse_partially_decoded_instruction_idl(
    program_id: &str,
    data_base58: &str,
    accounts: &[String],
    caller_records: &BTreeMap<String, solana_parser::solana::structs::IdlRecord>,
) -> (
    Option<SolanaParsedInstructionDataIo>,
    Option<SolanaIdlParseError>,
) {
    let Some(idl_record) = lookup_idl_record(program_id, caller_records) else {
        return (None, None);
    };
    let (idl, idl_hash, idl_source) = match resolve_idl_ref(idl_record, program_id) {
        Ok(v) => v,
        Err(e) => {
            return (
                None,
                Some(SolanaIdlParseError::IdlResolutionError(e.to_string())),
            );
        }
    };
    // A malformed base58 payload isn't an IDL-resolution problem (the IDL
    // resolved fine); treat it as "no instruction could be matched" since
    // there's no byte data to check a discriminator against.
    let Ok(data) = bs58::decode(data_base58).into_vec() else {
        return (
            None,
            Some(SolanaIdlParseError::DiscriminatorNotFound(
                "instruction data is not valid base58".to_string(),
            )),
        );
    };
    let instruction = match find_instruction_by_discriminator_ref(&data, &idl.instructions) {
        Ok(v) => v,
        Err(e) => {
            // Anchor event CPIs match no `instructions` entry; decode against `events`.
            let Some(event_data) = data.strip_prefix(ANCHOR_EVENT_CPI_SENTINEL.as_slice()) else {
                return (
                    None,
                    Some(SolanaIdlParseError::DiscriminatorNotFound(e.to_string())),
                );
            };
            return match parse_anchor_event_cpi(
                event_data,
                idl,
                resolved_idl_json(idl_record, &idl_source),
                &idl_hash,
                &idl_source,
            ) {
                Ok(parsed) => (Some(parsed), None),
                Err(err) => (None, Some(err)),
            };
        }
    };
    let program_call_args = match parse_data_into_args(&data, instruction, idl) {
        Ok(v) => v,
        Err(e) => {
            return (
                None,
                Some(SolanaIdlParseError::DataParseError {
                    instruction_name: instruction.name.clone(),
                    error: e.to_string(),
                }),
            );
        }
    };
    // signer/writable are unavailable for a simulated PartiallyDecoded
    // instruction; create_accounts_map only reads the account key (via
    // AccountAddress's Display impl), so the flags below are unused filler
    // required only by parser::SolanaAccount's shape.
    let account_addresses: Vec<AccountAddress> = accounts
        .iter()
        .map(|account_key| {
            AccountAddress::Static(parser::SolanaAccount {
                account_key: account_key.clone(),
                signer: false,
                writable: false,
            })
        })
        .collect();
    let named_accounts = match create_accounts_map(&account_addresses, instruction) {
        Ok(v) => v,
        Err(e) => {
            return (
                None,
                Some(SolanaIdlParseError::AccountsMapError {
                    instruction_name: instruction.name.clone(),
                    error: e.to_string(),
                }),
            );
        }
    };
    let Some(discriminator) = instruction.discriminator.clone() else {
        // We only reach here after matching by discriminator above, so this
        // is unreachable in practice; report it the same way solana_parser's
        // own parse_idl does for the analogous case.
        return (
            None,
            Some(SolanaIdlParseError::DiscriminatorNotFound(
                "matched instruction has no discriminator".to_string(),
            )),
        );
    };

    (
        Some(SolanaParsedInstructionDataIo {
            instruction_name: instruction.name.clone(),
            discriminator: hex::encode(discriminator),
            named_accounts: named_accounts.into_iter().collect(),
            program_call_args_json: canonical_args_json(&program_call_args),
            idl_source: idl_source_string(&idl_source),
            idl_hash: idl_hash.into_owned(),
        }),
        None,
    )
}

/// Builds a [`SolanaIntermediateOutput`] from `solana_parser`'s own top-level
/// decode output. Not a `From` impl because `registered_source` on each
/// instruction needs `caller_idl_program_ids` (the keys of
/// `IdlRegistry::get_all_configs()`), which `SolanaMetadata` doesn't carry.
/// `message` is the compiled form for the native decode; it must line up with
/// `value.instructions` one-to-one and is dropped otherwise.
pub(crate) fn build_intermediate_output(
    value: &SolanaMetadata,
    message: Option<&VersionedMessage>,
    caller_idl_program_ids: &BTreeMap<String, CustomIdlConfig>,
    max_fee_lamports: u64,
) -> SolanaIntermediateOutput {
    let compiled = message
        .map(CompiledMessage::new)
        .filter(|compiled| compiled.instructions.len() == value.instructions.len());
    SolanaIntermediateOutput {
        schema_version: SOLANA_INTERMEDIATE_SCHEMA_VERSION,
        native_instruction_decoder: NATIVE_INSTRUCTION_DECODER,
        account_keys: value.account_keys.clone(),
        program_keys: value.program_keys.clone(),
        instructions: value
            .instructions
            .iter()
            .enumerate()
            .map(|(i, instruction)| {
                let compiled_instruction = compiled
                    .as_ref()
                    .and_then(|message| Some((message, message.instructions.get(i)?)));
                build_intermediate_instruction(
                    instruction,
                    compiled_instruction,
                    caller_idl_program_ids,
                )
            })
            .collect(),
        transfers: value.transfers.iter().map(SolTransfer::from).collect(),
        spl_transfers: value.spl_transfers.iter().map(SplTransfer::from).collect(),
        recent_blockhash: value.recent_blockhash.clone(),
        address_table_lookups: value
            .address_table_lookups
            .iter()
            .map(SolanaAddressTableLookup::from)
            .collect(),
        simulated_instructions: Vec::new(),
        simulation_error: None,
        max_fee_lamports,
    }
}

// -- Extraction --------------------------------------------------------------

/// Parse the transaction once via `solana_parser::parse_transaction_with_idl_records`
/// and return the structured metadata.
///
/// This is the single structured decode of the transaction. The
/// human-readable `SignablePayload`'s transfer fields and the Borsh-friendly
/// [`SolanaIntermediateOutput`] are both derived from the value returned
/// here, so those two cannot diverge by decoding the same bytes twice.
/// Instruction-level rendering is not yet a projection of this value (see
/// `core/visualsign.rs`).
///
/// The intermediate is *not* a pure function of this value: [`build_intermediate_output`]
/// also takes the caller-IDL program ids, because each instruction's
/// `registered_source` records whether its program had a registered IDL --
/// something `SolanaMetadata` does not carry. So the property is one decode
/// feeding both views, with the intermediate carrying registry-derived
/// provenance the rendered payload does not.
///
/// `raw_message_hex` is the hex-encoded serialized message (or full
/// transaction); `full_transaction` toggles which form is being passed in,
/// matching `solana_parser`'s API.
///
/// `pub(crate)` (not `pub`) because it takes the crate-private `IdlRegistry`;
/// the schema types above are `pub` so external consumers can still decode the
/// emitted bytes.
// `disallowed_types`: the `solana_parser::parse_transaction_with_idl_records`
// API requires a `HashMap` for its record argument. We build one only as a
// transient adapter from the deterministic `BTreeMap` caches; it never feeds
// serialized output, so determinism is unaffected.
#[allow(clippy::disallowed_types)]
pub(crate) fn parse_solana_metadata(
    raw_message_hex: &str,
    full_transaction: bool,
    idl_registry: &IdlRegistry,
) -> Result<SolanaMetadata, VisualSignError> {
    let configs = idl_registry.get_all_configs();
    let caller_records = caller_idl_records(configs).ok_or_else(|| {
        VisualSignError::ParseError(TransactionParseError::DecodeError(
            "Failed to build IDL records from caller-supplied IDLs".to_string(),
        ))
    })?;

    let message = versioned_message(raw_message_hex, full_transaction);
    let response = parse_transaction_with_idl_records(
        raw_message_hex.to_string(),
        full_transaction,
        build_idl_record_map(&caller_records, message.as_ref()),
    )
    .map_err(|e| {
        VisualSignError::ParseError(TransactionParseError::DecodeError(format!(
            "Failed to parse transaction for intermediate output: {e}"
        )))
    })?;

    response
        .solana_parsed_transaction
        .payload
        .and_then(|p| p.transaction_metadata)
        .ok_or_else(|| {
            VisualSignError::ParseError(TransactionParseError::DecodeError(
                "solana_parser returned no transaction_metadata".to_string(),
            ))
        })
}

/// Parse a transaction and project it into the Borsh-friendly intermediate
/// output.
///
/// Thin wrapper over [`parse_solana_metadata`]; prefer calling that directly
/// and projecting when the caller also needs the metadata for rendering, so the
/// transaction is decoded exactly once.
pub(crate) fn extract_solana_intermediate_output(
    raw_message_hex: &str,
    full_transaction: bool,
    idl_registry: &IdlRegistry,
    max_fee_lamports: u64,
) -> Result<SolanaIntermediateOutput, VisualSignError> {
    let metadata = parse_solana_metadata(raw_message_hex, full_transaction, idl_registry)?;
    let message = versioned_message(raw_message_hex, full_transaction);
    Ok(build_intermediate_output(
        &metadata,
        message.as_ref(),
        idl_registry.get_all_configs(),
        max_fee_lamports,
    ))
}

/// The message in compiled form, best-effort: on a miss the native decode
/// falls back to the static accounts.
pub(crate) fn versioned_message(raw_hex: &str, full_transaction: bool) -> Option<VersionedMessage> {
    let bytes = visualsign::encodings::decode_hex(raw_hex).ok()?;
    if full_transaction {
        bincode::deserialize::<VersionedTransaction>(&bytes)
            .ok()
            .map(|transaction| transaction.message)
    } else {
        bincode::deserialize::<VersionedMessage>(&bytes).ok()
    }
}

// These assert the jsonParsed and simulation decodes.
#[cfg(all(test, feature = "simulation"))]
// `disallowed_types`: the upstream `SolanaParsedInstructionData.named_accounts`
// is a `HashMap`, so tests that build a fixture value must construct one.
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::disallowed_types
)]
mod tests {
    use super::native_instruction_data::SOLANA_JSON_PARSED_PROGRAMS;
    use super::*;
    use base64::Engine;
    use serde_json::json;
    use solana_message::{MessageHeader, v0};
    use solana_parser::solana::structs::{IdlRecord, ProgramType};
    use std::collections::HashMap;

    fn args_map(values: &[(&str, Value)]) -> serde_json::Map<String, Value> {
        values
            .iter()
            .map(|(k, v)| ((*k).to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn canonical_args_json_alphabetizes_keys() {
        let map_a = args_map(&[("zeta", json!(1)), ("alpha", json!(2))]);
        let map_b = args_map(&[("alpha", json!(2)), ("zeta", json!(1))]);
        // Different insertion order should produce identical canonical JSON.
        assert_eq!(canonical_args_json(&map_a), canonical_args_json(&map_b));
        assert!(
            canonical_args_json(&map_a).find("alpha").unwrap()
                < canonical_args_json(&map_a).find("zeta").unwrap()
        );
    }

    #[test]
    fn canonical_args_json_alphabetizes_nested_keys() {
        // Same content, different insertion order at the top level, inside a
        // nested object, and inside an object that is an array element. With
        // `preserve_order` enabled transitively in the workspace, serde_json
        // serializes nested objects in insertion order, so a top-level-only
        // sort would let nested insertion order leak through and the two
        // encodings would differ. Recursive canonicalization must make them
        // byte-identical.
        let map_a = args_map(&[
            ("zeta", json!({"nzeta": 1, "nalpha": 2})),
            ("alpha", json!([{"bzeta": 3, "balpha": 4}])),
        ]);
        let map_b = args_map(&[
            ("alpha", json!([{"balpha": 4, "bzeta": 3}])),
            ("zeta", json!({"nalpha": 2, "nzeta": 1})),
        ]);
        let canonical_a = canonical_args_json(&map_a);
        let canonical_b = canonical_args_json(&map_b);
        assert_eq!(
            canonical_a, canonical_b,
            "nested insertion order must not affect canonical output"
        );

        // The canonical form must have keys in sorted order at every level.
        // Parse it back and walk key order (works whether or not
        // `preserve_order` is active: the serialized string is sorted, so the
        // parsed Map is sorted by insertion/BTree either way).
        let parsed: serde_json::Value =
            serde_json::from_str(&canonical_a).expect("canonical output is valid JSON");
        let top = parsed.as_object().expect("top-level is an object");
        let top_keys: Vec<&String> = top.keys().collect();
        assert_eq!(top_keys, vec!["alpha", "zeta"]);

        let zeta_obj = top.get("zeta").unwrap().as_object().unwrap();
        let zeta_keys: Vec<&String> = zeta_obj.keys().collect();
        assert_eq!(zeta_keys, vec!["nalpha", "nzeta"]);

        let alpha_arr = top.get("alpha").unwrap().as_array().unwrap();
        let arr_obj = alpha_arr[0].as_object().unwrap();
        let arr_keys: Vec<&String> = arr_obj.keys().collect();
        assert_eq!(arr_keys, vec!["balpha", "bzeta"]);
    }

    #[test]
    fn idl_source_string_is_stable() {
        assert_eq!(
            idl_source_string(&IdlSource::BuiltIn(ProgramType::Jupiter)),
            "BuiltIn"
        );
        assert_eq!(idl_source_string(&IdlSource::Preset), "Preset");
        assert_eq!(idl_source_string(&IdlSource::Custom), "Custom");
    }

    #[test]
    fn parsed_instruction_data_io_round_trip() {
        let mut named = HashMap::new();
        named.insert("mint".to_string(), "Mint11111111111111".to_string());
        named.insert("authority".to_string(), "Auth1111111111111".to_string());

        let upstream = SolanaParsedInstructionData {
            instruction_name: "transfer".to_string(),
            discriminator: "deadbeef".to_string(),
            named_accounts: named,
            program_call_args: args_map(&[("amount", json!(42)), ("recipient", json!("abc"))]),
            idl_source: IdlSource::Custom,
            idl_hash: "cafebabe".to_string(),
        };

        let io = SolanaParsedInstructionDataIo::from(&upstream);
        let bytes = borsh::to_vec(&io).expect("borsh serializes");
        let recovered: SolanaParsedInstructionDataIo =
            borsh::from_slice(&bytes).expect("borsh deserializes");
        assert_eq!(io, recovered);
        // BTreeMap-deterministic key ordering on `named_accounts`.
        let keys: Vec<_> = io.named_accounts.keys().cloned().collect();
        assert_eq!(keys, vec!["authority".to_string(), "mint".to_string()]);
        // Args JSON is alphabetized.
        assert_eq!(
            io.program_call_args_json,
            r#"{"amount":42,"recipient":"abc"}"#
        );
        assert_eq!(io.idl_source, "Custom");
    }

    #[test]
    fn unreadable_simulation_is_distinguishable_from_an_empty_one() {
        let empty =
            br#"{"context":{"slot":1},"value":{"err":null,"logs":[],"innerInstructions":[]}}"#;
        let (instructions, error) =
            parse_and_decode_simulated_instructions(empty, &IdlRegistry::new());
        assert!(instructions.is_empty());
        assert!(error.is_none(), "genuinely empty carries no error");

        let (instructions, error) =
            parse_and_decode_simulated_instructions(b"not-json", &IdlRegistry::new());
        assert!(instructions.is_empty());
        assert_eq!(error, Some(SolanaSimulationError::InvalidJson));
    }

    #[test]
    fn full_jsonrpc_envelope_reports_invalid_json() {
        let envelope = br#"{"jsonrpc":"2.0","id":1,"result":{"context":{"slot":1},"value":{"err":null,"innerInstructions":[]}}}"#;
        let (instructions, error) =
            parse_and_decode_simulated_instructions(envelope, &IdlRegistry::new());
        assert!(instructions.is_empty());
        assert_eq!(error, Some(SolanaSimulationError::InvalidJson));
    }

    #[test]
    fn reverted_simulation_drops_its_partial_trace() {
        let reverted = br#"{"context":{"slot":1},"value":{"err":{"InstructionError":[3,{"Custom":6001}]},"logs":[],"innerInstructions":[{"index":0,"instructions":[{"accounts":["D8cy77BBepLMngZx6ZukaTff5hCt1HrWyKk3Hnd9oitf"],"data":"3Bxs","programId":"QuaNtZsgYRe5Z9Bk4LZ4cTD9tbkVoyCNf1R2BN9bBDv","stackHeight":2}]}]}}"#;
        let (instructions, error) =
            parse_and_decode_simulated_instructions(reverted, &IdlRegistry::new());
        assert!(
            instructions.is_empty(),
            "a partial trace must not attach as a complete one"
        );
        assert_eq!(error, Some(SolanaSimulationError::SimulationFailed));
    }

    #[test]
    fn compiled_inner_instruction_is_rejected() {
        let compiled = br#"{"context":{"slot":1},"value":{"err":null,"innerInstructions":[{"index":0,"instructions":[{"programIdIndex":4,"accounts":[1,2],"data":"3Bxs","stackHeight":2}]}]}}"#;
        let (instructions, error) =
            parse_and_decode_simulated_instructions(compiled, &IdlRegistry::new());
        assert!(instructions.is_empty());
        assert_eq!(error, Some(SolanaSimulationError::CompiledInstruction));
    }

    #[test]
    fn simulation_error_round_trips_through_borsh() {
        for (error, tag) in [
            (SolanaSimulationError::InvalidBase64, 1u8),
            (SolanaSimulationError::InvalidJson, 2),
            (SolanaSimulationError::SimulationFailed, 3),
            (SolanaSimulationError::CallerIdlRecordsUnusable, 4),
            (SolanaSimulationError::CompiledInstruction, 5),
            (SolanaSimulationError::InvalidInstructionData, 6),
            (SolanaSimulationError::SimulationUnsupported, 7),
        ] {
            let io = SolanaIntermediateOutput {
                schema_version: SOLANA_INTERMEDIATE_SCHEMA_VERSION,
                native_instruction_decoder: NATIVE_INSTRUCTION_DECODER,
                account_keys: vec![],
                program_keys: vec![],
                instructions: vec![],
                transfers: vec![],
                spl_transfers: vec![],
                recent_blockhash: "blockhash".to_string(),
                address_table_lookups: vec![],
                simulated_instructions: vec![],
                simulation_error: Some(error),
                max_fee_lamports: 5_105_000,
            };
            let bytes = borsh::to_vec(&io).expect("borsh serializes");
            let recovered: SolanaIntermediateOutput =
                borsh::from_slice(&bytes).expect("borsh deserializes");
            assert_eq!(io, recovered);
            // `01 <tag>` ahead of the trailing cap: Some, then the variant. No payload.
            let cap_at = bytes.len() - 8;
            assert_eq!(bytes[cap_at - 2], 1);
            assert_eq!(bytes[cap_at - 1], tag, "{error:?} tag");
            assert_ne!(tag, 0, "0 stays free to mean None");
        }
    }

    #[test]
    fn registered_source_classifications_from_jupiter_route_simulation() {
        let raw_json =
            include_bytes!("../tests/fixtures/simulated_instructions/jupiter_route_sim_resp.json");
        let response: solana_rpc_client_types::response::Response<
            solana_rpc_client_types::response::RpcSimulateTransactionResult,
        > = serde_json::from_slice(raw_json)
            .expect("fixture parses as a simulateTransaction result");
        let inner_instructions = response
            .value
            .inner_instructions
            .expect("fixture has innerInstructions");

        let (instructions, simulation_error) =
            decode_inner_instructions(inner_instructions, &IdlRegistry::new());
        assert!(simulation_error.is_none());
        assert_eq!(instructions.len(), 4, "fixture carries four inner calls");

        assert_eq!(
            instructions[0].program_key,
            "QuaNtZsgYRe5Z9Bk4LZ4cTD9tbkVoyCNf1R2BN9bBDv"
        );
        assert_eq!(
            instructions[0].registered_source,
            RegisteredSource::Unregistered
        );
        assert!(instructions[0].parsed_instruction_data.is_none());
        assert!(instructions[0].solana_rpc_parsed_data.is_none());
        assert!(instructions[0].solana_json_parse_error.is_none());

        for i in [1, 2] {
            assert_eq!(
                instructions[i].program_key,
                "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"
            );
            assert_eq!(instructions[i].registered_source, RegisteredSource::Native);
            let parsed = instructions[i]
                .parsed_instruction_data
                .as_ref()
                .expect("RPC-parsed Token transfer gets parsed_instruction_data");
            assert_eq!(parsed.instruction_name, "transfer");
            assert_eq!(parsed.discriminator, "03");
            assert!(parsed.idl_source.is_empty());
            assert!(instructions[i].solana_rpc_parsed_data.is_some());
            assert!(instructions[i].idl_parse_error.is_none());
            assert!(instructions[i].solana_json_parse_error.is_none());
        }
        let first = instructions[1].parsed_instruction_data.as_ref().unwrap();
        assert_eq!(
            first.named_accounts,
            BTreeMap::from([
                (
                    "authority".to_string(),
                    "Eb1Z35D11dmR6SFYoq87YnWN2aHpsAmeLYMwMm4oz9ZB".to_string(),
                ),
                (
                    "destination".to_string(),
                    "DvFNh2UGbzaj7BBGPHv98g646EA9k5Tj6YHPnLHEZFPm".to_string(),
                ),
                (
                    "source".to_string(),
                    "GfXcftCa3AEms45sksSokT8myQKTd252JUqeq9ji8pwk".to_string(),
                ),
            ])
        );
        let args: Value = serde_json::from_str(&first.program_call_args_json).unwrap();
        assert_eq!(args["amount"], "13133749");

        assert_eq!(
            instructions[3].program_key,
            "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4"
        );
        assert_eq!(instructions[3].registered_source, RegisteredSource::Preset);
        assert!(instructions[3].solana_json_parse_error.is_none());
        assert!(instructions[3].idl_parse_error.is_none());
        let event = instructions[3]
            .parsed_instruction_data
            .as_ref()
            .expect("Anchor event CPI decodes against the preset IDL's events");
        assert_eq!(event.instruction_name, "SwapsEvent");
        assert_eq!(event.discriminator, "982f4eebc0606e6a");
        assert!(event.named_accounts.is_empty());
        assert_eq!(event.idl_source, "Preset");
        let args: Value = serde_json::from_str(&event.program_call_args_json).unwrap();
        assert_eq!(
            args["swap_events"],
            json!([{
                "amm": "QuaNtZsgYRe5Z9Bk4LZ4cTD9tbkVoyCNf1R2BN9bBDv",
                "input_amount": 13133749,
                "input_mint": "EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v",
                "output_amount": 136146331,
                "output_mint": "So11111111111111111111111111111111111111112",
            }])
        );
    }

    const JUPITER_PROGRAM_ID: &str = "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4";
    const SWAPS_EVENT_DISCRIMINATOR: [u8; 8] = [0x98, 0x2f, 0x4e, 0xeb, 0xc0, 0x60, 0x6e, 0x6a];

    fn decode_jupiter_inner_instruction(
        data: &[u8],
    ) -> (
        Option<SolanaParsedInstructionDataIo>,
        Option<SolanaIdlParseError>,
    ) {
        parse_partially_decoded_instruction_idl(
            JUPITER_PROGRAM_ID,
            &bs58::encode(data).into_string(),
            &[],
            &BTreeMap::new(),
        )
    }

    #[test]
    fn anchor_event_cpi_decodes_every_swap_leg() {
        let legs: Vec<[Pubkey; 3]> = (0..3)
            .map(|_| {
                [
                    Pubkey::new_unique(),
                    Pubkey::new_unique(),
                    Pubkey::new_unique(),
                ]
            })
            .collect();
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&SWAPS_EVENT_DISCRIMINATOR);
        data.extend_from_slice(&(legs.len() as u32).to_le_bytes());
        for (i, [input_mint, output_mint, amm]) in legs.iter().enumerate() {
            data.extend_from_slice(input_mint.as_ref());
            data.extend_from_slice(&(100 + i as u64).to_le_bytes());
            data.extend_from_slice(output_mint.as_ref());
            data.extend_from_slice(&(200 + i as u64).to_le_bytes());
            data.extend_from_slice(amm.as_ref());
        }

        let (parsed, error) = decode_jupiter_inner_instruction(&data);

        assert_eq!(error, None);
        let parsed = parsed.expect("event decodes");
        assert_eq!(parsed.instruction_name, "SwapsEvent");
        assert_eq!(parsed.discriminator, hex::encode(SWAPS_EVENT_DISCRIMINATOR));
        assert!(parsed.named_accounts.is_empty());
        let args: Value = serde_json::from_str(&parsed.program_call_args_json).unwrap();
        let expected: Vec<Value> = legs
            .iter()
            .enumerate()
            .map(|(i, [input_mint, output_mint, amm])| {
                json!({
                    "amm": amm.to_string(),
                    "input_amount": 100 + i,
                    "input_mint": input_mint.to_string(),
                    "output_amount": 200 + i,
                    "output_mint": output_mint.to_string(),
                })
            })
            .collect();
        assert_eq!(args["swap_events"], Value::Array(expected));
    }

    const KAMINO_VAULT_PROGRAM_ID: &str = "KvauGMspG5k6rtzrqqn7WNn3oZdyKqLKwK2XWQ8FLjd";
    /// `sha256("event:DepositResultEvent")[..8]`, pinned so the derivation formula is tested.
    const DEPOSIT_RESULT_EVENT_DISCRIMINATOR: [u8; 8] =
        [0x7b, 0x40, 0xdc, 0x04, 0x58, 0x67, 0x7f, 0xcc];

    #[test]
    fn anchor_event_cpi_decodes_legacy_idl_event_with_derived_discriminator() {
        // Kamino Vault ships a legacy IDL: no event discriminators, inline fields,
        // and no same-named `types` entry.
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&DEPOSIT_RESULT_EVENT_DISCRIMINATOR);
        data.extend_from_slice(&11u64.to_le_bytes());
        data.extend_from_slice(&22u64.to_le_bytes());
        data.extend_from_slice(&33u64.to_le_bytes());

        let (parsed, error) = parse_partially_decoded_instruction_idl(
            KAMINO_VAULT_PROGRAM_ID,
            &bs58::encode(&data).into_string(),
            &[],
            &BTreeMap::new(),
        );

        assert_eq!(error, None);
        let parsed = parsed.expect("legacy event decodes");
        assert_eq!(parsed.instruction_name, "DepositResultEvent");
        assert_eq!(
            parsed.discriminator,
            hex::encode(DEPOSIT_RESULT_EVENT_DISCRIMINATOR)
        );
        assert!(parsed.named_accounts.is_empty());
        assert_eq!(parsed.idl_source, "Preset");
        let args: Value = serde_json::from_str(&parsed.program_call_args_json).unwrap();
        assert_eq!(
            args,
            json!({"crankFundsToDeposit": 33, "sharesToMint": 11, "tokenToDeposit": 22})
        );
    }

    #[test]
    fn anchor_event_cpi_with_unknown_event_reports_discriminator_not_found() {
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&[0xff; 8]);

        let (parsed, error) = decode_jupiter_inner_instruction(&data);

        assert!(parsed.is_none());
        assert!(matches!(
            error,
            Some(SolanaIdlParseError::DiscriminatorNotFound(msg))
                if msg.contains("no matching event discriminator")
        ));
    }

    #[test]
    fn anchor_event_cpi_with_undecodable_payload_reports_data_parse_error() {
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&SWAPS_EVENT_DISCRIMINATOR);
        // One leg announced, none present.
        data.extend_from_slice(&1u32.to_le_bytes());

        let (parsed, error) = decode_jupiter_inner_instruction(&data);

        assert!(parsed.is_none());
        assert!(matches!(
            error,
            Some(SolanaIdlParseError::DataParseError { instruction_name, .. })
                if instruction_name == "SwapsEvent"
        ));
    }

    fn caller_records_for(program_id: &str, idl_json: &str) -> BTreeMap<String, IdlRecord> {
        let record = IdlRecord {
            program_id: program_id.to_string(),
            program_name: "caller".to_string(),
            program_type: None,
            custom_idl: Some(serde_json::from_str(idl_json).unwrap()),
            custom_idl_json: Some(idl_json.to_string()),
            custom_idl_hash: None,
            override_builtin: true,
            is_preset: false,
        };
        BTreeMap::from([(program_id.to_string(), record)])
    }

    #[test]
    fn anchor_event_cpi_with_malformed_idl_events_reports_idl_resolution_error() {
        let program_id = Pubkey::new_unique().to_string();
        // `Idl` ignores `events`, so resolution succeeds and only the event path sees it.
        let idl_json = r#"{"instructions":[],"types":[],"events":"not-a-list"}"#;
        let caller_records = caller_records_for(&program_id, idl_json);
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&SWAPS_EVENT_DISCRIMINATOR);

        let (parsed, error) = parse_partially_decoded_instruction_idl(
            &program_id,
            &bs58::encode(&data).into_string(),
            &[],
            &caller_records,
        );

        assert!(parsed.is_none());
        assert!(matches!(
            error,
            Some(SolanaIdlParseError::IdlResolutionError(msg))
                if msg.contains("IDL events are malformed")
        ));
    }

    #[test]
    fn anchor_event_cpi_matches_custom_length_event_discriminator() {
        let program_id = Pubkey::new_unique().to_string();
        // Anchor 0.31 `#[event(discriminator = ...)]` allows any length; this one is 4 bytes.
        let idl_json = r#"{
            "instructions": [],
            "types": [{
                "name": "Ping",
                "type": {"kind": "struct", "fields": [{"name": "nonce", "type": "u64"}]}
            }],
            "events": [{"name": "Ping", "discriminator": [1, 2, 3, 4]}]
        }"#;
        let caller_records = caller_records_for(&program_id, idl_json);
        let mut data = ANCHOR_EVENT_CPI_SENTINEL.to_vec();
        data.extend_from_slice(&[1, 2, 3, 4]);
        data.extend_from_slice(&7u64.to_le_bytes());

        let (parsed, error) = parse_partially_decoded_instruction_idl(
            &program_id,
            &bs58::encode(&data).into_string(),
            &[],
            &caller_records,
        );

        assert_eq!(error, None);
        let parsed = parsed.expect("custom-length event discriminator matches");
        assert_eq!(parsed.instruction_name, "Ping");
        assert_eq!(parsed.discriminator, "01020304");
        let args: Value = serde_json::from_str(&parsed.program_call_args_json).unwrap();
        assert_eq!(args, json!({"nonce": 7}));
    }

    #[test]
    fn non_event_unknown_discriminator_still_reports_discriminator_not_found() {
        let (parsed, error) = decode_jupiter_inner_instruction(&[0xff; 16]);

        assert!(parsed.is_none());
        assert!(matches!(
            error,
            Some(SolanaIdlParseError::DiscriminatorNotFound(msg))
                if msg.contains("no matching instruction discriminator")
        ));
    }

    fn static_instruction(
        program_key: &str,
        accounts: &[&str],
        data: &[u8],
    ) -> parser::SolanaInstruction {
        parser::SolanaInstruction {
            program_key: program_key.to_string(),
            accounts: accounts
                .iter()
                .map(|key| parser::SolanaAccount {
                    account_key: (*key).to_string(),
                    signer: false,
                    writable: true,
                })
                .collect(),
            instruction_data_hex: hex::encode(data),
            address_table_lookups: vec![],
            parsed_instruction: None,
            idl_parse_error: None,
        }
    }

    #[test]
    fn native_system_transfer_is_decoded() {
        let source = Pubkey::new_unique().to_string();
        let destination = Pubkey::new_unique().to_string();
        let mut data = vec![0x02, 0x00, 0x00, 0x00];
        data.extend_from_slice(&1001u64.to_le_bytes());
        let instruction = static_instruction(
            "11111111111111111111111111111111",
            &[&source, &destination],
            &data,
        );

        let io = build_intermediate_instruction(&instruction, None, &BTreeMap::new());

        assert_eq!(io.registered_source, RegisteredSource::Native);
        assert_eq!(
            io.parsed_instruction_data,
            Some(SolanaParsedInstructionDataIo {
                instruction_name: "transfer".to_string(),
                discriminator: "02000000".to_string(),
                named_accounts: BTreeMap::from([
                    ("destination".to_string(), destination.clone()),
                    ("source".to_string(), source.clone()),
                ]),
                program_call_args_json: format!(
                    r#"{{"destination":"{destination}","lamports":1001,"source":"{source}"}}"#
                ),
                idl_source: String::new(),
                idl_hash: String::new(),
            }),
            "no IDL: built from the jsonParsed decode"
        );
        assert!(io.idl_parse_error.is_none());
        assert_eq!(
            io.solana_json_parsed_data,
            Some(SolanaJsonParsedInstructionDataIo {
                program: "system".to_string(),
                parsed_json: format!(
                    r#"{{"info":{{"destination":"{destination}","lamports":1001,"source":"{source}"}},"type":"transfer"}}"#
                ),
            })
        );
        assert!(io.solana_json_parse_error.is_none());

        let bytes = borsh::to_vec(&io).expect("borsh serializes");
        let recovered: SolanaIntermediateInstruction =
            borsh::from_slice(&bytes).expect("borsh deserializes");
        assert_eq!(io, recovered);
    }

    #[test]
    fn rpc_parsed_inner_instructions_get_their_discriminator() {
        let [
            owner,
            source,
            destination,
            pool,
            mint,
            receipt_mint,
            receipt_account,
            mint_authority,
        ] = std::array::from_fn(|_| Pubkey::new_unique().to_string());
        let liquidity = Pubkey::new_unique().to_string();
        let token = spl_token_interface::id().to_string();
        let raw_json = serde_json::to_vec(&serde_json::json!({
            "context": { "slot": 1 },
            "value": {
                "err": null,
                "logs": [],
                "innerInstructions": [{
                    "index": 1,
                    "instructions": [
                        {
                            "programId": liquidity,
                            "accounts": [pool, destination],
                            "data": "3Bxs",
                            "stackHeight": 2
                        },
                        {
                            "program": "spl-token",
                            "programId": token,
                            "parsed": {
                                "type": "transferChecked",
                                "info": {
                                    "authority": owner,
                                    "destination": destination,
                                    "mint": mint,
                                    "source": source,
                                    "tokenAmount": {
                                        "amount": "20000",
                                        "decimals": 6,
                                        "uiAmount": 0.02,
                                        "uiAmountString": "0.02"
                                    }
                                }
                            },
                            "stackHeight": 2
                        },
                        {
                            "program": "spl-token",
                            "programId": token,
                            "parsed": {
                                "type": "mintTo",
                                "info": {
                                    "account": receipt_account,
                                    "amount": "18827",
                                    "mint": receipt_mint,
                                    "mintAuthority": mint_authority
                                }
                            },
                            "stackHeight": 2
                        },
                        {
                            "program": "spl-associated-token-account",
                            "programId": "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
                            "parsed": {
                                "type": "create",
                                "info": { "wallet": owner, "mint": mint }
                            },
                            "stackHeight": 2
                        }
                    ]
                }]
            }
        }))
        .unwrap();

        let (instructions, simulation_error) =
            parse_and_decode_simulated_instructions(&raw_json, &IdlRegistry::new());
        assert!(simulation_error.is_none());
        assert_eq!(instructions.len(), 4);

        assert!(instructions[0].parsed_instruction_data.is_none());
        assert!(!instructions[0].instruction_data_hex.is_empty());
        assert!(
            instructions[0].solana_json_parse_error.is_none(),
            "not a native program, so nothing to explain"
        );

        let transfer = instructions[1]
            .parsed_instruction_data
            .as_ref()
            .expect("transferChecked is mapped");
        assert_eq!(transfer.instruction_name, "transferChecked");
        assert_eq!(transfer.discriminator, "0c");
        assert_eq!(transfer.named_accounts["source"], source);
        assert_eq!(transfer.named_accounts["authority"], owner);
        let args: Value = serde_json::from_str(&transfer.program_call_args_json).unwrap();
        assert_eq!(
            args["source"],
            source.as_str(),
            "accounts stay in the args too"
        );
        assert_eq!(args["tokenAmount"]["amount"], "20000");
        assert!(instructions[1].solana_json_parse_error.is_none());
        assert!(instructions[1].instruction_data_hex.is_empty());
        assert!(instructions[1].solana_rpc_parsed_data.is_some());

        let mint_to = instructions[2]
            .parsed_instruction_data
            .as_ref()
            .expect("mintTo is mapped");
        assert_eq!(mint_to.instruction_name, "mintTo");
        assert_eq!(mint_to.discriminator, "07");

        // ATA `create` keeps `00` whether or not the (hidden) data carried it.
        let create = instructions[3]
            .parsed_instruction_data
            .as_ref()
            .expect("create is mapped");
        assert_eq!(create.discriminator, "00");
        assert_eq!(create.named_accounts["wallet"], owner);
        assert!(instructions[3].solana_rpc_parsed_data.is_some());
        assert!(instructions[3].solana_json_parse_error.is_none());
    }

    #[test]
    fn native_spl_token_transfer_checked_is_decoded() {
        let [source, mint, destination, authority] =
            std::array::from_fn(|_| Pubkey::new_unique().to_string());
        let mut data = vec![12];
        data.extend_from_slice(&1_500_000u64.to_le_bytes());
        data.push(6);
        let instruction = static_instruction(
            &spl_token_interface::id().to_string(),
            &[&source, &mint, &destination, &authority],
            &data,
        );

        let decoded =
            run_native_decoder(&instruction, None, &data).expect("transferChecked decodes");

        assert_eq!(decoded.program, "spl-token");
        let parsed = decoded.parsed;
        assert_eq!(parsed["type"], "transferChecked");
        assert_eq!(parsed["info"]["source"], source.as_str());
        assert_eq!(parsed["info"]["mint"], mint.as_str());
        assert_eq!(parsed["info"]["destination"], destination.as_str());
        assert_eq!(parsed["info"]["authority"], authority.as_str());
        assert_eq!(parsed["info"]["tokenAmount"]["amount"], "1500000");
        assert_eq!(parsed["info"]["tokenAmount"]["decimals"], 6);

        let io = build_intermediate_instruction(&instruction, None, &BTreeMap::new());
        let mapped = io
            .parsed_instruction_data
            .expect("transferChecked is mapped");
        assert_eq!(mapped.discriminator, "0c");
        assert_eq!(
            mapped.named_accounts,
            BTreeMap::from([
                ("authority".to_string(), authority),
                ("destination".to_string(), destination),
                ("mint".to_string(), mint),
                ("source".to_string(), source),
            ])
        );
        let args: Value = serde_json::from_str(&mapped.program_call_args_json).unwrap();
        assert_eq!(args["tokenAmount"]["amount"], "1500000");
        assert_eq!(args["authority"], mapped.named_accounts["authority"]);
    }

    #[test]
    fn native_memo_decodes_to_a_bare_string() {
        let instruction =
            static_instruction("MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr", &[], b"hello");

        let io = build_intermediate_instruction(&instruction, None, &BTreeMap::new());

        let decoded = io.solana_json_parsed_data.expect("memo decodes");
        assert_eq!(decoded.program, "spl-memo");
        assert_eq!(decoded.parsed_json, r#""hello""#);
        let mapped = io.parsed_instruction_data.expect("memo is mapped");
        assert_eq!(mapped.instruction_name, "memo");
        assert_eq!(mapped.discriminator, "", "memo has no discriminator");
        assert!(mapped.named_accounts.is_empty());
        assert_eq!(mapped.program_call_args_json, r#"{"memo":"hello"}"#);
        assert!(io.solana_json_parse_error.is_none());
    }

    #[test]
    fn unsupported_native_program_reports_it_and_non_native_is_untouched() {
        let stake_pool =
            static_instruction("SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy", &[], &[0x0e]);
        let io = build_intermediate_instruction(&stake_pool, None, &BTreeMap::new());
        assert_eq!(io.registered_source, RegisteredSource::Native);
        assert!(io.solana_json_parsed_data.is_none());
        assert!(io.parsed_instruction_data.is_none());
        assert_eq!(
            io.solana_json_parse_error.as_deref(),
            Some(UNSUPPORTED_NATIVE_PROGRAM)
        );

        // Solana's decoder skips Compute Budget; this crate's covers it.
        let compute_budget = static_instruction(
            "ComputeBudget111111111111111111111111111111",
            &[],
            &[0x02, 0x40, 0x0d, 0x03, 0x00],
        );
        let io = build_intermediate_instruction(&compute_budget, None, &BTreeMap::new());
        assert_eq!(
            io.solana_json_parsed_data,
            Some(SolanaJsonParsedInstructionDataIo {
                program: "compute-budget".to_string(),
                parsed_json: r#"{"info":{"units":200000},"type":"setComputeUnitLimit"}"#
                    .to_string(),
            })
        );
        let mapped = io.parsed_instruction_data.expect("decoded by this crate");
        assert_eq!(mapped.instruction_name, "setComputeUnitLimit");
        assert_eq!(mapped.discriminator, "02");
        assert!(mapped.named_accounts.is_empty());
        assert_eq!(mapped.program_call_args_json, r#"{"units":200000}"#);
        assert!(io.solana_json_parse_error.is_none());

        // A well-formed System transfer under a program that is not `Native`
        // never reaches the decoder.
        let source = Pubkey::new_unique().to_string();
        let destination = Pubkey::new_unique().to_string();
        let dapp = static_instruction(
            &Pubkey::new_unique().to_string(),
            &[&source, &destination],
            &[0x02, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
        );
        let io = build_intermediate_instruction(&dapp, None, &BTreeMap::new());
        assert_eq!(io.registered_source, RegisteredSource::Unregistered);
        assert!(io.solana_json_parsed_data.is_none());
        assert!(io.parsed_instruction_data.is_none());
        assert!(io.solana_json_parse_error.is_none());
    }

    /// Asks the real decoder about every `Native` program: the ones it supports
    /// must be exactly `SOLANA_JSON_PARSED_PROGRAMS`. `parse` looks the program
    /// up before reading the instruction, so an empty probe answers that alone.
    #[cfg(feature = "json-parsed")]
    #[test]
    fn solana_json_parsed_programs_match_the_decoder() {
        // solana-transaction-status 2.x takes the solana-sdk 2.x types.
        use solana_message_v2::{AccountKeys, compiled_instruction::CompiledInstruction};
        use solana_pubkey_v2::Pubkey;
        use solana_transaction_status::parse_instruction::{ParseInstructionError, parse};

        let supported_by_decoder: Vec<&str> = crate::idl::builtin_programs::NATIVE_PROGRAM_NAMES
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| {
                let program_id = Pubkey::from_str(id).unwrap();
                let probe = CompiledInstruction {
                    program_id_index: 0,
                    accounts: vec![],
                    data: vec![],
                };
                let keys = AccountKeys::new(std::slice::from_ref(&program_id), None);
                !matches!(
                    parse(&program_id, &probe, &keys, None),
                    Err(ParseInstructionError::ProgramNotParsable)
                )
            })
            .collect();

        let mut listed = SOLANA_JSON_PARSED_PROGRAMS.to_vec();
        let mut supported = supported_by_decoder;
        listed.sort_unstable();
        supported.sort_unstable();
        assert_eq!(
            listed, supported,
            "SOLANA_JSON_PARSED_PROGRAMS is out of step with the jsonParsed decoder"
        );
    }

    #[test]
    fn covered_program_that_cannot_be_decoded_reports_why() {
        let account = Pubkey::new_unique().to_string();

        // The System decoder rejects unknown instruction data.
        let garbage = static_instruction("11111111111111111111111111111111", &[&account], &[0xff]);
        let io = build_intermediate_instruction(&garbage, None, &BTreeMap::new());
        assert!(io.solana_json_parsed_data.is_none());
        assert!(io.parsed_instruction_data.is_none());
        assert_eq!(
            io.solana_json_parse_error.as_deref(),
            Some("System instruction not parsable")
        );

        // A transfer with one account, where System expects two.
        let transfer = [0x02, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        let short = static_instruction("11111111111111111111111111111111", &[&account], &transfer);
        assert_eq!(
            run_native_decoder(&short, None, &transfer).unwrap_err(),
            "System instruction key mismatch"
        );

        // Without the compiled message, an account read through a lookup
        // table can't be positioned.
        let mut via_alt = static_instruction(
            "11111111111111111111111111111111",
            &[&account, &account],
            &[0x02, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
        );
        via_alt
            .address_table_lookups
            .push(parser::SolanaSingleAddressTableLookup {
                address_table_key: Pubkey::new_unique().to_string(),
                index: 0,
                writable: true,
            });
        let io = build_intermediate_instruction(&via_alt, None, &BTreeMap::new());
        assert!(io.solana_json_parsed_data.is_none());
        assert!(io.parsed_instruction_data.is_none());
        assert_eq!(
            io.solana_json_parse_error.as_deref(),
            Some("instruction reads an account through an address lookup table")
        );
    }

    /// Only values that differ between the two decodes are masked, so a static
    /// key or a data-encoded pubkey equal to a placeholder is left alone.
    #[test]
    fn masking_touches_only_lookup_backed_values() {
        let mut value = json!({
            "info": { "destination": "P0", "source": "S", "signers": ["S", "P1"], "owner": "P0" },
            "type": "transfer"
        });
        let shadow = json!({
            "info": { "destination": "Q0", "source": "S", "signers": ["S", "Q1"], "owner": "P0" },
            "type": "transfer"
        });
        mask_differences(&mut value, &shadow);
        assert_eq!(
            value,
            json!({
                "info": {
                    "destination": ADDRESS_TABLE_LOOKUP,
                    "source": "S",
                    "signers": ["S", ADDRESS_TABLE_LOOKUP],
                    "owner": "P0"
                },
                "type": "transfer"
            })
        );
    }

    /// A v0 System transfer to a lookup-table account: the compiled message
    /// positions it, and it is named `ADDRESS_TABLE_LOOKUP` as on the IDL path.
    #[test]
    fn alt_backed_native_instruction_is_decoded_from_the_compiled_message() {
        let payer = Pubkey::new_unique();
        let table = Pubkey::new_unique();
        let mut transfer = vec![2, 0, 0, 0];
        transfer.extend_from_slice(&1001u64.to_le_bytes());
        let message = VersionedMessage::V0(v0::Message {
            header: MessageHeader {
                num_required_signatures: 1,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 1,
            },
            account_keys: vec![
                payer,
                Pubkey::from_str("11111111111111111111111111111111").unwrap(),
            ],
            recent_blockhash: solana_hash::Hash::default(),
            address_table_lookups: vec![v0::MessageAddressTableLookup {
                account_key: table,
                writable_indexes: vec![7],
                readonly_indexes: vec![],
            }],
            instructions: vec![CompiledInstruction {
                program_id_index: 1,
                accounts: vec![0, 2],
                data: transfer,
            }],
        });
        let message_hex = hex::encode(bincode::serialize(&message).unwrap());

        let output =
            extract_solana_intermediate_output(&message_hex, false, &IdlRegistry::new(), 5_105_000)
                .expect("solana_parser accepts the message");
        let instruction = &output.instructions[0];
        assert_eq!(instruction.address_table_lookups.len(), 1);
        assert!(instruction.solana_json_parse_error.is_none());
        let mapped = instruction
            .parsed_instruction_data
            .as_ref()
            .expect("decoded through the compiled message");
        assert_eq!(mapped.discriminator, "02000000");
        assert_eq!(
            mapped.named_accounts,
            BTreeMap::from([
                ("destination".to_string(), ADDRESS_TABLE_LOOKUP.to_string()),
                ("source".to_string(), payer.to_string()),
            ])
        );
        assert_eq!(
            mapped.program_call_args_json,
            format!(
                r#"{{"destination":"ADDRESS_TABLE_LOOKUP","lamports":1001,"source":"{payer}"}}"#
            )
        );
        let json_parsed = instruction.solana_json_parsed_data.as_ref().unwrap();
        assert!(
            json_parsed.parsed_json.contains(ADDRESS_TABLE_LOOKUP),
            "the placeholder is masked in the jsonParsed decode too: {}",
            json_parsed.parsed_json
        );
        assert_eq!(
            output.transfers[0].to, ADDRESS_TABLE_LOOKUP,
            "solana_parser's own view of the lookup agrees"
        );
    }

    /// The mainnet transaction behind the `deposit_usdc` fixture: two Compute
    /// Budget instructions, then a Jupiter Lend Earn deposit, as a v0 message.
    #[test]
    fn real_transaction_native_outer_instructions_are_decoded() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/native_programs/jupiter_earn_deposit_tx.json"
        ))
        .unwrap();
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(fixture["transaction_base64"].as_str().unwrap())
            .unwrap();
        let transaction: VersionedTransaction = bincode::deserialize(&bytes).unwrap();
        let message_hex = hex::encode(bincode::serialize(&transaction.message).unwrap());

        let output =
            extract_solana_intermediate_output(&message_hex, false, &IdlRegistry::new(), 5_105_000)
                .expect("solana_parser accepts the message");
        assert_eq!(output.instructions.len(), 3);

        let limit = output.instructions[0]
            .parsed_instruction_data
            .as_ref()
            .expect("setComputeUnitLimit is mapped");
        assert_eq!(limit.instruction_name, "setComputeUnitLimit");
        assert_eq!(limit.discriminator, "02");
        assert_eq!(limit.program_call_args_json, r#"{"units":300000}"#);

        let price = output.instructions[1]
            .parsed_instruction_data
            .as_ref()
            .expect("setComputeUnitPrice is mapped");
        assert_eq!(price.instruction_name, "setComputeUnitPrice");
        assert_eq!(price.discriminator, "03");
        assert_eq!(price.program_call_args_json, r#"{"microLamports":50000}"#);

        for instruction in &output.instructions[..2] {
            assert_eq!(instruction.registered_source, RegisteredSource::Native);
            assert!(instruction.solana_json_parse_error.is_none());
            assert_eq!(
                instruction
                    .solana_json_parsed_data
                    .as_ref()
                    .unwrap()
                    .program,
                "compute-budget"
            );
        }

        let deposit = &output.instructions[2];
        assert_eq!(
            deposit.program_key,
            "jup3YeL8QhtSx1e253b2FDvsMNC87fDrgQZivbrndc9"
        );
        assert_eq!(deposit.registered_source, RegisteredSource::Preset);
        assert!(deposit.solana_json_parsed_data.is_none());
        assert!(
            deposit.solana_json_parse_error.is_none(),
            "not native, so nothing to explain"
        );

        // Consumers map names to account positions by key, so every named
        // account must be an `accounts` entry (lookup-table ones are masked).
        for instruction in &output.instructions {
            let Some(parsed) = &instruction.parsed_instruction_data else {
                continue;
            };
            for (name, key) in &parsed.named_accounts {
                if key == ADDRESS_TABLE_LOOKUP {
                    continue;
                }
                assert!(
                    instruction
                        .accounts
                        .iter()
                        .any(|account| &account.account_key == key),
                    "{name} resolves to a position in accounts"
                );
            }
        }
        assert!(
            deposit
                .parsed_instruction_data
                .as_ref()
                .is_some_and(|parsed| !parsed.named_accounts.is_empty()),
            "the IDL names the deposit accounts"
        );
    }

    /// One transferChecked yields identical `parsed_instruction_data` as a
    /// top-level, a partially-decoded inner, and an RPC-parsed inner instruction.
    #[test]
    fn native_instruction_decodes_identically_outer_and_inner() {
        let [source, mint, destination, authority] = std::array::from_fn(|_| Pubkey::new_unique());
        let token = spl_token_interface::id();
        let mut data = vec![12];
        data.extend_from_slice(&1_500_000u64.to_le_bytes());
        data.push(6);
        let accounts: Vec<String> = [source, mint, destination, authority]
            .iter()
            .map(Pubkey::to_string)
            .collect();
        let account_refs: Vec<&str> = accounts.iter().map(String::as_str).collect();

        let outer = build_intermediate_instruction(
            &static_instruction(&token.to_string(), &account_refs, &data),
            None,
            &BTreeMap::new(),
        )
        .parsed_instruction_data
        .expect("outer decodes");

        // The RPC-parsed form is the decoder's own output, as
        // simulateTransaction returns it.
        let rpc_parsed = decode_rebuilt(&token, &accounts, data.clone()).expect("decodes");
        let raw_json = serde_json::to_vec(&json!({
            "context": { "slot": 1 },
            "value": {
                "err": null,
                "logs": [],
                "innerInstructions": [{
                    "index": 0,
                    "instructions": [
                        {
                            "programId": token.to_string(),
                            "accounts": accounts,
                            "data": bs58::encode(&data).into_string(),
                            "stackHeight": 2
                        },
                        {
                            "program": rpc_parsed.program,
                            "programId": token.to_string(),
                            "parsed": rpc_parsed.parsed,
                            "stackHeight": 2
                        }
                    ]
                }]
            }
        }))
        .unwrap();
        let (inner, error) =
            parse_and_decode_simulated_instructions(&raw_json, &IdlRegistry::new());
        assert!(error.is_none());
        assert_eq!(inner.len(), 2);
        assert!(inner[0].solana_rpc_parsed_data.is_none());
        assert!(inner[1].solana_rpc_parsed_data.is_some());
        for instruction in &inner {
            assert_eq!(instruction.registered_source, RegisteredSource::Native);
            assert!(instruction.solana_json_parse_error.is_none());
            assert_eq!(instruction.parsed_instruction_data.as_ref(), Some(&outer));
        }

        assert_eq!(outer.discriminator, "0c");
        assert_eq!(
            outer.named_accounts,
            BTreeMap::from([
                ("authority".to_string(), authority.to_string()),
                ("destination".to_string(), destination.to_string()),
                ("mint".to_string(), mint.to_string()),
                ("source".to_string(), source.to_string()),
            ])
        );
        let args: Value = serde_json::from_str(&outer.program_call_args_json).unwrap();
        assert_eq!(args["tokenAmount"]["amount"], "1500000");
        assert_eq!(args["destination"], destination.to_string());
    }

    /// Partially-decoded inner instructions of native programs go through the
    /// same decoder as top-level ones, and each failure is marked.
    #[test]
    fn partially_decoded_native_inner_instructions_are_decoded_or_explained() {
        let account = Pubkey::new_unique().to_string();
        let raw_json = serde_json::to_vec(&json!({
            "context": { "slot": 1 },
            "value": {
                "err": null,
                "logs": [],
                "innerInstructions": [{
                    "index": 0,
                    "instructions": [
                        {
                            "programId": "ComputeBudget111111111111111111111111111111",
                            "accounts": [],
                            "data": bs58::encode([2u8, 0x40, 0x0d, 0x03, 0x00]).into_string(),
                            "stackHeight": 2
                        },
                        {
                            "programId": "SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy",
                            "accounts": [],
                            "data": bs58::encode([0x0eu8]).into_string(),
                            "stackHeight": 2
                        },
                        {
                            "programId": "11111111111111111111111111111111",
                            "accounts": [account],
                            "data": bs58::encode([2u8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]).into_string(),
                            "stackHeight": 2
                        }
                    ]
                }]
            }
        }))
        .unwrap();

        let (inner, error) =
            parse_and_decode_simulated_instructions(&raw_json, &IdlRegistry::new());
        assert!(error.is_none());
        assert_eq!(inner.len(), 3);

        let compute_budget = inner[0]
            .parsed_instruction_data
            .as_ref()
            .expect("decoded by this crate");
        assert_eq!(compute_budget.instruction_name, "setComputeUnitLimit");
        assert_eq!(compute_budget.discriminator, "02");
        assert_eq!(compute_budget.program_call_args_json, r#"{"units":200000}"#);
        assert!(inner[0].solana_json_parse_error.is_none());

        assert!(inner[1].parsed_instruction_data.is_none());
        assert_eq!(
            inner[1].solana_json_parse_error.as_deref(),
            Some(UNSUPPORTED_NATIVE_PROGRAM)
        );

        assert!(inner[2].parsed_instruction_data.is_none());
        assert!(inner[2].idl_parse_error.is_none());
        assert_eq!(
            inner[2].solana_json_parse_error.as_deref(),
            Some("System instruction key mismatch")
        );

        // The marker round-trips through the published schema.
        let io = SolanaIntermediateOutput {
            schema_version: SOLANA_INTERMEDIATE_SCHEMA_VERSION,
            native_instruction_decoder: NATIVE_INSTRUCTION_DECODER,
            account_keys: vec![],
            program_keys: vec![],
            instructions: vec![],
            transfers: vec![],
            spl_transfers: vec![],
            recent_blockhash: "blockhash".to_string(),
            address_table_lookups: vec![],
            simulated_instructions: inner,
            simulation_error: None,
            max_fee_lamports: 5_105_000,
        };
        let bytes = borsh::to_vec(&io).expect("borsh serializes");
        let recovered: SolanaIntermediateOutput =
            borsh::from_slice(&bytes).expect("borsh deserializes");
        assert_eq!(io, recovered);
    }

    #[test]
    fn intermediate_output_round_trip_is_deterministic() {
        let metadata = SolanaMetadata {
            signatures: vec![],
            account_keys: vec!["A1".to_string(), "B2".to_string()],
            program_keys: vec!["P1".to_string()],
            instructions: vec![],
            transfers: vec![],
            spl_transfers: vec![],
            recent_blockhash: "blockhash".to_string(),
            address_table_lookups: vec![],
        };
        let io = build_intermediate_output(&metadata, None, &BTreeMap::new(), 5_105_000);
        assert_eq!(io.schema_version, SOLANA_INTERMEDIATE_SCHEMA_VERSION);
        assert_eq!(io.account_keys, vec!["A1".to_string(), "B2".to_string()]);
        assert_eq!(io.program_keys, vec!["P1".to_string()]);
        assert!(io.instructions.is_empty());
        assert_eq!(io.recent_blockhash, "blockhash");
        assert_eq!(io.max_fee_lamports, 5_105_000);

        let bytes = borsh::to_vec(&io).expect("borsh serializes");
        let bytes_again = borsh::to_vec(&io).expect("borsh serializes");
        assert_eq!(bytes, bytes_again, "borsh encoding must be deterministic");
        // The version leads and the cap trails, so a decoder gates on the first field and
        // reads the last one after every field it already knew.
        assert_eq!(bytes[..2], SOLANA_INTERMEDIATE_SCHEMA_VERSION.to_le_bytes());
        assert_eq!(bytes[bytes.len() - 8..], 5_105_000u64.to_le_bytes());
        let recovered: SolanaIntermediateOutput =
            borsh::from_slice(&bytes).expect("borsh deserializes");
        assert_eq!(io, recovered);
    }

    #[test]
    fn intermediate_wire_identifies_native_decoder_capability() {
        let metadata = SolanaMetadata {
            signatures: vec![],
            account_keys: vec![],
            program_keys: vec![],
            instructions: vec![],
            transfers: vec![],
            spl_transfers: vec![],
            recent_blockhash: String::new(),
            address_table_lookups: vec![],
        };
        let output = build_intermediate_output(&metadata, None, &BTreeMap::new(), 5_105_000);
        let bytes = borsh::to_vec(&output).expect("serializes intermediate output");
        // Consumers read the version, then the capability tag, then the v4 body; the fee cap
        // trails the body.
        assert_eq!(&bytes[..2], &[5, 0]);
        #[cfg(feature = "json-parsed")]
        assert_eq!(bytes[2], 1, "jsonParsed decoder is available");
        #[cfg(not(feature = "json-parsed"))]
        assert_eq!(bytes[2], 0, "only Compute Budget decoding is available");
        assert_eq!(
            &bytes[3..7],
            &[0, 0, 0, 0],
            "the body opens with account_keys' length"
        );
        assert_eq!(bytes[bytes.len() - 8..], 5_105_000u64.to_le_bytes());
        assert_eq!(
            borsh::from_slice::<SolanaIntermediateOutput>(&bytes).expect("round trip"),
            output
        );
    }

    /// The real Orca Whirlpool fixture, with Jupiter v6 (also a preset program)
    /// added as a plain account that no instruction invokes.
    fn orca_message_with_account_only_jupiter() -> (String, VersionedMessage) {
        let fixture: Value = serde_json::from_str(include_str!(
            "../tests/fixtures/orca_whirlpool/increase_liquidity_by_token_amounts_v2.json"
        ))
        .expect("fixture parses");
        let pubkey = |s: &str| s.parse::<solana_pubkey::Pubkey>().expect("pubkey");
        let mut accounts: Vec<solana_instruction::AccountMeta> = fixture["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .map(|a| solana_instruction::AccountMeta {
                pubkey: pubkey(a["pubkey"].as_str().expect("pubkey")),
                is_signer: a["signer"].as_bool().expect("signer"),
                is_writable: a["writable"].as_bool().expect("writable"),
            })
            .collect();
        accounts.push(solana_instruction::AccountMeta::new_readonly(
            pubkey(JUPITER_V6),
            false,
        ));
        let fee_payer = accounts
            .iter()
            .find(|a| a.is_signer)
            .expect("fixture has a signer")
            .pubkey;
        let data = bs58::decode(fixture["instruction_data"].as_str().expect("data"))
            .into_vec()
            .expect("base58 instruction data");
        let instruction = solana_instruction::Instruction::new_with_bytes(
            pubkey(fixture["program_id"].as_str().expect("program id")),
            &data,
            accounts,
        );
        let message = solana_message::Message::new(&[instruction], Some(&fee_payer));
        let hex = hex::encode(bincode::serialize(&message).expect("message serializes"));
        let versioned = versioned_message(&hex, false).expect("message decodes");
        (hex, versioned)
    }

    const ORCA_WHIRLPOOL: &str = "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc";
    const JUPITER_V6: &str = "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4";

    /// With a decodable message, only the invoked program's record is cloned: a
    /// preset program that appears only as an account is left out, and the
    /// invoked preset still decodes through the filtered map.
    #[test]
    fn build_idl_record_map_keeps_only_invoked_programs() {
        let (hex, message) = orca_message_with_account_only_jupiter();
        assert!(
            message
                .static_account_keys()
                .iter()
                .any(|k| k.to_string() == JUPITER_V6),
            "Jupiter must be a static key for this test to mean anything"
        );

        let map = build_idl_record_map(&BTreeMap::new(), Some(&message));
        let keys: Vec<&str> = map.keys().map(String::as_str).collect();
        assert_eq!(keys, vec![ORCA_WHIRLPOOL]);

        let metadata =
            parse_solana_metadata(&hex, false, &IdlRegistry::new()).expect("orca fixture parses");
        let orca = metadata
            .instructions
            .iter()
            .find(|ix| ix.program_key == ORCA_WHIRLPOOL)
            .expect("the orca instruction is decoded");
        assert!(
            orca.parsed_instruction.is_some(),
            "the invoked preset must still resolve its IDL: {:?}",
            orca.idl_parse_error
        );
    }

    /// Without a decodable message there is nothing to filter on, so every
    /// builtin, preset and caller record is passed, including a caller record
    /// for a program no message mentions.
    #[test]
    fn build_idl_record_map_passes_everything_without_a_message() {
        let caller_program = solana_pubkey::Pubkey::new_unique().to_string();
        let caller = caller_records_for(
            &caller_program,
            r#"{"instructions":[{"name":"ping","discriminator":[9,9,9,9,9,9,9,9],"accounts":[],"args":[]}],"types":[]}"#,
        );
        assert!(caller.contains_key(&caller_program));

        let map = build_idl_record_map(&caller, None);
        let mut expected: std::collections::BTreeSet<String> =
            builtin_idl_records().keys().cloned().collect();
        expected.extend(
            crate::idl::builtin_programs::preset_idl_program_ids()
                .filter(|id| crate::idl::builtin_programs::preset_idl_record(id).is_some())
                .map(str::to_string),
        );
        expected.extend(caller.keys().cloned());
        let got: std::collections::BTreeSet<String> = map.keys().cloned().collect();
        assert_eq!(got, expected);
        assert!(map.contains_key(&caller_program));
    }

    /// An IDL compiled in under `PRESET_IDL_JSONS` decodes here and reports `Preset`,
    /// with or without a preset visualizer for the program.
    #[test]
    fn compiled_in_idl_decodes_as_preset() {
        let program_id = "H9Cyw2RRHStwtKTAgGPm3nU48xwQ2Scy8u2gjg82dyQQ";
        let idl = crate::idl::builtin_programs::preset_idl_record(program_id)
            .and_then(|record| record.custom_idl.as_ref())
            .expect("Abra backed-token IDL is compiled in");
        let mint = idl
            .instructions
            .iter()
            .find(|instruction| instruction.name == "mint")
            .expect("mint instruction");
        let mut data = mint.discriminator.clone().expect("discriminator");
        data.extend_from_slice(&25_000_000u64.to_le_bytes());
        let user = solana_pubkey::Pubkey::new_unique();
        let accounts = mint
            .accounts
            .iter()
            .map(|account| {
                if account.name == "user" {
                    solana_instruction::AccountMeta::new(user, true)
                } else {
                    solana_instruction::AccountMeta::new(solana_pubkey::Pubkey::new_unique(), false)
                }
            })
            .collect();
        let instruction = solana_instruction::Instruction {
            program_id: program_id.parse().expect("program id"),
            accounts,
            data,
        };
        let message = solana_message::Message::new(&[instruction], Some(&user));
        let message_hex = hex::encode(bincode::serialize(&message).expect("serialize"));

        let output =
            extract_solana_intermediate_output(&message_hex, false, &IdlRegistry::new(), 5_105_000)
                .expect("solana_parser accepts the message");
        let instruction = &output.instructions[0];
        assert_eq!(instruction.program_key, program_id);
        assert_eq!(instruction.registered_source, RegisteredSource::Preset);
        assert!(instruction.solana_json_parsed_data.is_none());
        let parsed = instruction
            .parsed_instruction_data
            .as_ref()
            .expect("decoded with the compiled-in IDL");
        assert_eq!(parsed.instruction_name, "mint");
        assert_eq!(parsed.program_call_args_json, r#"{"amount":25000000}"#);
        assert_eq!(parsed.named_accounts.get("user"), Some(&user.to_string()));
    }
}
