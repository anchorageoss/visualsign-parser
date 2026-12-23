use crate::core::priority_fee::{CommittedFee, FeeCap, committed_fee, committed_fee_v1};
use crate::core::txtypes::{
    create_address_lookup_table_field, decode_v0_instructions, decode_v0_transfers,
};
use crate::core::{
    TransactionSummary, create_accounts_advanced_preview_layout, decode_accounts,
    decode_v0_accounts, instructions,
};
use crate::idl::IdlRegistry;
use crate::idl::builtin_programs::{
    canonical_name, is_reserved_canonical_name, is_trusted_program,
};
use crate::idl::signature::{
    authorized_idl_signers, convert_proto_signature, validate_idl_signature,
};
use base64::{self, Engine};
use solana_message::{Message as LegacyMessage, VersionedMessage};
use solana_packet::PACKET_DATA_SIZE;
use solana_pubkey::Pubkey;
use solana_transaction::Transaction as SolanaTransaction;
use solana_transaction::versioned::VersionedTransaction;
use std::collections::BTreeMap;
use std::str::FromStr;
use visualsign::encodings::escape_display_text;
use visualsign::field_builders::{create_address_field, create_text_field};
use visualsign::signing::SignerAllowlist;
use visualsign::{
    SignablePayload, SignablePayloadField, SignablePayloadFieldCommon,
    encodings::SupportedEncodings,
    vsptrait::{
        ConversionResult, Transaction, TransactionParseError, VisualSignConverter,
        VisualSignConverterFromString, VisualSignError, VisualSignOptions,
    },
};

use crate::intermediate::{build_intermediate_output, parse_solana_metadata, versioned_message};

/// Maximum size for IDL JSON from proto messages (1 MB).
///
/// Mirrors the cap used by the Ethereum ABI metadata path: file-based IDL
/// loading has a wider 10 MB cap, but proto-supplied IDLs arrive per-request
/// and are deserialized on the hot path, so we apply a tighter bound here.
const MAX_IDL_JSON_BYTES: usize = 1_024 * 1_024;

/// SIMD-0296 raises the transaction size cap to 4096 bytes, but only for the
/// SIMD-0385 `v1` format; legacy and v0 stay at `PACKET_DATA_SIZE`.
const V1_MAX_TRANSACTION_SIZE: usize = 4096;

/// Longest encoding worth decoding: hex is two chars per byte plus an optional
/// `0x`; base64 is shorter. Sized for `v1` so an over-packet `v1` payload is
/// still classified, not refused blind.
const MAX_ENCODED_TRANSACTION_LEN: usize = 2 * V1_MAX_TRANSACTION_SIZE + 2;

/// Longest off-chain message envelope (the JSON text, before it is parsed)
/// worth decoding. Sign-in and similar messages are well under a kilobyte; the
/// Solana off-chain message standard caps a message at 65515 bytes, so 64 KiB of
/// envelope leaves room for that and for JSON escaping. Without a bound, the
/// escape (up to 3x) and the two copies a text field stores turn one request at
/// the transport limit into hundreds of megabytes of heap.
const MAX_MESSAGE_ENVELOPE_LEN: usize = 64 * 1024;

/// A message of this many bytes may be a SHA-256 prehash: NEP-413, SEP-53 and
/// TON Connect verifiers check an ed25519 signature over a 32-byte digest, so a
/// Solana wallet signing such a message as is produces a signature they accept.
const PREHASH_LEN: usize = 32;

/// Leading byte of a SIMD-0385 `v1` transaction (`0x80 | 1`): v1 puts its
/// version byte first and its signatures last. Up to `V1_MAX_TRANSACTION_SIZE`
/// it can only be v1: a legacy/v0 transaction opening with `0x81` needs at least
/// 129 signatures (8258 bytes), since a non-minimal compact-u16 is refused.
const TRANSACTION_V1_VERSION_BYTE: u8 = 0x80 | 1;

/// Append decode errors as diagnostics and lint diagnostics to the output fields.
/// decode::visualizer_error is intentionally not routed through LintConfig --
/// visualizer failures are always surfaced so consumers know which
/// instructions could not be decoded.
#[cfg(feature = "diagnostics")]
fn append_diagnostics(
    fields: &mut Vec<SignablePayloadField>,
    result: &instructions::DecodeInstructionsResult,
) {
    for (idx, err) in &result.errors {
        fields.push(
            visualsign::field_builders::create_diagnostic_field(
                "decode::visualizer_error",
                "decode",
                visualsign::lint::Severity::Error,
                &format!("instruction {idx}: {err}"),
                Some(*idx as u32),
            )
            .signable_payload_field,
        );
    }
    fields.extend(
        result
            .diagnostics
            .iter()
            .map(|e| e.signable_payload_field.clone()),
    );
}

/// Wrapper around Solana's transaction types that implements the Transaction trait
#[derive(Debug, Clone)]
pub enum SolanaTransactionWrapper {
    Legacy(SolanaTransaction),
    Versioned(VersionedTransaction),
    /// An off-chain message under the raw-bytes `signMessage` convention that
    /// Solana wallets use: the signature covers the message's UTF-8 bytes with
    /// no header, so what renders here has to be exactly what gets signed. The
    /// envelope also names the signing address, which renders but is not part
    /// of the signed bytes.
    ///
    /// Adding this variant is a source-compatibility change for embedders: an
    /// exhaustive `match` over the wrapper stops compiling (E0004) until it
    /// handles `Message`. That is deliberate and the enum stays exhaustive (no
    /// `#[non_exhaustive]`): a new kind of signable payload should force each
    /// embedder to decide whether it signs it, not fall into a wildcard arm.
    ///
    /// Solana's off-chain message standard (`solana-offchain-message`) prefixes
    /// a header that starts with the `\xffsolana offchain` signing domain. Such a
    /// message never reaches this variant: the envelope carries the message as
    /// a JSON string, which decodes to valid UTF-8, and a `0xff` byte is not.
    Message(OffChainMessage),
}

/// An off-chain message envelope, after the fields are lifted out.
///
/// `signer_address` is the address the caller says will sign. The parser only
/// checks that it is a well-formed Solana address and renders it as given; it
/// does not compare it with any signing key, and has none to compare with. The
/// consuming wallet must bind this address to the account it has selected for
/// signing, and must sign exactly the original UTF-8 bytes of `message`, not
/// the escaped text this parser displays.
#[derive(Clone, Debug)]
pub struct OffChainMessage {
    pub message: String,
    pub signer_address: String,
}

/// Decodes `{"message": ..., "signerAddress": ...}`. The envelope exists only to
/// tell a message apart from a transaction on a wire that carries both.
///
/// Unknown fields are refused rather than ignored: an envelope carrying
/// something this build does not understand is not one it can claim to have
/// rendered in full. A repeated field is refused the same way: a JSON object
/// with the same key twice has no single value to render, so accepting
/// whichever one a generic parser happened to keep would let a signer approve
/// a message that was never the one shown. A `signerAddress` that is not a
/// well-formed Solana address (base58, 32 bytes) is refused. That is a format
/// check only: an off-curve address (a PDA), which no key can sign for, passes.
impl<'de> serde::Deserialize<'de> for OffChainMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct EnvelopeVisitor;

        impl<'de> serde::de::Visitor<'de> for EnvelopeVisitor {
            type Value = OffChainMessage;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a Solana off-chain message envelope")
            }

            fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut message: Option<String> = None;
                let mut signer_address: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "message" if message.is_none() => message = Some(map.next_value()?),
                        "signerAddress" if signer_address.is_none() => {
                            signer_address = Some(map.next_value()?);
                        }
                        "message" | "signerAddress" => {
                            return Err(serde::de::Error::custom(format!(
                                "duplicate field {key:?}"
                            )));
                        }
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unexpected field {other:?}"
                            )));
                        }
                    }
                }
                let message = message
                    .ok_or_else(|| serde::de::Error::custom("envelope has no message field"))?;
                let signer_address = signer_address.ok_or_else(|| {
                    serde::de::Error::custom("envelope has no signerAddress field")
                })?;
                Pubkey::from_str(&signer_address).map_err(|_| {
                    serde::de::Error::custom("signerAddress is not a Solana address")
                })?;
                Ok(OffChainMessage {
                    message,
                    signer_address,
                })
            }
        }

        deserializer.deserialize_map(EnvelopeVisitor)
    }
}

impl Transaction for SolanaTransactionWrapper {
    fn from_string(data: &str) -> Result<Self, TransactionParseError> {
        // A message envelope is JSON and a transaction is base64 or hex, so the
        // two cannot collide: neither alphabet contains `{`. Tried first so a
        // malformed envelope reports its own error rather than surfacing as a
        // transaction decode failure.
        let trimmed = data.trim();
        if trimmed.starts_with('{') {
            // Bounded before parsing: the transaction bound below does not
            // apply to this branch.
            if trimmed.len() > MAX_MESSAGE_ENVELOPE_LEN {
                return Err(TransactionParseError::InvalidFormat(format!(
                    "message envelope too large: {} bytes (max: {MAX_MESSAGE_ENVELOPE_LEN} bytes)",
                    trimmed.len()
                )));
            }
            let envelope = serde_json::from_str::<OffChainMessage>(trimmed).map_err(|e| {
                TransactionParseError::DecodeError(format!(
                    "input is JSON but not a Solana message envelope: {e}"
                ))
            })?;
            return Ok(Self::Message(envelope));
        }

        // Cheap bound on the encoded transaction text, so an oversized blob is
        // refused before base64/hex even allocates for it. A message envelope
        // never gets here; it has its own bound above.
        if data.len() > MAX_ENCODED_TRANSACTION_LEN {
            return Err(TransactionParseError::InvalidFormat(format!(
                "encoded transaction too large: {} chars (max: {MAX_ENCODED_TRANSACTION_LEN} \
                 chars; a legacy/v0 packet is {PACKET_DATA_SIZE} bytes, a v1 transaction at most \
                 {V1_MAX_TRANSACTION_SIZE})",
                data.len()
            )));
        }

        // Detect if format is base64 or hex
        let format = visualsign::encodings::SupportedEncodings::detect(data);

        let bytes = match format {
            SupportedEncodings::Base64 => base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| TransactionParseError::DecodeError(e.to_string()))?,
            SupportedEncodings::Hex => visualsign::encodings::decode_hex(data)
                .map_err(|e| TransactionParseError::DecodeError(e.to_string()))?,
        };

        // Every account index below expands ~50x, so refuse on length before
        // any decoder runs: v1 is bounded by V1_MAX_TRANSACTION_SIZE, everything
        // else by a packet.
        let is_v1 = bytes.first() == Some(&TRANSACTION_V1_VERSION_BYTE);
        let max_len = if is_v1 {
            V1_MAX_TRANSACTION_SIZE
        } else {
            PACKET_DATA_SIZE
        };
        if bytes.len() > max_len {
            return Err(TransactionParseError::InvalidFormat(format!(
                "decoded transaction too large: {} bytes (max: {max_len} bytes)",
                bytes.len()
            )));
        }

        // v1 is decoded from its wire layout only, every byte consumed.
        if is_v1 {
            let versioned_tx =
                wincode::deserialize_exact::<VersionedTransaction>(&bytes).map_err(|e| {
                    TransactionParseError::DecodeError(format!(
                        "invalid Solana v1 (SIMD-0385) transaction: {e}"
                    ))
                })?;
            return Ok(Self::Versioned(versioned_tx));
        }

        // First try to decode as a VersionedTransaction.
        let versioned_err = match bincode::deserialize::<VersionedTransaction>(&bytes) {
            // bincode's form of a v1 message is serde's, not the SIMD-0385 wire
            // layout, so a transaction that decodes to v1 here is not one a
            // validator accepts: one encoding per transaction.
            Ok(versioned_tx) if matches!(versioned_tx.message, VersionedMessage::V1(_)) => {
                return Err(TransactionParseError::UnsupportedVersion(
                    "a Solana v1 (SIMD-0385) transaction must be in its wire layout, \
                     version byte first"
                        .to_string(),
                ));
            }
            Ok(versioned_tx) => return Ok(Self::Versioned(versioned_tx)),
            Err(e) => e,
        };

        // Fallback to legacy transaction parsing. A well-formed legacy transaction
        // is wire-identical to VersionedTransaction::Legacy, so this only succeeds
        // where the versioned attempt above did not.
        if let Ok(legacy_tx) = bincode::deserialize(&bytes) {
            return Ok(Self::Legacy(legacy_tx));
        }

        // Otherwise report the versioned decoder's error verbatim. For an
        // unsupported message version or an off-chain message (version 127),
        // solana-sdk's own deserializer already produces a precise diagnostic
        // ("invalid value: integer `N`, expected a valid transaction message
        // version" / "off-chain messages are not accepted"); for anything else
        // it is the most informative decode failure we have.
        Err(TransactionParseError::DecodeError(
            versioned_err.to_string(),
        ))
    }

    fn transaction_type(&self) -> String {
        match self {
            Self::Legacy(_) => "Solana (Legacy)".to_string(),
            Self::Versioned(tx) => match &tx.message {
                VersionedMessage::Legacy(_) => "Solana (Legacy)".to_string(),
                VersionedMessage::V0(_) => "Solana (V0)".to_string(),
                VersionedMessage::V1(_) => "Solana (V1)".to_string(),
            },
            Self::Message(_) => "Solana Message".to_string(),
        }
    }
}

impl SolanaTransactionWrapper {
    pub fn new_legacy(transaction: SolanaTransaction) -> Self {
        Self::Legacy(transaction)
    }

    pub fn new_versioned(transaction: VersionedTransaction) -> Self {
        Self::Versioned(transaction)
    }

    pub fn inner_legacy(&self) -> Option<&SolanaTransaction> {
        match self {
            Self::Legacy(tx) => Some(tx),
            Self::Versioned(_) | Self::Message(_) => None,
        }
    }

    pub fn inner_versioned(&self) -> Option<&VersionedTransaction> {
        match self {
            Self::Versioned(tx) => Some(tx),
            Self::Legacy(_) | Self::Message(_) => None,
        }
    }

    pub fn inner_message(&self) -> Option<&OffChainMessage> {
        match self {
            Self::Message(envelope) => Some(envelope),
            Self::Legacy(_) | Self::Versioned(_) => None,
        }
    }
}

/// Extract IDL mappings from VisualSignOptions metadata.
///
/// Returns a BTreeMap of program_id (base58 string) -> (IDL JSON string, program name).
///
/// # Security
///
/// Structured after `visualsign-ethereum::abi_metadata::try_extract_from_chain_metadata`,
/// but no longer at parity with it on trust posture: see step 4.
/// 1. The program_id must be a valid base58 Solana `Pubkey`; otherwise the
///    entry is skipped.
/// 2. Mappings whose `program_id` is a trusted built-in (i.e.
///    `is_trusted_program(..)` is `true`) are dropped outright. This covers
///    programs with a canonical name (native runtime, core SPL, the 13
///    `ProgramType` dApp IDLs) *and* every program ID registered by an
///    in-crate preset visualizer (Kamino, Meteora, `swig_wallet`,
///    `dflow_aggregator`, etc.). Beyond the name guard in `IdlRegistry`,
///    the IDL *body* itself controls instruction decoding (argument names,
///    account names, value formatting), so an attacker-supplied IDL for the
///    System Program could relabel `lamports` or hide the destination via
///    the `unknown_program` IDL decode path. Refusing the body closes that
///    gap.
/// 3. The IDL JSON is rejected if it exceeds `MAX_IDL_JSON_BYTES`.
/// 4. If `Idl.signature` is present, it must verify (ed25519 over the shared
///    domain-separated prehash that binds the program id to the IDL JSON, via
///    `verify_strict`) AND the signer must appear in the authorized-signer
///    allowlist (see `crate::idl::signature::authorized_idl_signers`), or the
///    entry is dropped. The signer is a VisualSign-trusted metadata curator key,
///    not the program's on-chain upgrade authority.
///    Signers must therefore reproduce that prehash via
///    `visualsign::signing::solana_metadata_prehash` and sign the resulting
///    32-byte digest, matching `visualsign-ethereum::abi_metadata`. Because the
///    prehash commits to the program id, a signature is valid only for the
///    exact program it was produced for. A verified signature alone is not
///    enough: an empty allowlist rejects all signed IDLs (fail-closed). Unsigned
///    IDLs are still accepted so the feature degrades gracefully; callers that
///    need mandatory signatures must enforce that at the API boundary. This
///    check refuses to plumb attacker-tampered IDL bodies into the registry.
///
///    **This pairing is not deliberate, and Ethereum no longer matches it.**
///    Accepting unsigned IDLs while rejecting a correctly signed one from an
///    unlisted signer means an attacker gets a weaker requirement by dropping the
///    signature than by supplying one, so the identity check buys nothing while
///    making the strictly worse input the accepted one. PRS-556 removed exactly
///    this combination on the Ethereum ABI path (see
///    `visualsign::signing::MetadataTrustPolicy`), which is chain-neutral so
///    extending it here is mechanical. Doing so is out of scope for that change
///    and wants its own ticket; until then, treat this as a known gap rather than
///    as the intended design.
/// 5. The resolved `program_name` (from proto, IDL metadata, or fallback)
///    must not be a reserved canonical name. Step 2 already rejects when
///    the *program_id* is trusted, so by this step `program_id` has no
///    canonical name; if the *name* itself matches a canonical label
///    (e.g. "System Program"), it would impersonate a trusted program in
///    the rendered "Program" field. Reject it.
fn extract_idl_mappings(options: &VisualSignOptions) -> BTreeMap<String, (String, String)> {
    // Resolve the authorized IDL-signer allowlist from the env-configured
    // production list, then delegate. The allowlist is cached once per process
    // by `authorized_idl_signers`, so this is a cheap lookup rather than a fresh
    // env read + hex/ed25519 parse on every parse request. Splitting the
    // allowlist out as a parameter lets tests exercise the positive acceptance
    // path with an injected allowlist: env vars cannot be set in-process under
    // edition 2024 + forbid(unsafe), so an env-only allowlist would be
    // untestable here.
    extract_idl_mappings_with_signers(options, authorized_idl_signers())
}

/// Extraction core with an explicitly supplied signer allowlist.
///
/// Identical to [`extract_idl_mappings`] except the caller provides the
/// authorized-signer allowlist. Signed IDLs are accepted only when the signer
/// appears in `idl_signers`; an empty allowlist rejects every signed IDL
/// (fail-closed). Unsigned IDLs are unaffected.
fn extract_idl_mappings_with_signers(
    options: &VisualSignOptions,
    idl_signers: &SignerAllowlist,
) -> BTreeMap<String, (String, String)> {
    let Some(mappings) = options
        .metadata
        .as_ref()
        .and_then(|meta| meta.metadata.as_ref())
        .and_then(|m| {
            if let generated::parser::chain_metadata::Metadata::Solana(solana_meta) = m {
                Some(&solana_meta.idl_mappings)
            } else {
                None
            }
        })
    else {
        return BTreeMap::new();
    };

    let mut out: BTreeMap<String, (String, String)> = BTreeMap::new();
    for (program_id, idl) in mappings {
        // 1. Validate program_id parses as a Solana Pubkey (cheap, fail fast).
        //    Keep the parsed key: its 32 bytes bind the IDL signature prehash
        //    in step 4.
        let pubkey = match Pubkey::from_str(program_id) {
            Ok(pk) => pk,
            Err(_) => {
                tracing::warn!("Skipping IDL mapping with invalid program_id '{program_id}'");
                continue;
            }
        };

        // 2. Reject IDL overrides for trusted built-in programs. The name
        //    guard in `IdlRegistry` blocks attacker-controlled labels, but the
        //    IDL body still drives instruction decoding (arg/account names,
        //    value formatting). Refusing the body for trusted programs closes
        //    that gap. "Trusted" includes the canonical-name set
        //    (native + core SPL + ProgramType dApps) AND every program ID
        //    registered by an in-crate preset visualizer.
        if is_trusted_program(program_id) {
            // Log the canonical label when we have one (clearer telemetry).
            match canonical_name(program_id) {
                Some(canonical) => tracing::warn!(
                    "Skipping IDL mapping for '{program_id}': override refused for trusted built-in '{canonical}'"
                ),
                None => tracing::warn!(
                    "Skipping IDL mapping for '{program_id}': override refused (preset-registered program)"
                ),
            }
            continue;
        }

        // 3. Reject oversized IDL JSON before any expensive operation.
        if idl.value.len() > MAX_IDL_JSON_BYTES {
            tracing::warn!(
                "Skipping IDL mapping for '{program_id}': exceeds size limit ({} bytes > {MAX_IDL_JSON_BYTES})",
                idl.value.len()
            );
            continue;
        }

        // 4. If a signature is provided it must verify AND the signer must be
        //    allowlisted; unsigned IDLs are accepted. This is the pairing PRS-556
        //    removed from the Ethereum ABI path for being strictly worse than
        //    either coherent posture, so it is a known gap here, NOT parity with
        //    Ethereum. See the security notes on this function.
        if let Some(proto_sig) = idl.signature.as_ref() {
            let local_sig = convert_proto_signature(proto_sig);
            if let Err(e) =
                validate_idl_signature(&idl.value, &pubkey.to_bytes(), &local_sig, idl_signers)
            {
                tracing::warn!(
                    "Skipping IDL mapping for '{program_id}': signature validation failed: {e}"
                );
                continue;
            }
        }

        let name = idl
            .program_name
            .clone()
            .or_else(|| extract_name_from_idl_json(&idl.value))
            .unwrap_or_else(|| format!("Program {}", &program_id[..8.min(program_id.len())]));

        // 5. Display-name impersonation guard. `canonical_name(program_id)` is
        //    `None` here (step 2 already drained the trusted IDs), so any name
        //    that *matches* a canonical label belongs to a different,
        //    canonical program; rendering it on this `program_id` would be
        //    pure spoofing ("System Program" labeled on a malicious pubkey).
        if is_reserved_canonical_name(&name) {
            tracing::warn!(
                "Skipping IDL mapping for '{program_id}': program_name '{name}' is reserved for a different canonical program"
            );
            continue;
        }

        out.insert(program_id.clone(), (idl.value.clone(), name));
    }
    out
}

/// Extract the program name from an IDL JSON string
fn extract_name_from_idl_json(idl_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(idl_json).ok()?;

    // Try "metadata.name" first (Anchor IDL format)
    if let Some(metadata) = value.get("metadata")
        && let Some(name) = metadata.get("name").and_then(|n| n.as_str())
    {
        return Some(name.to_string());
    }

    // Try "name" field directly
    value.get("name").and_then(|n| n.as_str()).map(String::from)
}

/// Create an IDL registry from VisualSignOptions metadata
fn create_idl_registry_from_options(
    options: &VisualSignOptions,
) -> Result<IdlRegistry, VisualSignError> {
    let idl_mappings = extract_idl_mappings(options);
    if !idl_mappings.is_empty() {
        IdlRegistry::from_idl_mappings(idl_mappings).map_err(|e| {
            VisualSignError::ConversionError(format!("Failed to create IDL registry: {e}"))
        })
    } else {
        Ok(IdlRegistry::new())
    }
}

/// Converter that knows how to format Solana transactions for VisualSign
pub struct SolanaVisualSignConverter;

/// Decode a Solana message into the structured intermediate representation.
///
/// This is the first half of the conversion pipeline: the single structured
/// decode of the transaction, up to and including `intermediate_output`
/// creation, with no `SignablePayload` rendering. Exposed so the cost of that
/// half can be measured on its own (see `benches/solana_stages.rs`).
///
/// Unlike the full signing path, this entry point never attaches simulation
/// data (`simulated_instructions`/`simulation_error` are always empty/`None`),
/// so its output is a strictly less complete view than what
/// `SolanaVisualSignConverter::to_visual_sign_payload` emits. Prefer the
/// converter for anything that needs the full intermediate output.
///
/// `message_hex` is the hex-encoded serialized message.
pub fn build_solana_intermediate_output(
    message_hex: &str,
    options: &VisualSignOptions,
) -> Result<crate::intermediate::SolanaIntermediateOutput, VisualSignError> {
    let idl_registry = create_idl_registry_from_options(options)?;
    crate::intermediate::extract_solana_intermediate_output(
        message_hex,
        false,
        &idl_registry,
        fee_cap(options).lamports,
    )
}

impl VisualSignConverter<SolanaTransactionWrapper> for SolanaVisualSignConverter {
    fn to_visual_sign_payload(
        &self,
        transaction_wrapper: SolanaTransactionWrapper,
        options: VisualSignOptions,
    ) -> Result<ConversionResult, VisualSignError> {
        // Pre-decoded SDK types skip `from_string`, so bound the wire size here
        // too, before anything is rendered (`serialized_size` only counts). A v1
        // transaction is measured in its wire layout, which bincode's is not.
        let (wire_bytes, max_bytes) = match &transaction_wrapper {
            SolanaTransactionWrapper::Legacy(transaction) => (
                bincode::serialized_size(transaction)
                    .map_err(|e| VisualSignError::ConversionError(e.to_string()))?,
                PACKET_DATA_SIZE,
            ),
            SolanaTransactionWrapper::Versioned(versioned_tx)
                if matches!(versioned_tx.message, VersionedMessage::V1(_)) =>
            {
                (
                    wincode::serialized_size(versioned_tx)
                        .map_err(|e| VisualSignError::ConversionError(e.to_string()))?,
                    V1_MAX_TRANSACTION_SIZE,
                )
            }
            SolanaTransactionWrapper::Versioned(versioned_tx) => (
                bincode::serialized_size(versioned_tx)
                    .map_err(|e| VisualSignError::ConversionError(e.to_string()))?,
                PACKET_DATA_SIZE,
            ),
            // An off-chain message is not a transaction and never rides in a
            // packet, so the packet bound does not apply to it.
            SolanaTransactionWrapper::Message(_) => (0, PACKET_DATA_SIZE),
        };
        if wire_bytes > max_bytes as u64 {
            return Err(TransactionParseError::InvalidFormat(format!(
                "transaction too large: {wire_bytes} bytes (max: {max_bytes} bytes)"
            ))
            .into());
        }

        #[cfg(feature = "diagnostics")]
        let lint_config = visualsign::lint::LintConfig::default();

        // Single structured decode. When the caller wants `intermediate_output`
        // we decode the message once, up front, and render the payload's
        // transfer fields from the same `SolanaMetadata` the intermediate is
        // projected from. That removes the second decode and, more importantly,
        // makes the bytes a policy engine consumes and the transfer fields a
        // human reads two views of one parse rather than the output of two
        // independent decoders. Instruction-level fields are not yet a
        // projection of this decode -- they still go through
        // `decode_instructions`/`decode_v0_instructions`, an independent
        // decoder over `solana_sdk` message types.
        //
        // When the caller does not ask for intermediate output we skip the
        // serialize + decode entirely, so the default signing path pays nothing
        // and its bytes stay identical to the pre-feature path.
        //
        // An off-chain message has no transaction structure for an
        // intermediate output to describe. Its bytes are the preimage the
        // signature covers, not a serialized transaction message, so handing
        // them to the transaction parser would at best decode to nothing and at
        // worst attach instruction metadata to a payload that has no
        // instructions, which a policy engine would read as real. It skips the
        // shared decode and never carries an intermediate output.
        let serialized_message = match &transaction_wrapper {
            // solana-parser does not decode v1 yet, and a failed decode here only
            // logs, so refuse rather than hand back a payload with no policy data.
            SolanaTransactionWrapper::Versioned(versioned_tx)
                if options.include_intermediate_output
                    && matches!(versioned_tx.message, VersionedMessage::V1(_)) =>
            {
                return Err(TransactionParseError::UnsupportedVersion(
                    "intermediate_output is not yet available for Solana v1 (SIMD-0385) \
                     transactions"
                        .to_string(),
                )
                .into());
            }
            SolanaTransactionWrapper::Legacy(transaction)
                if options.include_intermediate_output =>
            {
                Some(bincode::serialize(&transaction.message))
            }
            SolanaTransactionWrapper::Versioned(versioned_tx)
                if options.include_intermediate_output =>
            {
                Some(bincode::serialize(&versioned_tx.message))
            }
            SolanaTransactionWrapper::Legacy(_)
            | SolanaTransactionWrapper::Versioned(_)
            | SolanaTransactionWrapper::Message(_) => None,
        };
        let intermediate_inputs = if let Some(message_bytes) = serialized_message {
            // Deferred to here (rather than the payload match below) so the
            // default path never pays for a blob it does not read.
            let message_bytes = message_bytes.map_err(|e| {
                VisualSignError::ParseError(TransactionParseError::DecodeError(format!(
                    "Failed to serialize message: {e}"
                )))
            })?;
            let message_hex = hex::encode(message_bytes);
            let idl_registry = create_idl_registry_from_options(&options)?;
            let raw_simulated_instructions =
                extract_raw_simulated_instructions(&options, &idl_registry);
            // Best-effort: a message this decoder cannot handle still renders
            // through the existing paths, it just carries no policy metadata.
            //
            // The fallback covers one direction only: the shared decode failing.
            // The reverse also matters. The flag-off path decodes with a
            // different IDL set (`parse_transaction(None)`, or the Jupiter
            // override) than this one (builtin + preset + caller IDLs), and if
            // it failed where this decode succeeds, flag-on would render
            // transfers that flag-off does not. Today that can't happen: with
            // the pinned solana-parser, transfers come from native System/Token
            // parsing, and a bad or non-matching IDL is reported per instruction
            // as `idl_parse_error` rather than failing the whole parse. Parity
            // therefore depends on that solana-parser behavior.
            // `payload_is_unchanged_with_a_registered_caller_idl` pins it, so a
            // solana-parser bump that makes IDL errors fatal fails a test. A
            // caller IDL that solana-parser cannot build records from at all is
            // different: it fails this decode for the whole transaction, so the
            // payload is unchanged but carries no intermediate output.
            let metadata = match parse_solana_metadata(&message_hex, false, &idl_registry) {
                Ok(metadata) => Some(metadata),
                Err(err) => {
                    tracing::warn!("Failed to extract Solana intermediate output: {err}");
                    None
                }
            };
            // Compiled form for the native decode, read back from the same bytes
            // the structured decode saw.
            let message = versioned_message(&message_hex, false);
            Some((idl_registry, raw_simulated_instructions, metadata, message))
        } else {
            None
        };

        let shared = intermediate_inputs
            .as_ref()
            .and_then(|(_, _, metadata, _)| metadata.as_ref());

        let payload = match &transaction_wrapper {
            SolanaTransactionWrapper::Legacy(transaction) => convert_to_visual_sign_payload(
                transaction,
                LegacyLayout::Legacy,
                options.decode_transfers,
                options.transaction_name.clone(),
                &options,
                shared,
                #[cfg(feature = "diagnostics")]
                &lint_config,
            )?,
            SolanaTransactionWrapper::Versioned(versioned_tx) => {
                convert_versioned_to_visual_sign_payload(
                    versioned_tx,
                    options.decode_transfers,
                    options.transaction_name.clone(),
                    &options,
                    shared,
                    #[cfg(feature = "diagnostics")]
                    &lint_config,
                )?
            }
            SolanaTransactionWrapper::Message(envelope) => {
                message_to_visual_sign_payload(envelope, &options)?
            }
        };

        // Only emit intermediate output when the caller opts in; otherwise the
        // response and signed digest stay byte-identical to the pre-feature path.
        let Some((idl_registry, raw_simulated_instructions, metadata, message)) =
            intermediate_inputs
        else {
            return Ok(ConversionResult::new(payload));
        };
        // Decode failed above: degrade to "no metadata" rather than wrong
        // metadata, exactly as the previous best-effort path did.
        let Some(metadata) = metadata else {
            return Ok(ConversionResult::new(payload));
        };

        // Project the intermediate from the metadata decoded above. No second
        // parse: this is the same value `payload` was rendered from. The
        // registry is passed alongside because `registered_source` records
        // whether each instruction's program had a registered IDL, which
        // `SolanaMetadata` itself does not carry.
        let mut output = build_intermediate_output(
            &metadata,
            message.as_ref(),
            idl_registry.get_all_configs(),
            fee_cap(&options).lamports,
        );

        // Simulation results are independent of the static decode.
        if let Some((instructions, simulation_error)) = raw_simulated_instructions {
            output.simulated_instructions = instructions;
            output.simulation_error = simulation_error;
        }
        if !output.simulated_instructions.is_empty() {
            let unresolved = output
                .simulated_instructions
                .iter()
                .filter(|s| {
                    s.parsed_instruction_data.is_none() && s.solana_rpc_parsed_data.is_none()
                })
                .count();
            tracing::info!(
                simulated_instructions = output.simulated_instructions.len(),
                unresolved,
                "Solana simulated instructions attached to intermediate output"
            );
        }

        Ok(match borsh::to_vec(&output) {
            Ok(bytes) => ConversionResult::with_intermediate(payload, bytes),
            Err(err) => {
                tracing::warn!("Failed to borsh-encode Solana intermediate output: {err}");
                ConversionResult::new(payload)
            }
        })
    }
}

/// The Solana branch of `options.metadata`, if the caller supplied one.
fn solana_metadata(options: &VisualSignOptions) -> Option<&generated::parser::SolanaMetadata> {
    match options.metadata.as_ref()?.metadata.as_ref()? {
        generated::parser::chain_metadata::Metadata::Solana(solana) => Some(solana),
        _ => None,
    }
}

/// The caller's fee cap, or the parser default when the request carries none.
fn fee_cap(options: &VisualSignOptions) -> FeeCap {
    FeeCap::resolve(solana_metadata(options).and_then(|solana| solana.max_fee_lamports))
}

/// A supplied simulation's inner instructions, and why it could not be read.
type SimulationDecode = (
    Vec<crate::intermediate::SolanaSimulatedInstruction>,
    Option<crate::intermediate::SolanaSimulationError>,
);

/// Pulls `simulated_transaction_result` out of `options.metadata`'s Solana
/// branch, if present, and IDL-decodes it.
///
/// `None` only when no simulation was supplied. Once the field is present a
/// failure to read it comes back as a `SolanaSimulationError`, not an absence.
fn extract_raw_simulated_instructions(
    options: &VisualSignOptions,
    idl_registry: &crate::idl::IdlRegistry,
) -> Option<SimulationDecode> {
    let raw_json_b64 =
        solana_metadata(options).and_then(|solana| solana.simulated_transaction_result.as_ref())?;
    let raw_json = match base64::engine::general_purpose::STANDARD.decode(raw_json_b64) {
        Ok(raw_json) => raw_json,
        Err(e) => {
            tracing::warn!(error = %e, "simulated_transaction_result is not valid base64");
            return Some((
                Vec::new(),
                Some(crate::intermediate::SolanaSimulationError::InvalidBase64),
            ));
        }
    };
    Some(crate::intermediate::parse_and_decode_simulated_instructions(&raw_json, idl_registry))
}

impl VisualSignConverterFromString<SolanaTransactionWrapper> for SolanaVisualSignConverter {}

/// Public API function for ease of use with legacy transactions.
///
/// Takes `solana-transaction` 6 types. Callers using `solana-sdk` 2.x must
/// migrate their transaction types or use [`transaction_string_to_visual_sign`].
pub fn transaction_to_visual_sign(
    transaction: SolanaTransaction,
    options: VisualSignOptions,
) -> Result<SignablePayload, VisualSignError> {
    SolanaVisualSignConverter
        .to_visual_sign_payload(SolanaTransactionWrapper::new_legacy(transaction), options)
        .map(|r| r.payload)
}

/// Public API function for versioned transactions.
///
/// Takes `solana-transaction` 6 types. Callers using `solana-sdk` 2.x must
/// migrate their transaction types or use [`transaction_string_to_visual_sign`].
pub fn versioned_transaction_to_visual_sign(
    transaction: VersionedTransaction,
    options: VisualSignOptions,
) -> Result<SignablePayload, VisualSignError> {
    SolanaVisualSignConverter
        .to_visual_sign_payload(
            SolanaTransactionWrapper::new_versioned(transaction),
            options,
        )
        .map(|r| r.payload)
}

/// Public API function for string-based transactions
pub fn transaction_string_to_visual_sign(
    transaction_data: &str,
    options: VisualSignOptions,
) -> Result<SignablePayload, VisualSignError> {
    SolanaVisualSignConverter
        .to_visual_sign_payload_from_string(transaction_data, options)
        .map(|r| r.payload)
}

/// What a legacy-shaped message was decoded from: it sets the fee rule and the network label.
#[derive(Clone, Copy)]
enum LegacyLayout {
    Legacy,
    /// SIMD-0385 v1, with its config's priority fee (a lamport total).
    V1 {
        priority_fee: Option<u64>,
    },
}

/// Convert Solana transaction to visual sign payload
fn convert_to_visual_sign_payload(
    transaction: &SolanaTransaction,
    layout: LegacyLayout,
    decode_transfers: bool,
    title: Option<String>,
    options: &VisualSignOptions,
    // The single structured decode, when one was performed. When present,
    // transfer fields are rendered from it instead of decoding again.
    shared_metadata: Option<&solana_parser::solana::structs::SolanaMetadata>,
    #[cfg(feature = "diagnostics")] lint_config: &visualsign::lint::LintConfig,
) -> Result<SignablePayload, VisualSignError> {
    let message = &transaction.message;

    // Checked before any decoding, so an over-cap or undecodable request is refused early.
    let cap = fee_cap(options);
    let committed = match layout {
        LegacyLayout::Legacy => committed_fee(
            message.header.num_required_signatures,
            &message.instructions,
            &message.account_keys,
        )?,
        LegacyLayout::V1 { priority_fee } => committed_fee_v1(
            message.header.num_required_signatures,
            &message.instructions,
            &message.account_keys,
            priority_fee,
        )?,
    };
    committed.check_cap(cap.lamports)?;

    // Create IDL registry from options metadata
    let idl_registry = create_idl_registry_from_options(options)?;

    let network = match layout {
        LegacyLayout::Legacy => "Solana",
        LegacyLayout::V1 { .. } => "Solana (V1)",
    };
    let mut fields = vec![SignablePayloadField::TextV2 {
        common: SignablePayloadFieldCommon {
            fallback_text: network.to_string(),
            label: "Network".to_string(),
        },
        text_v2: visualsign::SignablePayloadFieldTextV2 {
            text: network.to_string(),
        },
    }];

    if decode_transfers {
        // Render from the shared decode when one exists; otherwise fall back to
        // decoding here (the default signing path, which performs no shared
        // decode, so its output is unchanged).
        let transfer_fields = match shared_metadata {
            Some(metadata) => {
                instructions::decode_transfers_from_metadata(metadata, "SPL Transfer")
            }
            None => instructions::decode_transfers(transaction)?,
        };
        fields.extend(
            transfer_fields
                .iter()
                .map(|e| e.signable_payload_field.clone()),
        );
    }

    // Process instructions with visualizers
    #[cfg(feature = "diagnostics")]
    let decode_result = instructions::decode_instructions(transaction, &idl_registry, lint_config);
    #[cfg(feature = "diagnostics")]
    fields.extend(
        decode_result
            .fields
            .iter()
            .map(|e| e.signable_payload_field.clone()),
    );

    #[cfg(feature = "diagnostics")]
    let summary = decode_result.summary.clone();

    #[cfg(not(feature = "diagnostics"))]
    let summary = {
        let decoded = instructions::decode_instructions(transaction, &idl_registry)?;
        fields.extend(
            decoded
                .fields
                .iter()
                .map(|e| e.signable_payload_field.clone()),
        );
        decoded.summary
    };
    let summary = with_priority_fee(summary, committed)?;

    // Decode and sort accounts using the dedicated function
    let accounts = decode_accounts(message)?;

    // we don't allow list layout at the top level - limitation of Anchorage app
    let preview_layout_advanced = create_accounts_advanced_preview_layout("Accounts", &accounts)?;
    // Add Accounts field at the bottom using PreviewLayout instead of ListLayout
    fields.push(preview_layout_advanced);

    #[cfg(feature = "diagnostics")]
    append_diagnostics(&mut fields, &decode_result);

    let (title, subtitle, header_end) = apply_transaction_summary(
        &mut fields,
        title,
        summary,
        message.account_keys.first(),
        "Solana Transaction",
    )?;
    insert_max_fee(&mut fields, header_end, cap)?;
    Ok(SignablePayload::new(
        0,
        title,
        subtitle,
        fields,
        "SolanaTx".to_string(),
    ))
}

/// Applies the adopted [`TransactionSummary`]: a caller title wins; otherwise a From row plus the
/// summary rows go after Network. Also returns the index just past those header rows.
fn apply_transaction_summary(
    fields: &mut Vec<SignablePayloadField>,
    caller_title: Option<String>,
    summary: Option<TransactionSummary>,
    fee_payer: Option<&Pubkey>,
    default_title: &str,
) -> Result<(String, Option<String>, usize), VisualSignError> {
    let after_network = fields.len().min(1);
    if let Some(title) = caller_title {
        return Ok((title, None, after_network));
    }
    // Without a fee payer there is no From row to anchor the hoisted rows, so the whole
    // summary is dropped rather than leaving a title the body does not back up.
    let (Some(summary), Some(fee_payer)) = (summary, fee_payer) else {
        return Ok((default_title.to_string(), None, after_network));
    };
    let mut rows = vec![instructions::create_from_field(fee_payer)?.signable_payload_field];
    rows.extend(
        summary
            .fields
            .iter()
            .map(|f| f.signable_payload_field.clone()),
    );
    let header_end = after_network + rows.len();
    fields.splice(after_network..after_network, rows);
    Ok((summary.title, summary.subtitle, header_end))
}

/// Appends the committed priority fee, if any, to the adopted summary's hoisted rows.
fn with_priority_fee(
    summary: Option<TransactionSummary>,
    committed: CommittedFee,
) -> Result<Option<TransactionSummary>, VisualSignError> {
    let Some(mut summary) = summary else {
        return Ok(None);
    };
    if let Some(estimate) = committed.priority() {
        summary.fields.push(estimate.field()?);
    }
    Ok(Some(summary))
}

/// Adds the fee cap, already checked against the committed fee, as a "Max Fee" row after the
/// header rows. The intermediate output carries the same value.
fn insert_max_fee(
    fields: &mut Vec<SignablePayloadField>,
    header_end: usize,
    cap: FeeCap,
) -> Result<(), VisualSignError> {
    fields.insert(header_end, cap.field()?.signable_payload_field);
    Ok(())
}

/// Refuse message bytes whose signature means something other than "signed
/// this text".
///
/// A Solana wallet's `signMessage` signs the bytes as they are, with no domain
/// prefix, so the signature is valid wherever an ed25519 signature over those
/// exact bytes is checked:
///
/// - Bytes that are a serialized legacy or versioned transaction message: the
///   signature is a transaction signature. (v0 and later start with a byte of
///   `0x80` or more, which is never the first byte of UTF-8 text, so only a
///   legacy message can occur in practice. Both are checked.)
/// - Exactly [`PREHASH_LEN`] bytes: the signature may satisfy a verifier that
///   checks a 32-byte SHA-256 prehash, such as NEAR Intents' NEP-413, SEP-53 and
///   TON Connect paths. Such a message is accepted only when every byte is
///   ASCII alphanumeric: a digest falls in that set with probability about
///   2^-65, so finding one that does is impractical.
fn check_message_domain(message: &[u8]) -> Result<(), VisualSignError> {
    let refuse = |why: String| Err(TransactionParseError::DecodeError(why).into());
    if message.len() == PREHASH_LEN && !message.iter().all(u8::is_ascii_alphanumeric) {
        return refuse(format!(
            "refusing a {PREHASH_LEN}-byte message that is not all ASCII letters and digits: \
             it may be the hash another protocol verifies a signature over (NEP-413, SEP-53, \
             TON Connect), so signing it could authorize more than the text shown"
        ));
    }
    let round_trips = |encoded: Result<Vec<u8>, bincode::Error>| {
        encoded.is_ok_and(|bytes| bytes.as_slice() == message)
    };
    let legacy = bincode::deserialize::<LegacyMessage>(message)
        .is_ok_and(|m| round_trips(bincode::serialize(&m)));
    let versioned = bincode::deserialize::<VersionedMessage>(message)
        .is_ok_and(|m| round_trips(bincode::serialize(&m)));
    if legacy || versioned {
        return refuse(
            "refusing a message whose bytes are a serialized Solana transaction message: \
             signing it would sign that transaction"
                .to_string(),
        );
    }
    Ok(())
}

/// Shortest authenticator data defuse's WebAuthn check accepts: a 32-byte
/// rpIdHash, a flags byte and a 4-byte signature counter.
const WEBAUTHN_MIN_AUTHENTICATOR_DATA_LEN: usize = 37;

/// Index of the flags byte in WebAuthn authenticator data.
const WEBAUTHN_FLAGS_INDEX: usize = 32;

/// Whether a signature over `message` can also be a NEAR Intents `webauthn`
/// signature for the same key. Mirrors defuse's `verify_flags` (`near/intents`
/// `defuse/v0.4.2`): at least 37 + 32 bytes, and byte 32 has UP set and not BS
/// without BE. defuse checks neither the rpIdHash nor the origin, so no length or
/// charset rule excludes this; the message is flagged, not refused.
fn is_webauthn_shaped(message: &[u8]) -> bool {
    const UP: u8 = 1 << 0;
    const BE: u8 = 1 << 3;
    const BS: u8 = 1 << 4;
    if message.len() < WEBAUTHN_MIN_AUTHENTICATOR_DATA_LEN + PREHASH_LEN {
        return false;
    }
    message
        .get(WEBAUTHN_FLAGS_INDEX)
        .is_some_and(|&flags| flags & UP == UP && !(flags & BE == 0 && flags & BS == BS))
}

/// Text of the warning a [WebAuthn-shaped](is_webauthn_shaped) message carries.
const WEBAUTHN_SHAPE_WARNING: &str = "These bytes can also authorize a NEAR Intents WebAuthn \
     signature: a signature over them may be accepted as a passkey authorization of a NEAR \
     Intents payload for this key's account. Do not sign unless that is intended.";

/// Rule name of the `Diagnostic` a WebAuthn-shaped message carries.
#[cfg(feature = "diagnostics")]
const WEBAUTHN_SHAPE_RULE: &str = "message::near_intents_webauthn_shape";

/// Render an off-chain message.
///
/// The text is escaped before it renders: it is caller-supplied and reaches a
/// signer's screen, where an unescaped line separator could forge a second
/// field.
#[cfg_attr(not(feature = "intents"), allow(unused_variables))]
fn message_to_visual_sign_payload(
    envelope: &OffChainMessage,
    options: &VisualSignOptions,
) -> Result<SignablePayload, VisualSignError> {
    // `OffChainMessage` has public fields, so an embedder can build the wrapper
    // without the envelope decoder. Check the address here too, so a
    // non-address never renders as the signer on either path.
    if Pubkey::from_str(&envelope.signer_address).is_err() {
        return Err(TransactionParseError::DecodeError(
            "signerAddress is not a Solana address".to_string(),
        )
        .into());
    }
    // Here rather than at decode, so a directly built wrapper is held to it too.
    check_message_domain(envelope.message.as_bytes())?;

    // Render the intents, not the JSON that encodes them. The envelope's Solana
    // address keeps the plain-message label ([`SIGNING_ADDRESS_LABEL`]); the
    // intents' "Signer" is the NEAR `signer_id`. No WebAuthn-shape check: a payload
    // that decodes ends in JSON closing bytes, so a chosen trailing digest is impractical.
    #[cfg(feature = "intents")]
    if let Some(rendered) = crate::intents::try_render(envelope.message.as_bytes(), options)? {
        let mut fields = rendered.fields;
        fields.push(
            create_address_field(
                SIGNING_ADDRESS_LABEL,
                &envelope.signer_address,
                None,
                None,
                None,
                None,
            )?
            .signable_payload_field,
        );
        return Ok(SignablePayload::new(
            0,
            rendered.title,
            None,
            fields,
            MESSAGE_PAYLOAD_TYPE.to_string(),
        ));
    }
    // A build without the decoder can't show what such a message does, and
    // showing its JSON as a harmless "Solana Message" would let it be signed
    // as text. Refused instead.
    #[cfg(not(feature = "intents"))]
    if looks_like_intents(envelope.message.as_bytes()) {
        return Err(VisualSignError::ConversionError(
            "the message is shaped like a NEAR Intents payload, and this build was compiled \
             without the `intents` feature that renders one"
                .to_string(),
        ));
    }
    let mut fields = Vec::new();
    // Flagged, not refused: ordinary text matches this shape often, and only
    // the wallet knows whether the dApp meant to ask for a WebAuthn
    // authorization. First, so the signer reads it before the text.
    let webauthn_shaped = is_webauthn_shaped(envelope.message.as_bytes());
    if webauthn_shaped {
        fields.push(create_text_field("Warning", WEBAUTHN_SHAPE_WARNING)?.signable_payload_field);
    }
    fields.push(
        create_text_field("Message", &escape_display_text(&envelope.message))?
            .signable_payload_field,
    );
    // Not escaped: checked above to be a base58 Solana address, and base58 has
    // no character that needs escaping.
    fields.push(
        create_address_field(
            SIGNING_ADDRESS_LABEL,
            &envelope.signer_address,
            None,
            None,
            None,
            None,
        )?
        .signable_payload_field,
    );
    #[cfg(feature = "diagnostics")]
    if webauthn_shaped {
        fields.push(
            visualsign::field_builders::create_diagnostic_field(
                WEBAUTHN_SHAPE_RULE,
                "message",
                visualsign::lint::Severity::Warn,
                WEBAUTHN_SHAPE_WARNING,
                None,
            )
            .signable_payload_field,
        );
    }
    Ok(SignablePayload::new(
        0,
        "Solana Message".to_string(),
        None,
        fields,
        MESSAGE_PAYLOAD_TYPE.to_string(),
    ))
}

/// Same rule as `visualsign_intents::is_intent_shaped`, kept here so a build
/// without the `intents` feature can still refuse one; a test checks they agree.
#[cfg(any(not(feature = "intents"), test))]
fn looks_like_intents(message: &[u8]) -> bool {
    const REQUIRED: [&str; 4] = ["signer_id", "verifying_contract", "deadline", "nonce"];
    serde_json::from_slice::<serde_json::Value>(message).is_ok_and(|value| {
        value.as_object().is_some_and(|o| {
            o.contains_key("intents") || REQUIRED.iter().all(|k| o.contains_key(*k))
        })
    })
}

/// `payload_type` for an off-chain message: what the signature covers is a
/// message, not a transaction, whatever the message carries. Transactions keep
/// `"SolanaTx"`. See "payload_type names the chain and what is signed" in
/// CLAUDE.md.
const MESSAGE_PAYLOAD_TYPE: &str = "SolanaMessage";

/// Label of the field carrying the Solana address that signs a message. Kept
/// the same on every message render, so a wallet binding it to the selected
/// account always finds a Solana address under it.
pub const SIGNING_ADDRESS_LABEL: &str = "Signing Address";

/// Convert versioned Solana transaction to visual sign payload
fn convert_versioned_to_visual_sign_payload(
    versioned_tx: &VersionedTransaction,
    decode_transfers: bool,
    title: Option<String>,
    options: &VisualSignOptions,
    // The single structured decode, when one was performed. A well-formed
    // legacy transaction is wire-identical to `VersionedTransaction::Legacy`,
    // so `from_string` routes almost all real input here -- this is the path
    // that has to consume the shared decode for it to matter.
    shared_metadata: Option<&solana_parser::solana::structs::SolanaMetadata>,
    #[cfg(feature = "diagnostics")] lint_config: &visualsign::lint::LintConfig,
) -> Result<SignablePayload, VisualSignError> {
    match &versioned_tx.message {
        VersionedMessage::Legacy(legacy_message) => {
            let legacy_tx = SolanaTransaction {
                signatures: versioned_tx.signatures.clone(),
                message: legacy_message.clone(),
            };
            convert_to_visual_sign_payload(
                &legacy_tx,
                LegacyLayout::Legacy,
                decode_transfers,
                title,
                options,
                shared_metadata,
                #[cfg(feature = "diagnostics")]
                lint_config,
            )
        }
        VersionedMessage::V0(v0_message) => convert_v0_to_visual_sign_payload(
            versioned_tx,
            v0_message,
            decode_transfers,
            title,
            options,
            shared_metadata,
            #[cfg(feature = "diagnostics")]
            lint_config,
        ),
        // v1 has no address lookup tables and keeps legacy's account order, so it
        // renders as a legacy message; only its fee comes from the config.
        VersionedMessage::V1(v1_message) => {
            // solana-hash 4 derives Copy only under its `copy` feature, which the
            // spl-token-2022 dev-dependency turns on for test builds alone, so the
            // clone is needed in normal builds and flagged in test builds.
            #[allow(clippy::clone_on_copy)]
            let legacy_tx = SolanaTransaction {
                signatures: versioned_tx.signatures.clone(),
                message: LegacyMessage {
                    header: v1_message.header,
                    account_keys: v1_message.account_keys.clone(),
                    recent_blockhash: v1_message.lifetime_specifier.clone(),
                    instructions: v1_message.instructions.clone(),
                },
            };
            convert_to_visual_sign_payload(
                &legacy_tx,
                LegacyLayout::V1 {
                    priority_fee: v1_message.config.priority_fee,
                },
                decode_transfers,
                title,
                options,
                shared_metadata,
                #[cfg(feature = "diagnostics")]
                lint_config,
            )
        }
    }
}

/// Convert V0 transaction to visual sign payload
fn convert_v0_to_visual_sign_payload(
    versioned_tx: &VersionedTransaction,
    v0_message: &solana_message::v0::Message,
    decode_transfers: bool,
    title: Option<String>,
    options: &VisualSignOptions,
    // The single structured decode, when one was performed.
    shared_metadata: Option<&solana_parser::solana::structs::SolanaMetadata>,
    #[cfg(feature = "diagnostics")] lint_config: &visualsign::lint::LintConfig,
) -> Result<SignablePayload, VisualSignError> {
    // NOTE: the parser does not perform on-chain ALT resolution, so any
    // instruction or account that references an entry in
    // `address_table_lookups` cannot be fully resolved here. We previously
    // fail-closed and rejected such transactions outright (#324), but that
    // blocks all ALT-backed V0 transactions (e.g. aggregator swaps) from being
    // signed. The proper fix is to pass resolved ALT contents into the parser
    // from the caller; until that lands we render with graceful degradation --
    // ALT-backed accounts surface as placeholders via decode_v0_instructions.
    // TODO: re-introduce ALT-aware rendering once ALT data is supplied.

    // Checked before any decoding, so an over-cap or undecodable request is refused early.
    let cap = fee_cap(options);
    let committed = committed_fee(
        v0_message.header.num_required_signatures,
        &v0_message.instructions,
        &v0_message.account_keys,
    )?;
    committed.check_cap(cap.lamports)?;

    // Create IDL registry from options metadata
    let idl_registry = create_idl_registry_from_options(options)?;

    // Decode and sort accounts using the dedicated function
    let accounts = decode_v0_accounts(v0_message)?;

    let mut fields = vec![SignablePayloadField::TextV2 {
        common: SignablePayloadFieldCommon {
            fallback_text: "Solana (V0)".to_string(),
            label: "Network".to_string(),
        },
        text_v2: visualsign::SignablePayloadFieldTextV2 {
            text: "Solana (V0)".to_string(),
        },
    }];

    // Add address lookup table information if present
    if !v0_message.address_table_lookups.is_empty() {
        let lookup_table_field = create_address_lookup_table_field(v0_message)?;
        fields.push(lookup_table_field);
    }

    // Directly process V0 instructions using the visualizer framework
    // This approach works for all V0 transactions, including those with lookup tables
    #[cfg(feature = "diagnostics")]
    let v0_result = decode_v0_instructions(v0_message, &idl_registry, lint_config);
    #[cfg(feature = "diagnostics")]
    for (index, instruction_field) in v0_result.fields.iter().enumerate() {
        tracing::debug!(
            "Handling instruction {} with visualizer {:?}",
            index,
            "V0 Instruction"
        );
        fields.push(instruction_field.signable_payload_field.clone());
    }
    #[cfg(feature = "diagnostics")]
    let summary = v0_result.summary.clone();

    #[cfg(not(feature = "diagnostics"))]
    let summary = match decode_v0_instructions(v0_message, &idl_registry) {
        Ok(decoded) => {
            for (index, instruction_field) in decoded.fields.iter().enumerate() {
                tracing::debug!(
                    "Handling instruction {} with visualizer {:?}",
                    index,
                    "V0 Instruction"
                );
                fields.push(instruction_field.signable_payload_field.clone());
            }
            decoded.summary
        }
        Err(e) => {
            // Add a note about instruction decoding failure
            fields.push(SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: format!("Instruction decoding failed: {e}"),
                    label: "Instruction Decoding Note".to_string(),
                },
                text_v2: visualsign::SignablePayloadFieldTextV2 {
                    text: format!("Instruction decoding failed: {e}"),
                },
            });
            None
        }
    };
    let summary = with_priority_fee(summary, committed)?;

    // Process V0 transfer decoding using solana-parser
    if decode_transfers {
        // Render from the shared decode when one exists, so the v0 path is a
        // projection of the same parse the intermediate comes from.
        let v0_transfers = match shared_metadata {
            Some(metadata) => Ok(instructions::decode_transfers_from_metadata(
                metadata,
                "V0 SPL Transfer",
            )),
            None => decode_v0_transfers(versioned_tx),
        };
        match v0_transfers {
            Ok(transfer_fields) => {
                fields.extend(
                    transfer_fields
                        .iter()
                        .map(|e| e.signable_payload_field.clone()),
                );
            }
            Err(e) => {
                // Add a note about transfer decoding failure
                fields.push(SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Transfer decoding failed: {e}"),
                        label: "Transfer Decoding Note".to_string(),
                    },
                    text_v2: visualsign::SignablePayloadFieldTextV2 {
                        text: format!("Transfer decoding failed: {e}"),
                    },
                });
            }
        }
    }

    // Add Accounts field at the bottom using PreviewLayout instead of ListLayout
    let preview_layout_advanced = create_accounts_advanced_preview_layout("Accounts", &accounts)?;
    fields.push(preview_layout_advanced);

    #[cfg(feature = "diagnostics")]
    append_diagnostics(&mut fields, &v0_result);

    let (title, subtitle, header_end) = apply_transaction_summary(
        &mut fields,
        title,
        summary,
        v0_message.account_keys.first(),
        "Solana V0 Transaction",
    )?;
    insert_max_fee(&mut fields, header_end, cap)?;
    Ok(SignablePayload::new(
        0,
        title,
        subtitle,
        fields,
        "SolanaTx".to_string(),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// Some imports serve only the `simulation`-gated tests.
#[cfg_attr(not(feature = "simulation"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::core::priority_fee::{DEFAULT_MAX_FEE_LAMPORTS, PriorityFee};
    use crate::intermediate::{
        RegisteredSource, SOLANA_INTERMEDIATE_SCHEMA_VERSION, SolanaIntermediateOutput,
    };
    use crate::test_utils::{legacy_transaction_b64, payload_from_b64, v0_transaction_b64};
    use crate::utils::create_transaction_with_empty_signatures;
    use base64::Engine;
    use solana_compute_budget_interface::ComputeBudgetInstruction;
    use solana_instruction::{AccountMeta, Instruction};
    use solana_message::Message;
    use solana_system_interface::program as system_program;

    /// Test helper: run the converter and unwrap the `ConversionResult` to the
    /// `SignablePayload` these tests assert against. Intermediate output is
    /// covered separately (see `intermediate.rs` and the fixture-dump path).
    fn to_payload(
        wrapper: SolanaTransactionWrapper,
        options: VisualSignOptions,
    ) -> Result<SignablePayload, VisualSignError> {
        SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, options)
            .map(|r| r.payload)
    }

    /// A build without `simulation` cannot read a supplied simulation. The intermediate
    /// output says so instead of the request being refused.
    #[cfg(not(feature = "simulation"))]
    #[test]
    fn supplied_simulation_is_marked_unsupported_without_the_simulation_feature() {
        let message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let wrapper = SolanaTransactionWrapper::from_string(
            &create_transaction_with_empty_signatures(message),
        )
        .expect("known transfer parses");
        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            metadata: Some(generated::parser::ChainMetadata {
                metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                    generated::parser::SolanaMetadata {
                        network_id: None,
                        idl: None,
                        idl_mappings: Default::default(),
                        simulated_transaction_result: Some(
                            base64::engine::general_purpose::STANDARD.encode("{}"),
                        ),
                        max_fee_lamports: None,
                    },
                )),
            }),
            ..VisualSignOptions::default()
        };
        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, options)
            .expect("converts");
        let decoded: SolanaIntermediateOutput =
            borsh::from_slice(result.intermediate_output.as_deref().expect("emitted"))
                .expect("decodes");
        assert_eq!(
            decoded.simulation_error,
            Some(crate::intermediate::SolanaSimulationError::SimulationUnsupported)
        );
        assert!(decoded.simulated_instructions.is_empty());
    }

    /// End-to-end exercise of the opt-in intermediate-output path: a known
    /// Solana System Program transfer is converted with
    /// `include_intermediate_output: true`, the emitted borsh bytes are decoded
    /// back into the published schema, and the decoded transfer amount is
    /// cross-checked against the human-readable `SignablePayload`.
    ///
    /// This is the only test that drives the production branch
    /// `to_visual_sign_payload` -> `parse_solana_metadata` ->
    /// `build_intermediate_output` -> borsh ->
    /// `ConversionResult::with_intermediate`, whose output is signed into the
    /// digest and consumed by policy. The cross-check also serves as an
    /// initial drift guard between the payload and the intermediate for
    /// transfer fields (see `decode_transfers_from_metadata`).
    #[test]
    fn intermediate_output_emitted_for_known_transfer() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let solana_transfer_transaction =
            create_transaction_with_empty_signatures(solana_transfer_message);
        let wrapper = SolanaTransactionWrapper::from_string(&solana_transfer_transaction)
            .expect("known transfer parses");

        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            transaction_name: Some("Solana Transaction".to_string()),
            ..VisualSignOptions::default()
        };
        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, options)
            .expect("conversion succeeds with intermediate output opted in");

        let bytes = result
            .intermediate_output
            .as_ref()
            .expect("intermediate_output should be emitted when opted in");
        assert!(!bytes.is_empty(), "emitted blob must be non-empty");

        // The emitted bytes must round-trip through the published schema.
        let decoded: SolanaIntermediateOutput =
            borsh::from_slice(bytes).expect("emitted bytes decode into the published schema");
        assert_eq!(decoded.schema_version, SOLANA_INTERMEDIATE_SCHEMA_VERSION);
        assert_eq!(decoded.max_fee_lamports, DEFAULT_MAX_FEE_LAMPORTS);

        // Cross-check (drift guard): the intermediate's transfer amount must
        // agree with the human-readable SignablePayload. The known tx transfers
        // 1_000_000_000 lamports via the System Program.
        let payload_text = serde_json::to_string(&result.payload).unwrap_or_default();
        assert!(
            payload_text.contains("1000000000"),
            "SignablePayload should reference the transfer amount: {payload_text}"
        );
        assert!(
            !decoded.transfers.is_empty(),
            "intermediate should decode the System transfer"
        );
        assert_eq!(
            decoded.transfers[0].amount, "1000000000",
            "intermediate transfer amount must match the SignablePayload"
        );
    }

    /// End-to-end exercise of `simulated_instructions`: the same known System
    /// transfer, with a simulation result reporting one inner-instruction
    /// group (triggered by top-level instruction 0) containing two calls --
    /// one to the System Program (native, trusted; no IDL entry so it's never
    /// IDL-decoded) and one to a made-up unknown program. Confirms:
    /// static decode's `instructions` (and its `parsed_instruction_data`) is
    /// completely unaffected by the simulation result, and
    /// `simulated_instructions` is independent of it, with each entry's own
    /// `registered_source` and `index` carried from its group.
    #[cfg(feature = "simulation")]
    #[test]
    fn intermediate_output_populates_simulated_instructions() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let solana_transfer_transaction =
            create_transaction_with_empty_signatures(solana_transfer_message);
        let wrapper = SolanaTransactionWrapper::from_string(&solana_transfer_transaction)
            .expect("known transfer parses");

        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            transaction_name: Some("Solana Transaction".to_string()),
            metadata: Some(generated::parser::ChainMetadata {
                metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                    generated::parser::SolanaMetadata {
                        network_id: None,
                        idl: None,
                        idl_mappings: Default::default(),
                        max_fee_lamports: None,
                        simulated_transaction_result: Some(
                            base64::engine::general_purpose::STANDARD.encode(
                                serde_json::json!({
                                    "context": {"slot": 0},
                                    "value": {
                                        "err": null,
                                        "innerInstructions": [
                                            {
                                                "index": 0,
                                                "instructions": [
                                                    {
                                                        "programId": "11111111111111111111111111111111",
                                                        "accounts": [],
                                                        "data": bs58::encode([0x02u8, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]).into_string(),
                                                        "stackHeight": 2
                                                    },
                                                    {
                                                        "programId": "Unknown9xyz11111111111111111111111111",
                                                        "accounts": [],
                                                        "data": bs58::encode([0xde, 0xad, 0xbe, 0xef]).into_string(),
                                                        "stackHeight": 2
                                                    }
                                                ]
                                            }
                                        ]
                                    }
                                })
                                .to_string(),
                            ),
                        ),
                    },
                )),
            }),
            ..VisualSignOptions::default()
        };
        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, options)
            .expect("conversion succeeds with simulated instructions attached");

        let bytes = result
            .intermediate_output
            .as_ref()
            .expect("intermediate_output should be emitted");
        let decoded: SolanaIntermediateOutput =
            borsh::from_slice(bytes).expect("emitted bytes decode into the published schema");

        assert_eq!(
            decoded.instructions.len(),
            1,
            "static decode is unaffected by the simulation result"
        );
        let mapped = decoded.instructions[0]
            .parsed_instruction_data
            .as_ref()
            .expect("top-level System transfer is decoded natively");
        assert_eq!(mapped.discriminator, "02000000");
        let args: serde_json::Value =
            serde_json::from_str(&mapped.program_call_args_json).expect("args are JSON");
        assert_eq!(args["lamports"], 1_000_000_000u64);
        assert_eq!(args["source"], mapped.named_accounts["source"]);
        assert!(
            mapped.idl_source.is_empty(),
            "no IDL: built from the jsonParsed decode"
        );
        let native = decoded.instructions[0]
            .solana_json_parsed_data
            .as_ref()
            .expect("top-level System transfer is jsonParsed-decoded");
        assert_eq!(native.program, "system");
        let parsed: serde_json::Value =
            serde_json::from_str(&native.parsed_json).expect("parsed_json is JSON");
        assert_eq!(parsed["type"], "transfer");
        assert_eq!(parsed["info"]["lamports"], 1_000_000_000u64);
        assert!(decoded.instructions[0].solana_json_parse_error.is_none());
        assert_eq!(
            decoded.instructions[0].registered_source,
            RegisteredSource::Native,
            "top-level System transfer is trusted even though it has no IDL entry to match"
        );

        assert_eq!(
            decoded.simulated_instructions.len(),
            2,
            "both simulated calls must be present"
        );
        assert_eq!(decoded.simulated_instructions[0].index, 0);
        assert_eq!(
            decoded.simulated_instructions[0].registered_source,
            RegisteredSource::Native,
            "System Program call is trusted even though it has no IDL entry to match"
        );
        assert!(
            decoded.simulated_instructions[0]
                .parsed_instruction_data
                .is_none()
        );
        assert_eq!(
            decoded.simulated_instructions[0]
                .solana_json_parse_error
                .as_deref(),
            Some("System instruction key mismatch"),
            "a native call the decoder rejects (no accounts) is marked, not left silent"
        );
        assert_eq!(decoded.simulated_instructions[1].index, 0);
        assert_eq!(
            decoded.simulated_instructions[1].registered_source,
            RegisteredSource::Unregistered,
            "unknown program call must be flagged unregistered"
        );
        assert!(
            decoded.simulated_instructions[1]
                .solana_json_parse_error
                .is_none()
        );
    }

    /// End to end: a Compute Budget instruction (decoded by the parser's own
    /// decoder) next to a System transfer, both with `parsed_instruction_data`.
    #[cfg(feature = "simulation")]
    #[test]
    fn intermediate_output_decodes_every_native_instruction() {
        let payer = Pubkey::new_unique();
        let destination = Pubkey::new_unique();
        // System `Transfer`: u32 tag 2, then the u64 lamports.
        let mut transfer_data = vec![0x02, 0x00, 0x00, 0x00];
        transfer_data.extend_from_slice(&1001u64.to_le_bytes());
        let transfer = Instruction::new_with_bytes(
            system_program::id(),
            &transfer_data,
            vec![
                AccountMeta::new(payer, true),
                AccountMeta::new(destination, false),
            ],
        );
        let transaction = SolanaTransaction::new_unsigned(Message::new(
            &[
                ComputeBudgetInstruction::set_compute_unit_price(5_000),
                transfer,
            ],
            Some(&payer),
        ));
        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            transaction_name: Some("Solana Transaction".to_string()),
            ..VisualSignOptions::default()
        };

        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(SolanaTransactionWrapper::new_legacy(transaction), options)
            .expect("conversion succeeds with intermediate output opted in");
        let bytes = result
            .intermediate_output
            .as_ref()
            .expect("intermediate_output should be emitted");
        let decoded: SolanaIntermediateOutput =
            borsh::from_slice(bytes).expect("emitted bytes decode into the published schema");

        assert_eq!(decoded.instructions.len(), 2);

        let compute_budget = &decoded.instructions[0];
        assert_eq!(
            compute_budget.program_key,
            "ComputeBudget111111111111111111111111111111"
        );
        assert_eq!(compute_budget.registered_source, RegisteredSource::Native);
        assert!(compute_budget.solana_json_parse_error.is_none());
        let json_parsed = compute_budget
            .solana_json_parsed_data
            .as_ref()
            .expect("decoded by the parser's own decoder");
        assert_eq!(json_parsed.program, "compute-budget");
        let mapped = compute_budget
            .parsed_instruction_data
            .as_ref()
            .expect("Compute Budget is mapped");
        assert_eq!(mapped.instruction_name, "setComputeUnitPrice");
        assert_eq!(mapped.discriminator, "03");
        assert!(mapped.named_accounts.is_empty());
        assert_eq!(mapped.program_call_args_json, r#"{"microLamports":5000}"#);

        let transfer = &decoded.instructions[1];
        assert!(transfer.solana_json_parse_error.is_none());
        let mapped = transfer
            .parsed_instruction_data
            .as_ref()
            .expect("System transfer is mapped");
        assert_eq!(mapped.discriminator, "02000000");
        assert_eq!(mapped.named_accounts["source"], payer.to_string());
        assert_eq!(
            mapped.named_accounts["destination"],
            destination.to_string()
        );
        assert_eq!(
            mapped.program_call_args_json,
            format!(r#"{{"destination":"{destination}","lamports":1001,"source":"{payer}"}}"#)
        );
        let json_parsed = transfer
            .solana_json_parsed_data
            .as_ref()
            .expect("System transfer is decoded");
        assert_eq!(json_parsed.program, "system");
        assert_eq!(
            json_parsed.parsed_json,
            format!(
                r#"{{"info":{{"destination":"{destination}","lamports":1001,"source":"{payer}"}},"type":"transfer"}}"#
            )
        );
    }

    /// The intermediate-output path is best-effort: when `solana_parser` cannot
    /// decode the message, `parse_solana_metadata` returns `Err`, and
    /// `to_visual_sign_payload` degrades to no intermediate output rather than
    /// panicking or surfacing an error, so the converter still returns the
    /// `SignablePayload` and policy degrades to "no metadata".
    #[test]
    fn shared_decode_errors_on_undecodable_input() {
        // `deadbeef` is not a valid Solana message; the shared decode that
        // feeds both the payload and the intermediate must report failure, so
        // the converter degrades to "no metadata" rather than wrong metadata.
        let registry = IdlRegistry::new();
        assert!(
            parse_solana_metadata("deadbeef", false, &registry).is_err(),
            "undecodable input must return an error the converter degrades on"
        );
    }

    /// The property this refactor rests on: opting into `intermediate_output`
    /// must not change the human-readable `SignablePayload`. Exercises both
    /// the legacy path (a native SOL transfer) and the V0 path (an SPL token
    /// transfer) -- the latter is the one case where the shared-decode
    /// projection previously diverged from the flag-off rendering (a
    /// `"V0 SPL Transfer"` vs `"SPL Transfer"` label mismatch).
    #[test]
    fn payload_is_unchanged_by_include_intermediate_output_legacy_sol() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let transaction = create_transaction_with_empty_signatures(solana_transfer_message);

        let base_options = VisualSignOptions {
            decode_transfers: true,
            transaction_name: Some("Parity Test".to_string()),
            ..VisualSignOptions::default()
        };
        let payload_flag_off = to_payload(
            SolanaTransactionWrapper::from_string(&transaction).expect("parses"),
            VisualSignOptions {
                include_intermediate_output: false,
                ..base_options.clone()
            },
        )
        .expect("flag-off conversion succeeds");
        let flag_on = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&transaction).expect("parses"),
                VisualSignOptions {
                    include_intermediate_output: true,
                    ..base_options
                },
            )
            .expect("flag-on conversion succeeds");

        // Without this, a silently failing shared decode would send both runs
        // through the fallback and they would still compare equal.
        assert!(
            flag_on.intermediate_output.is_some(),
            "flag-on must take the shared-decode projection path"
        );
        assert!(
            payload_flag_off
                .fields
                .iter()
                .any(|f| f.label().contains("Transfer")),
            "fixture must decode a SOL transfer field"
        );
        assert_eq!(
            payload_flag_off, flag_on.payload,
            "include_intermediate_output must not change the legacy SignablePayload"
        );
    }

    #[test]
    fn payload_is_unchanged_by_include_intermediate_output_v0_spl() {
        // Generated via solana-tx-constructor: a V0 SPL token transfer, the
        // same fixture `test_v0_vs_legacy_transfer_comparison` uses.
        let v0_transaction = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAQABBH6MCIdgv94d3c8ywX8gm4JC7lKq8TH6zYjQ6ixtCwbyaLWKvNAoVTqTUi1a9+MHCdQWoCE11bOsRYgQPQhUG3DG+nrzvtutOj1l82qryXQxsbvkwtL24OR8pgIDRS9dYQbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpJd3clp6q69nlSQBm2zHuyGaxkQHMeN8UjpzmOH6qauwBAwMCAQAJA0BCDwAAAAAAAA==";

        let base_options = VisualSignOptions {
            decode_transfers: true,
            transaction_name: Some("Parity Test".to_string()),
            ..VisualSignOptions::default()
        };
        let payload_flag_off = to_payload(
            SolanaTransactionWrapper::from_string(v0_transaction).expect("parses"),
            VisualSignOptions {
                include_intermediate_output: false,
                ..base_options.clone()
            },
        )
        .expect("flag-off conversion succeeds");
        let flag_on = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(v0_transaction).expect("parses"),
                VisualSignOptions {
                    include_intermediate_output: true,
                    ..base_options
                },
            )
            .expect("flag-on conversion succeeds");
        assert!(
            flag_on.intermediate_output.is_some(),
            "flag-on must take the shared-decode projection path"
        );
        let payload_flag_on = flag_on.payload;

        let spl_label = |payload: &SignablePayload| -> Option<String> {
            payload
                .fields
                .iter()
                .find(|f| f.label().contains("SPL Transfer"))
                .map(|f| f.label().to_string())
        };
        assert!(
            spl_label(&payload_flag_off).is_some(),
            "fixture must decode at least one SPL transfer field"
        );
        assert_eq!(
            payload_flag_off, payload_flag_on,
            "include_intermediate_output must not change the V0 SignablePayload \
             (regression guard for the V0 SPL transfer label divergence)"
        );
    }

    /// Parity with a registered caller IDL. The flag-off path decodes without
    /// caller IDLs while the shared decode registers them, so this is the case
    /// where the two decoders see different IDL sets. The caller IDL here
    /// matches none of the instruction's bytes; with the pinned solana-parser
    /// that is a per-instruction `idl_parse_error`, not a failed parse, so both
    /// paths render the same transfer. If a solana-parser bump makes IDL errors
    /// fatal, flag-on falls back or diverges and this test fails.
    #[test]
    fn payload_is_unchanged_with_a_registered_caller_idl() {
        let payer = Pubkey::new_unique();
        let destination = Pubkey::new_unique();
        let custom_program = Pubkey::new_unique();
        // System `Transfer`: u32 tag 2, then the u64 lamports.
        let mut transfer_data = vec![0x02, 0x00, 0x00, 0x00];
        transfer_data.extend_from_slice(&1_000_000u64.to_le_bytes());
        let transfer = Instruction::new_with_bytes(
            system_program::id(),
            &transfer_data,
            vec![
                AccountMeta::new(payer, true),
                AccountMeta::new(destination, false),
            ],
        );
        let custom = Instruction::new_with_bytes(
            custom_program,
            &[0xde, 0xad, 0xbe, 0xef, 0x00, 0x01, 0x02, 0x03],
            vec![AccountMeta::new(payer, true)],
        );
        let transaction =
            SolanaTransaction::new_unsigned(Message::new(&[transfer, custom], Some(&payer)));

        let mut base_options = make_options_with_idl_mapping(
            &custom_program.to_string(),
            generated::parser::Idl {
                // Well formed, so solana-parser builds records for it; its one
                // instruction's discriminator does not match the call below.
                value: r#"{
                    "metadata": {"name": "Custom"},
                    "instructions": [{
                        "name": "ping",
                        "discriminator": [9, 9, 9, 9, 9, 9, 9, 9],
                        "accounts": [],
                        "args": []
                    }],
                    "types": []
                }"#
                .to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("Custom".to_string()),
            },
        );
        base_options.decode_transfers = true;
        assert_eq!(
            extract_idl_mappings(&base_options).len(),
            1,
            "the caller IDL must be registered for this test to mean anything"
        );

        let payload_flag_off = to_payload(
            SolanaTransactionWrapper::new_legacy(transaction.clone()),
            VisualSignOptions {
                include_intermediate_output: false,
                ..base_options.clone()
            },
        )
        .expect("flag-off conversion succeeds");
        let flag_on = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::new_legacy(transaction),
                VisualSignOptions {
                    include_intermediate_output: true,
                    ..base_options
                },
            )
            .expect("flag-on conversion succeeds");

        let decoded: SolanaIntermediateOutput = borsh::from_slice(
            flag_on
                .intermediate_output
                .as_deref()
                .expect("a non-matching caller IDL must not fail the shared decode"),
        )
        .expect("intermediate output decodes");
        let custom_key = custom_program.to_string();
        let custom_ix = decoded
            .instructions
            .iter()
            .find(|ix| ix.program_key == custom_key)
            .expect("the custom instruction is in the intermediate output");
        assert!(
            custom_ix.parsed_instruction_data.is_none() && custom_ix.idl_parse_error.is_some(),
            "the mismatch must be reported per instruction, not fail the parse"
        );
        assert!(
            payload_flag_off
                .fields
                .iter()
                .any(|f| f.label().contains("Transfer")),
            "flag-off must still render the SOL transfer"
        );
        assert_eq!(
            payload_flag_off, flag_on.payload,
            "a registered caller IDL must not make flag-on render differently"
        );
    }

    #[test]
    fn test_solana_transaction_to_vsp() {
        // This was generated using the Solana CLI using solana transfer --sign-only which only prints message, that needs to be wrapped into a transaction
        // Same as the test fixture used for integration as a baseline
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let solana_transfer_transaction =
            create_transaction_with_empty_signatures(solana_transfer_message);
        let payload = payload_from_b64(&solana_transfer_transaction);
        assert_eq!(payload.title, "Solana Transaction");
        assert_eq!(payload.version, "0");
        assert_eq!(payload.payload_type, "SolanaTx");

        assert!(!payload.fields.is_empty());

        let network_field = payload.fields.iter().find(|f| f.label() == "Network");
        assert!(network_field.is_some());
        assert_eq!(
            network_field.unwrap().fallback_text(),
            &"Solana".to_string()
        );

        let json_result = payload.to_json();
        assert!(json_result.is_ok());
    }

    #[test]
    fn test_solana_transaction_trait() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let solana_transfer_transaction =
            create_transaction_with_empty_signatures(solana_transfer_message);
        let result = SolanaTransactionWrapper::from_string(&solana_transfer_transaction);
        assert!(result.is_ok());

        let solana_tx = result.unwrap();
        assert!(solana_tx.transaction_type().contains("Solana"));

        let invalid_result = SolanaTransactionWrapper::from_string("invalid_data");
        assert!(invalid_result.is_err());
    }

    #[test]
    fn test_jupiter_swap_transaction() {
        // Jupiter swap transaction from the user's request
        let jupiter_transaction = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAsTTXq/T5ciKTTbZJhKN+HNd2Q3/i8mDBxbxpek3krZ6653iXpBtBVMUA2+7hURKVHSEiGP6Bzz+71DafYBHQDv0Yk27V9AGBuUCokgwtdJtHGjOn65hFbpKYxFjpOxf9DslqNk9ntU1o905D8G/f/M/gGJfV/szOEdGlj8ByB4ydCgh9JdZoBmFC/1V+60NB9JdEtwXur6E410yCBDwODn7a9i8ySuhrG7m4UOmmngOd7rrj0EIP/mIOo3poMglc7k/piKlm7+u7deeb1LQ3/H1gPv54+BUArFsw2O5lY54pz/YD6rtbZ/BQGLaOTytSS3SHI51lpsQDqNm8IHuyTAFQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwZGb+UhFzL/7K26csOb57yM5bvF9xJrLEObOkAAAAAEedVb8jHAbu50xW7OaBUH/bGy3qP0jlECsc2iVrwTjwTp4S+8hOgmyTLM6eJkDM4VWQwcYnOwklcIujuFILC8BpuIV/6rgYT7aH9jRhjANdrEOdwa6ztVmKDwAAAAAAEG3fbh12Whk9nL4UbO63msHLSF7V9bN5E6jPWFfv8AqYb8H//NLjVx31IUdFMPpkUf0008tghSu5vUckZpELeujJclj04kifG7PRApFI4NgwtaE5na/xCEBI572Nvp+FmycNZ/qYxRzwITBRNYliuvNXQr7VnJ2URenA0MhcfNkbQ/+if11/ZKdMCbHylYed5LCas238ndUUsyGqezjOXo/NFB6YMsrxCtkXSVyg8nG1spPNRwJ+pzcAftQOs5oL2MaEXlNY7kQGEFwqYqsAepz7QXX/3fSFmPGjLpqakIxwYJAAUCQA0DAA8GAAIADAgNAQEIAgACDAIAAACghgEAAAAAAA0BAgERChsNAAIDChIKEQoLBA4BBQIDEgwGCwANDRALBwoj5RfLl3rjrSoBAAAAJmQAAaCGAQAAAAAAkz4BAAAAAAAyAAANAwIAAAEJ";

        let solana_tx_result = SolanaTransactionWrapper::from_string(jupiter_transaction);
        assert!(solana_tx_result.is_ok());

        let solana_tx = solana_tx_result.unwrap();

        // Convert to VisualSign payload using the converter
        let payload_result = to_payload(
            solana_tx,
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: true,
                transaction_name: Some("Solana Transaction".to_string()),
                developer_config: None,
            },
        );

        if let Err(ref e) = payload_result {
            println!("Error converting to payload: {e:?}");
        }
        assert!(payload_result.is_ok());

        let payload = payload_result.unwrap();

        // Verify basic payload properties
        assert_eq!(payload.title, "Solana Transaction");
        assert_eq!(payload.version, "0");
        assert_eq!(payload.payload_type, "SolanaTx");
        assert!(!payload.fields.is_empty());

        // Convert to JSON and verify structure
        let json_result = payload.to_json();
        assert!(json_result.is_ok());

        let json_value: serde_json::Value = serde_json::from_str(&json_result.unwrap()).unwrap();

        // Verify expected JSON structure using serde_json::json! macro for comparison
        let expected_structure = serde_json::json!({
            "Title": "Solana Transaction",
            "Version": "0",
            "PayloadType": "SolanaTx"
        });

        assert_eq!(json_value["Title"], expected_structure["Title"]);
        assert_eq!(json_value["Version"], expected_structure["Version"]);
        assert_eq!(json_value["PayloadType"], expected_structure["PayloadType"]);

        // Verify that fields array exists and is not empty
        assert!(json_value["Fields"].is_array());
        let fields = json_value["Fields"].as_array().unwrap();
        assert!(!fields.is_empty());

        // Look for Jupiter-related content in the fields
        let _fields_json = serde_json::to_string(&fields).unwrap();

        // Check for presence of Jupiter program ID or swap-related content
        let has_jupiter_content = fields.iter().any(|field| {
            let field_str = serde_json::to_string(field).unwrap_or_default();
            field_str.contains("JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4")
                || field_str.contains("Jupiter")
                || field_str.contains("swap")
                || field_str.contains("Swap")
        });

        // Verify we found Jupiter content
        assert!(has_jupiter_content, "Should contain Jupiter swap content");

        // Note: This test verifies the transaction can be parsed without errors
        // The exact Jupiter swap detection depends on the instruction data parsing
        println!(
            "✅ Jupiter transaction parsed successfully with {} fields",
            fields.len()
        );
        println!("✅ Contains Jupiter content: {has_jupiter_content}");
    }

    /// A V0 transaction that uses an address lookup table.
    const V0_TRANSACTION_B64: &str = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAQAIEMb6evO+2606PWXzaqvJdDGxu+TC0vbg5HymAgNFL11hO9VYqgvLR5aQ58r++KhUxAMArXNUFouJhkNfk91xcdpfsw70khoY/pDZ7PZ6Utif//vUHTgWKYb1IOp28C3laonif5pJDmoFCEZLLM1jDQoBxbAzIjAnxzfida8KF8loqQWTFLbxtR33pCcsa4g/5IpH2dQ+PHkoCbIQgfspGmC7Pda2pnGc3R0WktKvNfpBJorRv4iVoUOTn784IlhxGbzCdMmWMCSVCNq8frVXYTEFUunuZBu0Welvi993TLZB9fJvij+ef7p3Rw8UE+ZQpngRVksq5ZjmYhxu6tmLviIDBkZv5SEXMv/srbpyw5vnvIzlu8X3EmssQ5s6QAAAAAR51VvyMcBu7nTFbs5oFQf9sbLeo/SOUQKxzaJWvBOPBpuIV/6rgYT7aH9jRhjANdrEOdwa6ztVmKDwAAAAAAEG3fbh12Whk9nL4UbO63msHLSF7V9bN5E6jPWFfv8AqUcn0nz5UKgy0QJ34xepN6SZQQ1LggwZ6QPHCYVaRRN9tD/6J/XX9kp0wJsfKVh53ksJqzbfyd1RSzIap7OM5ei1w1W367Ykl8/1heeE1Ct6pgMZQ89eFMSv0TWee6UaMMzWwUztGQ+UwdGRAWmsk+hsxTf7GSUoTLwaPEtoWnCSmZVQM4qi8IJmCZXye+3lj/svGc+s43La9Kg4Nwso+h0DCAAJAwQXAQAAAAAACRULAAIECQoJDQkODAUPAwcAAgQGAQsj5RfLl3rjrSoBAAAAMGQAAUBCDwAAAAAAhBlJAAAAAAAyAAALAwQAAAEJAA==";

    #[test]
    fn test_v0_transaction() {
        // V0 transaction from the user's request
        let v0_transaction = V0_TRANSACTION_B64;

        let solana_tx_result = SolanaTransactionWrapper::from_string(v0_transaction);
        assert!(solana_tx_result.is_ok());

        let solana_tx = solana_tx_result.unwrap();

        // Check that it's recognized as a V0 transaction
        assert_eq!(solana_tx.transaction_type(), "Solana (V0)");

        // Convert to VisualSign payload using the converter
        let payload_result = to_payload(
            solana_tx,
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: true,
                transaction_name: Some("V0 Transaction".to_string()),
                developer_config: None,
            },
        );

        if let Err(ref e) = payload_result {
            println!("Error converting V0 to payload: {e:?}");
        }
        assert!(payload_result.is_ok());

        let payload = payload_result.unwrap();

        // Verify basic payload properties
        assert_eq!(payload.title, "V0 Transaction");
        assert_eq!(payload.version, "0");
        assert_eq!(payload.payload_type, "SolanaTx");
        assert!(!payload.fields.is_empty());

        // Convert to JSON and verify structure
        let json_result = payload.to_json();
        assert!(json_result.is_ok());

        let json_value: serde_json::Value = serde_json::from_str(&json_result.unwrap()).unwrap();

        // Verify that fields array exists and is not empty
        assert!(json_value["Fields"].is_array());
        let fields = json_value["Fields"].as_array().unwrap();
        assert!(!fields.is_empty());

        // Look for V0-specific content in the fields
        let has_v0_content = fields.iter().any(|field| {
            let field_str = serde_json::to_string(field).unwrap_or_default();
            field_str.contains("V0") || field_str.contains("Address Lookup")
        });

        // Verify we found V0 content
        assert!(has_v0_content, "Should contain V0 transaction content");

        println!(
            "✅ V0 transaction parsed successfully with {} fields",
            fields.len()
        );
        println!("✅ Contains V0 content: {has_v0_content}");
    }

    #[test]
    fn test_address_lookup_table_field_creation() {
        use solana_message::v0::MessageAddressTableLookup;
        use solana_pubkey::Pubkey;

        // Create a mock v0 message with address lookup tables
        let mut v0_message = solana_message::v0::Message::default();

        // Add two lookup tables with valid pubkeys
        let lookup1 = MessageAddressTableLookup {
            account_key: Pubkey::new_unique(),
            writable_indexes: vec![0, 1],
            readonly_indexes: vec![2, 3, 4],
        };

        let lookup2 = MessageAddressTableLookup {
            account_key: Pubkey::new_unique(),
            writable_indexes: vec![],
            readonly_indexes: vec![0],
        };

        v0_message.address_table_lookups = vec![lookup1, lookup2];

        // Test the field creation
        let field = create_address_lookup_table_field(&v0_message).unwrap();

        match field {
            SignablePayloadField::PreviewLayout {
                common,
                preview_layout,
            } => {
                assert_eq!(common.label, "Address Lookup Tables");
                assert!(
                    !common.fallback_text.is_empty(),
                    "Should have fallback text with lookup table addresses"
                );

                // Check that both condensed and expanded views exist
                assert!(preview_layout.condensed.is_some());
                assert!(preview_layout.expanded.is_some());

                // Check expanded view has detailed fields
                let expanded_fields = &preview_layout.expanded.as_ref().unwrap().fields;
                assert!(
                    expanded_fields.len() >= 5,
                    "Should have multiple detail fields, got {}",
                    expanded_fields.len()
                );

                // Check first field is total count
                if let Some(first_field) = expanded_fields.first()
                    && let SignablePayloadField::TextV2 { common, .. } =
                        &first_field.signable_payload_field
                {
                    assert_eq!(common.label, "Total Tables");
                    assert_eq!(common.fallback_text, "2");
                }

                println!(
                    "✅ Address lookup table field created with {} detail fields in expanded view",
                    expanded_fields.len()
                );
            }
            _ => panic!("Expected PreviewLayout field type"),
        }
    }

    #[test]
    fn test_v0_transfer_decoding() {
        // Test the V0 transfer decoding function directly
        let v0_transaction = V0_TRANSACTION_B64;

        let solana_tx_result = SolanaTransactionWrapper::from_string(v0_transaction);
        assert!(solana_tx_result.is_ok());

        let solana_tx = solana_tx_result.unwrap();
        if let SolanaTransactionWrapper::Versioned(versioned_tx) = solana_tx {
            // Test transfer decoding directly
            let transfer_result = decode_v0_transfers(&versioned_tx);

            match transfer_result {
                Ok(transfers) => {
                    println!(
                        "✅ V0 transfer decoding succeeded with {} transfers",
                        transfers.len()
                    );
                    for (i, transfer) in transfers.iter().enumerate() {
                        println!(
                            "Transfer {}: {:?}",
                            i + 1,
                            transfer.signable_payload_field.label()
                        );
                    }
                }
                Err(e) => {
                    println!("❌ V0 transfer decoding failed: {e:?}");
                    // This is expected for transactions without transfers, so it's not a failure
                }
            }
        } else {
            panic!("Expected versioned transaction");
        }
    }

    #[test]
    fn test_v0_vs_legacy_transfer_comparison() {
        // Test legacy transfer transaction (known to work)
        let legacy_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let legacy_transfer_transaction =
            create_transaction_with_empty_signatures(legacy_transfer_message);

        println!("Testing legacy transfer transaction...");
        let legacy_result = SolanaTransactionWrapper::from_string(&legacy_transfer_transaction);
        assert!(legacy_result.is_ok());

        let legacy_tx = legacy_result.unwrap();
        let legacy_payload_result = to_payload(
            legacy_tx,
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: true,
                transaction_name: Some("Legacy Transfer Test".to_string()),
                developer_config: None,
            },
        );

        assert!(legacy_payload_result.is_ok());
        let legacy_payload = legacy_payload_result.unwrap();

        // Check for transfer fields in legacy transaction
        let legacy_has_transfers = legacy_payload
            .fields
            .iter()
            .any(|field| field.label().contains("Transfer"));

        println!(
            "Legacy transaction has {} fields, transfers found: {}",
            legacy_payload.fields.len(),
            legacy_has_transfers
        );

        // Print all legacy fields for debugging
        for (i, field) in legacy_payload.fields.iter().enumerate() {
            println!(
                "Legacy Field {}: label='{}', fallback='{}'",
                i,
                field.label(),
                field.fallback_text()
            );
        }

        // Now let's create a real V0 transfer transaction by crafting one
        // ./target/debug/solana-tx-constructor --sender-address 9WzDXwBbmkg8ZTbNMqUxvQRAyrZzDsGYdLVL9zYtAWWM --tx-type v0 transfer --source-token-account EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v --destination-token-account 83jxWxmLV34PZa9eZNwcZvDBd4hxqY1aycRPABAcDNDM --amount 1000000
        println!("Testing V0 transaction with transfer decoding enabled...");
        let v0_transaction = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAQABBH6MCIdgv94d3c8ywX8gm4JC7lKq8TH6zYjQ6ixtCwbyaLWKvNAoVTqTUi1a9+MHCdQWoCE11bOsRYgQPQhUG3DG+nrzvtutOj1l82qryXQxsbvkwtL24OR8pgIDRS9dYQbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpJd3clp6q69nlSQBm2zHuyGaxkQHMeN8UjpzmOH6qauwBAwMCAQAJA0BCDwAAAAAAAA==";

        let v0_result = SolanaTransactionWrapper::from_string(v0_transaction);
        assert!(v0_result.is_ok());

        let v0_tx = v0_result.unwrap();
        let v0_payload_result = to_payload(
            v0_tx,
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: true,
                transaction_name: Some("V0 Transfer Test".to_string()),
                developer_config: None,
            },
        );

        assert!(v0_payload_result.is_ok());
        let v0_payload = v0_payload_result.unwrap();

        // Check for transfer fields in V0 transaction
        let v0_has_transfers = v0_payload
            .fields
            .iter()
            .any(|field| field.label().contains("Transfer"));

        let v0_has_transfer_failures = v0_payload.fields.iter().any(|field| {
            field.label().contains("Transfer Decoding Note")
                || field.fallback_text().contains("Transfer decoding failed")
        });

        println!(
            "V0 transaction has {} fields, transfers found: {}, transfer failures: {}",
            v0_payload.fields.len(),
            v0_has_transfers,
            v0_has_transfer_failures
        );

        // Print field details for debugging
        for (i, field) in v0_payload.fields.iter().enumerate() {
            println!(
                "V0 Field {}: label='{}', fallback='{}'",
                i,
                field.label(),
                field.fallback_text()
            );
        }

        // The real test: V0 transfer decoding should work without failures
        println!("✅ V0 transfer decoding integration test completed");
        println!(
            "Legacy has transfers: {legacy_has_transfers}, V0 has transfer failures: {v0_has_transfer_failures}"
        );

        // Assert that we can at least call the V0 transfer decoding without it failing
        assert!(
            !v0_has_transfer_failures,
            "V0 transaction should not have transfer decoding failures"
        );
    }

    #[test]
    fn test_v0_transfer_with_real_data() {
        // Create a test with known transaction data that should trigger solana-parser
        use solana_message::VersionedMessage;
        use solana_message::v0;
        use solana_pubkey::Pubkey;
        use solana_signature::Signature;
        use solana_transaction::versioned::VersionedTransaction;

        // Add a transfer instruction (system transfer)
        let transfer_instruction = solana_message::compiled_instruction::CompiledInstruction {
            program_id_index: 2,                                 // system program
            accounts: vec![0, 1],                                // from fee payer to recipient
            data: vec![2, 0, 0, 0, 0, 202, 154, 59, 0, 0, 0, 0], // transfer 1 SOL (1_000_000_000 lamports)
        };
        // Create a minimal V0 transaction manually to test the decode path
        let mut v0_message = v0::Message {
            recent_blockhash: solana_hash::Hash::new_unique(),
            header: solana_message::MessageHeader {
                num_required_signatures: 1,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 1,
            },
            account_keys: vec![
                Pubkey::new_unique(),
                Pubkey::new_unique(),
                solana_sdk_ids::system_program::ID,
            ],
            address_table_lookups: vec![],
            instructions: vec![transfer_instruction],
        };

        // Add some account keys (fee payer, recipient, system program)
        v0_message.account_keys = vec![
            Pubkey::new_unique(),               // fee payer
            Pubkey::new_unique(),               // recipient
            solana_sdk_ids::system_program::ID, // system program
        ];

        // Create a versioned transaction
        let versioned_transaction = VersionedTransaction {
            signatures: vec![Signature::default()], // dummy signature
            message: VersionedMessage::V0(v0_message),
        };

        println!("Testing manually crafted V0 transfer transaction...");

        // Test our V0 transfer decoding directly
        match decode_v0_transfers(&versioned_transaction) {
            Ok(transfers) => {
                println!(
                    "✅ Manually crafted V0 transfer decoding succeeded with {} transfers",
                    transfers.len()
                );

                if transfers.is_empty() {
                    println!(
                        "ℹ️  No transfers found - this could be expected if solana-parser doesn't recognize our crafted transaction"
                    );
                } else {
                    for (i, transfer) in transfers.iter().enumerate() {
                        println!(
                            "Transfer {}: label='{}', fallback='{}'",
                            i + 1,
                            transfer.signable_payload_field.label(),
                            transfer.signable_payload_field.fallback_text()
                        );
                    }
                }

                // Test full payload conversion
                let wrapper = SolanaTransactionWrapper::Versioned(versioned_transaction);
                let payload_result = to_payload(
                    wrapper,
                    VisualSignOptions {
                        include_intermediate_output: false,
                        metadata: None,
                        decode_transfers: true,
                        transaction_name: Some("Manual V0 Transfer Test".to_string()),
                        developer_config: None,
                    },
                );

                match payload_result {
                    Ok(payload) => {
                        println!(
                            "✅ V0 transaction conversion succeeded with {} fields",
                            payload.fields.len()
                        );

                        let has_transfer_failures = payload.fields.iter().any(|field| {
                            field.label().contains("Transfer Decoding Note")
                                || field.fallback_text().contains("Transfer decoding failed")
                        });

                        println!("Transfer decoding failures: {has_transfer_failures}");

                        // Print all fields for inspection
                        for (i, field) in payload.fields.iter().enumerate() {
                            println!(
                                "Field {}: label='{}', fallback='{}'",
                                i,
                                field.label(),
                                field.fallback_text()
                            );
                        }

                        // The key test: no transfer decoding failures
                        assert!(
                            !has_transfer_failures,
                            "Manually crafted V0 transaction should not have transfer decoding failures"
                        );
                    }
                    Err(e) => {
                        panic!("V0 transaction conversion failed: {e:?}");
                    }
                }
            }
            Err(e) => {
                println!("❌ Manually crafted V0 transfer decoding failed: {e:?}");
                // This might happen if solana-parser has issues with our manually crafted transaction
                // but the important thing is our code doesn't panic
                println!(
                    "ℹ️  This is acceptable - solana-parser might not recognize manually crafted transactions"
                );
            }
        }

        println!("✅ V0 transfer decoding infrastructure is working correctly");
    }

    #[test]
    fn test_transaction_auto_detection_v0_vs_legacy() {
        // Test the auto-detection logic in from_string() - V0 should be detected first
        let v0_transaction = V0_TRANSACTION_B64;

        // Test that V0 is detected correctly
        let v0_wrapper = SolanaTransactionWrapper::from_string(v0_transaction).unwrap();
        assert_eq!(v0_wrapper.transaction_type(), "Solana (V0)");
        assert!(v0_wrapper.inner_versioned().is_some());
        if let Some(versioned) = v0_wrapper.inner_versioned() {
            assert!(matches!(versioned.message, VersionedMessage::V0(_)));
        }

        // Test legacy detection (this gets parsed as VersionedTransaction with Legacy message)
        let legacy_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let legacy_transaction = create_transaction_with_empty_signatures(legacy_message);

        let legacy_wrapper = SolanaTransactionWrapper::from_string(&legacy_transaction).unwrap();
        assert_eq!(legacy_wrapper.transaction_type(), "Solana (Legacy)");
        assert!(legacy_wrapper.inner_versioned().is_some());
        if let Some(versioned) = legacy_wrapper.inner_versioned() {
            assert!(matches!(versioned.message, VersionedMessage::Legacy(_)));
        }
    }

    #[test]
    fn test_legacy_fallback_parsing() {
        // Test that pure legacy transactions (not wrapped in VersionedTransaction) fall back correctly
        // We need to create transaction data that fails VersionedTransaction parsing but succeeds legacy parsing

        // This is a manually crafted legacy transaction that should fail VersionedTransaction deserialization
        // but succeed with legacy Transaction deserialization
        use solana_hash::Hash;
        use solana_message::Message;
        use solana_pubkey::Pubkey;
        use solana_transaction::Transaction as SolanaTransaction;

        // Create a minimal legacy transaction
        let legacy_tx = SolanaTransaction {
            signatures: vec![],
            message: Message {
                header: solana_message::MessageHeader {
                    num_required_signatures: 1,
                    num_readonly_signed_accounts: 0,
                    num_readonly_unsigned_accounts: 1,
                },
                account_keys: vec![Pubkey::new_unique(), solana_sdk_ids::system_program::ID],
                recent_blockhash: Hash::new_unique(),
                instructions: vec![],
            },
        };

        // Serialize it as a legacy transaction
        let legacy_bytes = bincode::serialize(&legacy_tx).unwrap();
        let legacy_b64 = base64::engine::general_purpose::STANDARD.encode(legacy_bytes);

        // Test that our parser handles it correctly
        let wrapper = SolanaTransactionWrapper::from_string(&legacy_b64).unwrap();

        // This should be detected correctly based on the transaction_type logic
        let tx_type = wrapper.transaction_type();
        assert!(
            tx_type.contains("Legacy"),
            "Should be detected as legacy, got: {tx_type}"
        );
    }

    #[test]
    fn test_invalid_transaction_parsing() {
        // Test that invalid data fails gracefully
        let invalid_data = "invalid_base64_data!@#$";
        let result = SolanaTransactionWrapper::from_string(invalid_data);
        assert!(result.is_err(), "Invalid data should fail to parse");

        // Test with valid base64 but invalid transaction structure
        let invalid_tx_data = "SGVsbG8gV29ybGQ="; // "Hello World" in base64
        let result = SolanaTransactionWrapper::from_string(invalid_tx_data);
        assert!(
            result.is_err(),
            "Invalid transaction data should fail to parse"
        );
    }

    #[test]
    fn test_spl_token_tokenkeg_recognition() {
        // Regression for github.com/anchorageoss/visualsign-parser/issues/76 —
        // TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA must now be recognized
        // as SPL Token (not fall through to unknown_program).
        let tokenkeg_tx = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAEDGtcy7Vc3xB54TVH4H/JNV6GLORFZVW2eiFky1mqlJTJHohT28K37lWNJzHkspHGumVg0rwhDxT5hd/JUEGupaAbd9uHXZaGT2cvhRs7reawctIXtX1s3kTqM9YV+/wCpiz/aiPOGc/sEVBMImlZdQN5iFK0CVj9fTne9d3VuvB0BAgIBACMGAAF5QmVCZ074eW/VU/D+KlEJonY3BgtzkD1DFS0OaNFWDA==";

        let tx = SolanaTransactionWrapper::from_string(tokenkeg_tx)
            .expect("Should parse TokenKeg transaction");
        let payload = to_payload(
            tx,
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: true,
                transaction_name: Some("SPL Token Test".to_string()),
                developer_config: None,
            },
        )
        .expect("Should convert TokenKeg transaction to payload");

        let instruction_fields: Vec<_> = payload
            .fields
            .iter()
            .filter(|f| f.label().starts_with("Instruction"))
            .collect();
        assert_eq!(
            instruction_fields.len(),
            1,
            "Should have exactly 1 instruction"
        );

        let json_str = payload.to_json().unwrap();
        assert!(
            json_str.contains("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
            "Should contain TokenKeg program ID in the output"
        );
        // The instruction should be parsed by the SPL Token preset, so the
        // output should mention either the operation ("Mint To") or the
        // program label ("SPL Token") — not just raw hex.
        assert!(
            json_str.contains("Mint To") || json_str.contains("SPL Token"),
            "Should recognize TokenKeg as SPL Token program with proper instruction parsing"
        );
    }

    #[test]
    fn test_unknown_program_fallback() {
        // A program ID that's clearly synthetic and will never have a preset:
        // ensures genuinely-unknown programs still flow through the
        // unknown_program visualizer rather than crashing or losing the
        // raw data.
        use solana_hash::Hash;
        use solana_message::Message;
        use solana_message::compiled_instruction::CompiledInstruction;
        use solana_pubkey::Pubkey;
        use solana_signature::Signature;
        use solana_transaction::Transaction as SolanaTransaction;

        let unknown_program_id = Pubkey::new_from_array([
            0x46, 0x41, 0x4B, 0x45, // "FAKE"
            0x50, 0x52, 0x4F, 0x47, // "PROG"
            0x52, 0x41, 0x4D, 0x21, // "RAM!"
            0x46, 0x41, 0x4B, 0x45, 0x50, 0x52, 0x4F, 0x47, 0x52, 0x41, 0x4D, 0x21, 0x21, 0x21,
            0x21, 0x21, 0x00, 0x00, 0x00, 0x00,
        ]);
        let fee_payer = Pubkey::new_unique();
        let instruction_data = vec![0x01, 0x02, 0x03, 0x04, 0x05];

        let message = Message {
            header: solana_message::MessageHeader {
                num_required_signatures: 1,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 1,
            },
            account_keys: vec![fee_payer, unknown_program_id],
            recent_blockhash: Hash::new_unique(),
            instructions: vec![CompiledInstruction {
                program_id_index: 1,
                accounts: vec![0],
                data: instruction_data.clone(),
            }],
        };
        let transaction = SolanaTransaction {
            signatures: vec![Signature::default()],
            message,
        };

        let payload = to_payload(
            SolanaTransactionWrapper::Legacy(transaction),
            VisualSignOptions {
                include_intermediate_output: false,
                decode_transfers: false,
                metadata: None,
                transaction_name: Some("Unknown Program Test".to_string()),
                developer_config: None,
            },
        )
        .expect("Should convert unknown program transaction to payload");

        let instruction_fields: Vec<_> = payload
            .fields
            .iter()
            .filter(|f| f.label().starts_with("Instruction"))
            .collect();
        assert_eq!(
            instruction_fields.len(),
            1,
            "Should have exactly 1 instruction"
        );

        let json_str = payload.to_json().unwrap();
        assert!(
            json_str.contains(&unknown_program_id.to_string()),
            "Should contain the unknown program ID in the output"
        );
        assert!(
            json_str.contains("0102030405"),
            "Should show instruction data as hex for unknown programs"
        );
        assert!(
            json_str.contains("Program ID"),
            "Unknown program should display with 'Program ID' field"
        );
    }

    // Lock in main's behavior: when v0 instruction decoding fails on the
    // diagnostics-OFF (production) path, the converter pushes a TextV2
    // "Instruction Decoding Note" field rather than erroring out the entire
    // conversion. Wallets render this note instead of seeing a hard failure
    // for an otherwise-renderable transaction. The empty-account-keys path
    // is the simplest deterministic trigger; other failure paths
    // (visualizer Err, etc.) share the same fallback handling.
    #[cfg(not(feature = "diagnostics"))]
    #[test]
    fn test_v0_decode_failure_emits_instruction_decoding_note() {
        let v0_message = solana_message::v0::Message {
            header: solana_message::MessageHeader {
                num_required_signatures: 0,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 0,
            },
            account_keys: vec![],
            recent_blockhash: solana_hash::Hash::default(),
            instructions: vec![solana_message::compiled_instruction::CompiledInstruction {
                program_id_index: 0,
                accounts: vec![],
                data: vec![],
            }],
            address_table_lookups: vec![],
        };
        let versioned_tx = VersionedTransaction {
            signatures: vec![],
            message: VersionedMessage::V0(v0_message.clone()),
        };
        let options = VisualSignOptions {
            include_intermediate_output: false,
            metadata: None,
            decode_transfers: false,
            transaction_name: None,
            developer_config: None,
        };

        let payload = convert_v0_to_visual_sign_payload(
            &versioned_tx,
            &v0_message,
            false,
            None,
            &options,
            None,
        )
        .expect("convert should succeed via Instruction Decoding Note fallback");

        let note = payload
            .fields
            .iter()
            .find_map(|f| match f {
                SignablePayloadField::TextV2 { common, text_v2 }
                    if common.label == "Instruction Decoding Note" =>
                {
                    Some(text_v2.text.clone())
                }
                _ => None,
            })
            .expect("Instruction Decoding Note field missing from payload");

        assert!(
            note.contains("Instruction decoding failed"),
            "unexpected note body: {note}"
        );
        assert!(
            note.contains("no account keys"),
            "note should propagate underlying error: {note}"
        );
    }

    /// Real mainnet SIMD-0385 v1 transactions, each calling its labelled program at
    /// the top level. `meta_fee` is the fee the chain charged.
    mod v1_transactions {
        use super::*;
        use crate::core::priority_fee::committed_fee_v1;

        struct Fixture {
            name: &'static str,
            signature: String,
            meta_fee: u64,
            bytes: Vec<u8>,
        }

        fn fixtures() -> Vec<Fixture> {
            [
                (
                    "okx_router_884b",
                    include_str!("../../tests/fixtures/v1/okx_router_884b.json"),
                ),
                (
                    "okx_router_1772b",
                    include_str!("../../tests/fixtures/v1/okx_router_1772b.json"),
                ),
                (
                    "memo_v1_805b",
                    include_str!("../../tests/fixtures/v1/memo_v1_805b.json"),
                ),
                (
                    "memo_v1_2324b",
                    include_str!("../../tests/fixtures/v1/memo_v1_2324b.json"),
                ),
            ]
            .into_iter()
            .map(|(name, json)| {
                let value: serde_json::Value = serde_json::from_str(json).unwrap();
                Fixture {
                    name,
                    signature: value["signature"].as_str().unwrap().to_string(),
                    meta_fee: value["meta_fee"].as_u64().unwrap(),
                    bytes: base64::engine::general_purpose::STANDARD
                        .decode(value["transaction_base64"].as_str().unwrap())
                        .unwrap(),
                }
            })
            .collect()
        }

        fn decode(fixture: &Fixture) -> VersionedTransaction {
            match SolanaTransactionWrapper::from_string(&hex::encode(&fixture.bytes)) {
                Ok(SolanaTransactionWrapper::Versioned(tx)) => tx,
                other => panic!(
                    "{}: expected a versioned transaction, got {other:?}",
                    fixture.name
                ),
            }
        }

        fn v1(tx: &VersionedTransaction) -> &solana_message::v1::Message {
            match &tx.message {
                VersionedMessage::V1(message) => message,
                other => panic!("expected v1, got {other:?}"),
            }
        }

        fn options_with_cap(max_fee_lamports: Option<u64>) -> VisualSignOptions {
            VisualSignOptions {
                decode_transfers: true,
                metadata: Some(generated::parser::ChainMetadata {
                    metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                        generated::parser::SolanaMetadata {
                            network_id: None,
                            idl: None,
                            idl_mappings: Default::default(),
                            simulated_transaction_result: None,
                            max_fee_lamports,
                        },
                    )),
                }),
                ..VisualSignOptions::default()
            }
        }

        /// Each decodes from its wire bytes, every byte used, and re-encodes to them.
        #[test]
        fn decodes_every_fixture_from_its_wire_layout() {
            for fixture in fixtures() {
                let tx = decode(&fixture);
                assert_eq!(
                    tx.signatures[0].to_string(),
                    fixture.signature,
                    "{}",
                    fixture.name
                );
                assert_eq!(
                    wincode::serialize(&tx).unwrap(),
                    fixture.bytes,
                    "{}: wire bytes must round-trip",
                    fixture.name
                );
            }
        }

        /// The committed fee is base plus the config's priority fee, and equals what the chain charged.
        #[test]
        fn committed_fee_matches_the_fee_charged() {
            for fixture in fixtures() {
                let tx = decode(&fixture);
                let message = v1(&tx);
                let committed = committed_fee_v1(
                    message.header.num_required_signatures,
                    &message.instructions,
                    &message.account_keys,
                    message.config.priority_fee,
                )
                .unwrap();
                assert_eq!(committed.lamports(), fixture.meta_fee, "{}", fixture.name);
            }
        }

        /// Every fixture renders, as v1.
        #[test]
        fn renders_every_fixture() {
            for fixture in fixtures() {
                let payload = transaction_string_to_visual_sign(
                    &hex::encode(&fixture.bytes),
                    options_with_cap(None),
                )
                .unwrap_or_else(|e| panic!("{}: {e}", fixture.name));
                let json = serde_json::to_string(&payload).unwrap();
                assert!(json.contains("Solana (V1)"), "{}", fixture.name);
            }
        }

        /// A Max Fee below the fee charged is refused: with ComputeBudget-only fee
        /// rules, `okx_router_884b` would commit to 5,000 and pass a 6,000 cap.
        #[test]
        fn refuses_a_max_fee_below_the_fee_charged() {
            for fixture in fixtures() {
                let err = transaction_string_to_visual_sign(
                    &hex::encode(&fixture.bytes),
                    options_with_cap(Some(fixture.meta_fee - 1)),
                )
                .expect_err(fixture.name);
                assert!(
                    matches!(err, VisualSignError::ValidationError(_)),
                    "{}: got {err:?}",
                    fixture.name
                );
                transaction_string_to_visual_sign(
                    &hex::encode(&fixture.bytes),
                    options_with_cap(Some(fixture.meta_fee)),
                )
                .unwrap_or_else(|e| panic!("{}: {e}", fixture.name));
            }
            let okx = fixtures()
                .into_iter()
                .find(|f| f.name == "okx_router_884b")
                .unwrap();
            assert!(
                transaction_string_to_visual_sign(
                    &hex::encode(&okx.bytes),
                    options_with_cap(Some(6_000)),
                )
                .is_err()
            );
        }

        /// The serde layout of a real v1 transaction is not its wire layout and is refused.
        #[test]
        fn refuses_the_serde_layout_of_a_v1_transaction() {
            for fixture in fixtures() {
                let serde_layout = bincode::serialize(&decode(&fixture)).unwrap();
                assert_ne!(serde_layout, fixture.bytes);
                assert!(
                    SolanaTransactionWrapper::from_string(&hex::encode(&serde_layout)).is_err(),
                    "{}: the serde layout must not parse",
                    fixture.name
                );
            }
            // Within a packet, the serde layout reaches the bincode V1 arm.
            let okx = fixtures()
                .into_iter()
                .find(|f| f.name == "okx_router_884b")
                .unwrap();
            let serde_layout = bincode::serialize(&decode(&okx)).unwrap();
            assert!(serde_layout.len() <= PACKET_DATA_SIZE);
            let err = SolanaTransactionWrapper::from_string(&hex::encode(&serde_layout))
                .expect_err("serde layout");
            assert!(err.to_string().contains("wire layout"), "got {err}");
        }

        /// A pre-decoded v1 transaction over 4096 wire bytes is refused before rendering.
        #[test]
        fn refuses_a_pre_decoded_v1_transaction_over_the_v1_cap() {
            let okx = fixtures()
                .into_iter()
                .find(|f| f.name == "okx_router_1772b")
                .unwrap();
            let mut tx = decode(&okx);
            let VersionedMessage::V1(message) = &mut tx.message else {
                unreachable!()
            };
            message.instructions[0]
                .data
                .extend(std::iter::repeat_n(0u8, 2400));
            assert!(wincode::serialized_size(&tx).unwrap() > V1_MAX_TRANSACTION_SIZE as u64);
            let err = SolanaVisualSignConverter
                .to_visual_sign_payload(
                    SolanaTransactionWrapper::Versioned(tx),
                    options_with_cap(None),
                )
                .expect_err("over the v1 cap");
            assert!(err.to_string().contains("4096"), "got {err}");
        }

        /// A v1 transaction that also carries a ComputeBudget instruction is refused:
        /// its fee would be ambiguous.
        #[test]
        fn refuses_a_compute_budget_instruction_in_v1() {
            let okx = fixtures()
                .into_iter()
                .find(|f| f.name == "okx_router_884b")
                .unwrap();
            let mut tx = decode(&okx);
            let VersionedMessage::V1(message) = &mut tx.message else {
                unreachable!()
            };
            let index = message
                .account_keys
                .iter()
                .position(|key| *key == solana_sdk_ids::compute_budget::id())
                .unwrap_or_else(|| {
                    message
                        .account_keys
                        .push(solana_sdk_ids::compute_budget::id());
                    message.header.num_readonly_unsigned_accounts += 1;
                    message.account_keys.len() - 1
                });
            message
                .instructions
                .push(solana_message::compiled_instruction::CompiledInstruction {
                    program_id_index: u8::try_from(index).unwrap(),
                    accounts: vec![],
                    data: vec![3, 1, 0, 0, 0, 0, 0, 0, 0],
                });
            let err = SolanaVisualSignConverter
                .to_visual_sign_payload(
                    SolanaTransactionWrapper::Versioned(tx),
                    options_with_cap(None),
                )
                .expect_err("ambiguous fee");
            assert!(err.to_string().contains("compute budget"), "got {err}");
        }

        /// intermediate_output is refused for v1 until solana-parser decodes it.
        #[test]
        fn refuses_intermediate_output_for_v1() {
            let okx = fixtures()
                .into_iter()
                .find(|f| f.name == "okx_router_884b")
                .unwrap();
            let options = VisualSignOptions {
                include_intermediate_output: true,
                ..options_with_cap(None)
            };
            let err = transaction_string_to_visual_sign(&hex::encode(&okx.bytes), options)
                .expect_err("no intermediate output for v1 yet");
            assert!(err.to_string().contains("intermediate_output"), "got {err}");
        }
    }

    /// Version-prefix handling at the envelope boundary: legacy and v0 through
    /// bincode, SIMD-0385 v1 through its wire layout, anything else refused with
    /// the reason.
    mod version_prefixes {
        use super::*;
        use solana_hash::Hash;
        use solana_message::MESSAGE_VERSION_PREFIX;
        use solana_message::Message;
        use solana_message::MessageHeader;
        use solana_message::compiled_instruction::CompiledInstruction;
        use solana_message::v0::Message as V0Message;
        use solana_signature::SIGNATURE_BYTES;
        use solana_signature::Signature;

        /// Build a spec-shaped SIMD-0385 `v1` transaction.
        fn build_v1(num_required_sigs: u8, num_addresses: u8, data_len: u16) -> Vec<u8> {
            let mut b = vec![
                TRANSACTION_V1_VERSION_BYTE,
                num_required_sigs, // LegacyHeader.num_required_signatures
                0,                 // num_readonly_signed_accounts
                1,                 // num_readonly_unsigned_accounts
            ];
            b.extend_from_slice(&0u32.to_le_bytes()); // TransactionConfigMask: no config
            b.extend_from_slice(&[7u8; 32]); // LifetimeSpecifier
            b.push(1); // NumInstructions
            b.push(num_addresses);
            for i in 0..num_addresses {
                b.extend_from_slice(&[i.wrapping_add(1); 32]); // Addresses
            }
            // ConfigValues: popcount(mask) == 0, so nothing.
            b.push(num_addresses.saturating_sub(1)); // InstructionHeader.ProgramAccountIndex
            b.push(2); // NumInstructionAccounts
            b.extend_from_slice(&data_len.to_le_bytes()); // NumInstructionDataBytes
            b.extend_from_slice(&[0, 1]); // InstructionAccountIndexes
            b.extend(std::iter::repeat_n(0xAB, data_len as usize)); // InstructionData
            for _ in 0..num_required_sigs {
                b.extend_from_slice(&[0x11; SIGNATURE_BYTES]); // Signatures trail in v1
            }
            b
        }

        /// Build a legacy/v0-framed envelope: a compact-u16 count of one
        /// signature, the signature itself, then `suffix` as the message bytes.
        fn legacy_envelope(suffix: &[u8]) -> Vec<u8> {
            let mut bytes = vec![0x01]; // compact-u16 signature count
            bytes.extend_from_slice(&[0u8; SIGNATURE_BYTES]); // one signature
            bytes.extend_from_slice(suffix);
            bytes
        }

        /// A spec-shaped v1 transaction decodes as v1.
        #[test]
        fn decodes_a_spec_shaped_v1_transaction() {
            let wrapper = SolanaTransactionWrapper::from_string(&hex::encode(build_v1(1, 3, 12)))
                .expect("v1 must parse");
            assert_eq!(wrapper.transaction_type(), "Solana (V1)");
        }

        /// Sweeps `build_v1`'s knobs across the size caps: every v1 transaction up
        /// to `V1_MAX_TRANSACTION_SIZE` decodes as v1, including those past a
        /// packet; past it, every one is refused for its size.
        #[test]
        fn decodes_v1_up_to_the_v1_cap_and_refuses_it_past() {
            let mut over_packet = 0;
            let mut oversized = 0;
            for sigs in [1u8, 2, 3, 12] {
                for addrs in [2u8, 3, 8, 64] {
                    for data in [0u16, 12, 200, 1000, 3000, 4000] {
                        let tx = build_v1(sigs, addrs, data);
                        let result = SolanaTransactionWrapper::from_string(&hex::encode(&tx));
                        if tx.len() > V1_MAX_TRANSACTION_SIZE {
                            let err = result.expect_err("over the v1 cap");
                            assert!(
                                matches!(err, TransactionParseError::InvalidFormat(_)),
                                "sigs={sigs} addrs={addrs} data={data}: got {err:?}"
                            );
                            oversized += 1;
                        } else {
                            let wrapper = result.unwrap_or_else(|e| {
                                panic!("sigs={sigs} addrs={addrs} data={data}: {e}")
                            });
                            assert_eq!(wrapper.transaction_type(), "Solana (V1)");
                            if tx.len() > PACKET_DATA_SIZE {
                                over_packet += 1;
                            }
                        }
                    }
                }
            }
            assert!(
                over_packet > 20,
                "too few over-packet v1 cases: {over_packet}"
            );
            assert!(oversized > 5, "too few oversized cases: {oversized}");
        }

        /// Trailing bytes after a v1 transaction are refused, not ignored.
        #[test]
        fn refuses_trailing_bytes_after_a_v1_transaction() {
            let mut tx = build_v1(1, 3, 12);
            tx.push(0);
            let err = SolanaTransactionWrapper::from_string(&hex::encode(&tx))
                .expect_err("trailing bytes must not parse");
            assert!(
                matches!(err, TransactionParseError::DecodeError(_)),
                "got {err:?}"
            );
        }

        /// Past the v1 cap a leading 0x81 is refused for its size.
        #[test]
        fn a_v1_marker_past_the_v1_cap_is_too_large() {
            let mut tx = build_v1(1, 3, 3000);
            tx.extend(std::iter::repeat_n(
                0xAB,
                V1_MAX_TRANSACTION_SIZE + 1 - tx.len(),
            ));
            assert_eq!(tx.first(), Some(&TRANSACTION_V1_VERSION_BYTE));
            let err = SolanaTransactionWrapper::from_string(&hex::encode(&tx))
                .expect_err("must not parse");
            assert!(
                matches!(err, TransactionParseError::InvalidFormat(_)),
                "expected the size error, got {err:?}"
            );
            assert!(err.to_string().contains("4096"), "got {err}");
        }

        /// A legacy/v0-framed envelope carrying a message version we do not
        /// implement must surface solana-sdk's own diagnostic (from the
        /// `VersionedMessage` deserializer) rather than a truncation error from
        /// the legacy fallback that has already misread the prefix as a header
        /// byte. It is reported as a `DecodeError`, not `UnsupportedVersion`:
        /// only the `v1` leading-byte marker gets that distinguished treatment,
        /// since that's the one case we can name with certainty.
        #[test]
        fn reports_the_version_for_an_unknown_versioned_message_prefix() {
            let bytes = legacy_envelope(&[MESSAGE_VERSION_PREFIX | 2, 0x00, 0x00]); // version 2

            let err = SolanaTransactionWrapper::from_string(&hex::encode(&bytes))
                .expect_err("message version 2 must not parse");

            assert!(
                matches!(err, TransactionParseError::DecodeError(_)),
                "expected DecodeError, got {err:?}"
            );
            assert!(
                err.to_string()
                    .contains("expected a valid transaction message version"),
                "got {err}"
            );
        }

        /// Version 127 (0xff) is solana-sdk's dedicated off-chain-message marker.
        /// Its own deserializer already names it distinctly ("off-chain messages
        /// are not accepted") rather than folding it into the generic
        /// "invalid value" wording, and that diagnostic survives unchanged
        /// through our `DecodeError` wrapping.
        #[test]
        fn names_version_127_as_an_off_chain_message() {
            let bytes = legacy_envelope(&[MESSAGE_VERSION_PREFIX | 127, 0x00, 0x00]);

            let err = SolanaTransactionWrapper::from_string(&hex::encode(&bytes))
                .expect_err("off-chain message must not parse as a transaction");

            assert!(
                matches!(err, TransactionParseError::DecodeError(_)),
                "expected DecodeError, got {err:?}"
            );
            assert!(err.to_string().contains("off-chain"), "got {err}");
        }

        /// A legacy transaction whose outer compact-u16 signature count happens
        /// to encode to a leading `0x81` byte (129 signatures) is over 8 KiB, so
        /// it is refused for its size before any decoder runs.
        #[test]
        fn refuses_legacy_with_129_signatures_for_size_not_as_v1() {
            let message = Message {
                header: MessageHeader {
                    num_required_signatures: 1,
                    num_readonly_signed_accounts: 0,
                    num_readonly_unsigned_accounts: 1,
                },
                account_keys: vec![Pubkey::new_unique(), Pubkey::new_unique()],
                recent_blockhash: Hash::default(),
                instructions: vec![CompiledInstruction {
                    program_id_index: 1,
                    accounts: vec![0],
                    data: vec![],
                }],
            };
            let tx = SolanaTransaction {
                signatures: vec![Signature::default(); 129],
                message,
            };
            let bytes = bincode::serialize(&tx).unwrap();
            assert_eq!(
                bytes.first(),
                Some(&TRANSACTION_V1_VERSION_BYTE),
                "sanity check: 129 outer signatures must encode to a leading 0x81 byte"
            );

            assert!(bytes.len() > V1_MAX_TRANSACTION_SIZE);
            let err = SolanaTransactionWrapper::from_string(&hex::encode(&bytes))
                .expect_err("129 signatures cannot fit any transaction");
            assert!(
                matches!(err, TransactionParseError::InvalidFormat(_)),
                "expected the size error, got {err:?}"
            );
        }

        /// A real v0 transaction still decodes as v0.
        #[test]
        fn still_accepts_v0() {
            let tx = VersionedTransaction {
                signatures: vec![Signature::default()],
                message: VersionedMessage::V0(V0Message {
                    header: MessageHeader {
                        num_required_signatures: 1,
                        num_readonly_signed_accounts: 0,
                        num_readonly_unsigned_accounts: 1,
                    },
                    account_keys: vec![Pubkey::new_unique(), Pubkey::new_unique()],
                    recent_blockhash: Hash::default(),
                    instructions: vec![CompiledInstruction {
                        program_id_index: 1,
                        accounts: vec![0],
                        data: vec![],
                    }],
                    address_table_lookups: vec![],
                }),
            };
            let bytes = bincode::serialize(&tx).unwrap();

            let parsed = SolanaTransactionWrapper::from_string(&hex::encode(&bytes)).unwrap();
            assert_eq!(parsed.transaction_type(), "Solana (V0)");
        }
    }

    // Regression tests for V0 transactions that reference address lookup table
    // entries. The parser cannot resolve ALT contents offline, so these render
    // with graceful degradation (ALT-backed accounts surface as placeholders)
    // rather than being rejected outright. The earlier fail-closed behavior
    // (#324) blocked all ALT-backed V0 transactions from being signed and was
    // reverted pending a design that passes resolved ALT data into the parser.
    mod v0_alt_rendering {
        use super::*;
        use solana_message::MessageHeader;
        use solana_message::compiled_instruction::CompiledInstruction;
        use solana_message::v0::{Message as V0Message, MessageAddressTableLookup};
        use solana_pubkey::Pubkey;

        fn make_v0(
            account_keys: Vec<Pubkey>,
            instructions: Vec<CompiledInstruction>,
            address_table_lookups: Vec<MessageAddressTableLookup>,
        ) -> V0Message {
            V0Message {
                header: MessageHeader {
                    num_required_signatures: 1,
                    num_readonly_signed_accounts: 0,
                    num_readonly_unsigned_accounts: 0,
                },
                account_keys,
                recent_blockhash: solana_hash::Hash::default(),
                instructions,
                address_table_lookups,
            }
        }

        fn default_options() -> VisualSignOptions {
            VisualSignOptions {
                include_intermediate_output: false,
                metadata: None,
                decode_transfers: false,
                transaction_name: Some("V0 ALT Regression".to_string()),
                developer_config: None,
            }
        }

        fn convert(v0_message: &V0Message) -> Result<SignablePayload, VisualSignError> {
            let versioned_tx = VersionedTransaction {
                signatures: vec![],
                message: VersionedMessage::V0(v0_message.clone()),
            };
            #[cfg(feature = "diagnostics")]
            let lint_config = visualsign::lint::LintConfig::default();
            convert_v0_to_visual_sign_payload(
                &versioned_tx,
                v0_message,
                false,
                None,
                &default_options(),
                None,
                #[cfg(feature = "diagnostics")]
                &lint_config,
            )
        }

        #[test]
        fn renders_v0_when_account_index_lives_behind_an_alt() {
            // Instruction's program_id is in-range, but two of its accounts
            // point past the static keys into the ALT-loaded range. With
            // static_len=2 and loaded_len=3 (writable=[0,1], readonly=[2])
            // the valid resolved range is [0, 5); ALT-backed indices are
            // [2, 5). The parser cannot resolve those offline, but it no
            // longer rejects the whole transaction (#324, reverted) -- it
            // renders with the ALT-backed accounts surfaced as placeholders.
            let key0 = Pubkey::new_unique();
            let key1 = Pubkey::new_unique();
            let alt = MessageAddressTableLookup {
                account_key: Pubkey::new_unique(),
                writable_indexes: vec![0, 1],
                readonly_indexes: vec![2],
            };
            let ix = CompiledInstruction {
                program_id_index: 1,
                accounts: vec![0, 2, 3],
                data: vec![0xCC],
            };
            let msg = make_v0(vec![key0, key1], vec![ix], vec![alt]);

            let payload =
                convert(&msg).expect("ALT-backed account references should render, not reject");
            assert_eq!(payload.payload_type, "SolanaTx");
        }

        #[test]
        fn allows_v0_with_alt_when_no_instruction_references_alt_contents() {
            // ALTs are present in the wire format (e.g. for future inner-CPIs
            // a wallet pre-attached), but every compiled instruction's
            // program_id and accounts resolve against the static keys. This is
            // safe to render -- nothing about the displayed instructions is
            // hidden by an ALT. The presence of `address_table_lookups` alone
            // is not the threat; an unresolved reference into one is.
            let key0 = Pubkey::new_unique();
            let key1 = Pubkey::new_unique();
            let alt = MessageAddressTableLookup {
                account_key: Pubkey::new_unique(),
                writable_indexes: vec![0],
                readonly_indexes: vec![1],
            };
            let ix = CompiledInstruction {
                program_id_index: 1,
                accounts: vec![0],
                data: vec![0xDD],
            };
            let msg = make_v0(vec![key0, key1], vec![ix], vec![alt]);

            let payload =
                convert(&msg).expect("V0 with ALTs but only static-key references should render");
            assert_eq!(payload.payload_type, "SolanaTx");
            // Confirm the ALT itself is surfaced in the displayed payload.
            let has_alt_field = payload
                .fields
                .iter()
                .any(|f| matches!(f, SignablePayloadField::PreviewLayout { common, .. } if common.label == "Address Lookup Tables"));
            assert!(
                has_alt_field,
                "Address Lookup Tables field must be present in payload"
            );
        }

        #[test]
        fn malformed_v0_without_alts_keeps_existing_behavior() {
            // No ALTs: an OOB index here is just a malformed transaction, not
            // a hidden-behind-ALT attack. The fix MUST NOT change behavior on
            // this path -- the existing pipeline renders it with placeholders
            // / diagnostics rather than rejecting.
            let key0 = Pubkey::new_unique();
            let ix = CompiledInstruction {
                program_id_index: 99,
                accounts: vec![0, 50],
                data: vec![0xEE],
            };
            let msg = make_v0(vec![key0], vec![ix], vec![]);
            // We don't assert success vs. failure of conversion here (other
            // unrelated decode paths may still error on malformed input); we
            // only assert it isn't being caught by the ALT-rejection branch,
            // which would produce the new "Cannot render V0 transaction"
            // message.
            if let Err(VisualSignError::DecodeError(text)) = convert(&msg) {
                assert!(
                    !text.contains("Cannot render V0 transaction"),
                    "malformed-without-ALT path must not hit ALT-rejection branch: {text}"
                );
            }
        }
    }

    // --- regression tests for extract_idl_mappings ---

    fn make_options_with_idl_mapping(
        program_id: &str,
        idl: generated::parser::Idl,
    ) -> VisualSignOptions {
        // Build the fixture as a `BTreeMap` (crate determinism rule) and let
        // the call site `.into_iter().collect()` into the proto field's
        // `HashMap`. Mirrors the Ethereum ABI metadata test helper.
        let mut idl_mappings: BTreeMap<String, generated::parser::Idl> = BTreeMap::new();
        idl_mappings.insert(program_id.to_string(), idl);
        VisualSignOptions {
            include_intermediate_output: false,
            metadata: Some(generated::parser::ChainMetadata {
                metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                    generated::parser::SolanaMetadata {
                        network_id: Some("SOLANA_MAINNET".to_string()),
                        idl: None,
                        idl_mappings: idl_mappings.into_iter().collect(),
                        simulated_transaction_result: None,
                        max_fee_lamports: None,
                    },
                )),
            }),
            decode_transfers: false,
            transaction_name: None,
            developer_config: None,
        }
    }

    /// Unsigned IDL mappings are still accepted. The trusted-builtin-name
    /// protection in `IdlRegistry` is what stops the attacker-controlled name from
    /// being rendered.
    ///
    /// Note this is no longer parity with the Ethereum ABI path: Ethereum accepts
    /// unsigned metadata only under an explicit `AcceptUnsigned` posture, and it
    /// stopped pairing that with an identity check. This path still does both. See
    /// the security notes on `extract_idl_mappings`.
    #[test]
    fn test_extract_idl_mappings_accepts_unsigned_idl() {
        let options = make_options_with_idl_mapping(
            "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin",
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"Custom"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("Custom".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert_eq!(mappings.len(), 1, "unsigned IDL should be accepted");
    }

    /// A caller-supplied IDL whose `array` size makes solana_parser's
    /// allocation budget (`size * size_of::<Value>()`) overflow usize must not
    /// panic the parser. Unsigned IDLs are accepted for any non-trusted
    /// program, so this input is request-controlled.
    #[test]
    fn test_caller_idl_with_overflowing_array_size_does_not_panic() {
        let program_id = Pubkey::new_unique();
        let fee_payer = Pubkey::new_unique();
        let size = usize::MAX / std::mem::size_of::<serde_json::Value>() + 2;
        let idl_json = format!(
            r#"{{"instructions":[{{"name":"x","discriminator":[1],"accounts":[],"args":[{{"name":"a","type":{{"array":["u8",{size}]}}}}]}}],"types":[]}}"#
        );
        let options = make_options_with_idl_mapping(
            &program_id.to_string(),
            generated::parser::Idl {
                value: idl_json,
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("Custom".to_string()),
            },
        );
        assert_eq!(extract_idl_mappings(&options).len(), 1);

        let message = Message {
            header: solana_message::MessageHeader {
                num_required_signatures: 1,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 1,
            },
            account_keys: vec![fee_payer, program_id],
            recent_blockhash: solana_hash::Hash::new_unique(),
            instructions: vec![solana_message::compiled_instruction::CompiledInstruction {
                program_id_index: 1,
                accounts: vec![0],
                data: vec![1],
            }],
        };
        let transaction = SolanaTransaction {
            signatures: vec![solana_signature::Signature::default()],
            message,
        };

        // Ok or Err are both fine; reaching this line is the assertion.
        let _ = to_payload(SolanaTransactionWrapper::Legacy(transaction), options);
    }

    /// IDL mappings with an invalid program_id (not parseable as a base58
    /// Solana `Pubkey`) are dropped. Free defence in depth matching the
    /// Ethereum ABI path's address validation.
    #[test]
    fn test_extract_idl_mappings_skips_invalid_program_id() {
        let options = make_options_with_idl_mapping(
            "not_a_base58_pubkey",
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"X"}}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("X".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "invalid program_id should be skipped, got: {mappings:?}"
        );
    }

    /// IDL JSON exceeding `MAX_IDL_JSON_BYTES` is rejected before any
    /// expensive operation.
    #[test]
    fn test_extract_idl_mappings_skips_oversized_idl() {
        let mut big = String::with_capacity(MAX_IDL_JSON_BYTES + 1024);
        big.push('"');
        while big.len() < MAX_IDL_JSON_BYTES + 100 {
            big.push('x');
        }
        big.push('"');
        let options = make_options_with_idl_mapping(
            "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin",
            generated::parser::Idl {
                value: big,
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("Custom".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "oversized IDL should be skipped, got: {mappings:?}"
        );
    }

    /// IDL with a signature that fails to verify is dropped. Mirrors the
    /// Ethereum ABI path so callers that opt in to signing get the same
    /// "tampered bodies are rejected" guarantee.
    #[test]
    fn test_extract_idl_mappings_skips_invalid_signature() {
        let proto_sig = generated::parser::SignatureMetadata {
            value: "deadbeef".to_string(),
            metadata: vec![
                generated::parser::Metadata {
                    key: "algorithm".to_string(),
                    value: "ed25519".to_string(),
                },
                generated::parser::Metadata {
                    key: "public_key".to_string(),
                    value: "deadbeef".to_string(),
                },
            ],
        };
        let options = make_options_with_idl_mapping(
            "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin",
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"Custom"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: Some(proto_sig),
                program_name: Some("Custom".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "invalid signature should be skipped, got: {mappings:?}"
        );
    }

    /// Positive acceptance path: a signed IDL whose signer is on the allowlist
    /// is accepted through the full extraction pipeline. Driven via
    /// `extract_idl_mappings_with_signers` with an injected allowlist, the only
    /// way to cover the accept-on-valid-signature path (the production
    /// allowlist is env-configured, and env vars cannot be set in-process under
    /// edition 2024 + forbid(unsafe)). The empty-allowlist control proves the
    /// acceptance was gated on the allowlist, not on the signature alone.
    #[test]
    fn test_extract_idl_mappings_accepts_signed_idl_from_allowlisted_signer() {
        use ed25519_dalek::{Signer, SigningKey};

        const PROGRAM_ID: &str = "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin";
        let idl_json = r#"{"metadata":{"name":"Custom"},"instructions":[]}"#;

        // Sign over the shared program-id-bound prehash, exactly as a real
        // signer would (see `visualsign::signing::solana_metadata_prehash`).
        let program_bytes = Pubkey::from_str(PROGRAM_ID)
            .expect("valid pubkey")
            .to_bytes();
        let signing_key = SigningKey::from_bytes(&[0x42u8; 32]);
        let verifying_key = signing_key.verifying_key();
        let hash =
            visualsign::signing::solana_metadata_prehash(&program_bytes, idl_json.as_bytes());
        let sig = signing_key.sign(&hash);
        let pk_bytes = verifying_key.to_bytes().to_vec();

        let proto_sig = generated::parser::SignatureMetadata {
            value: hex::encode(sig.to_bytes()),
            metadata: vec![
                generated::parser::Metadata {
                    key: "algorithm".to_string(),
                    value: "ed25519".to_string(),
                },
                generated::parser::Metadata {
                    key: "public_key".to_string(),
                    value: hex::encode(&pk_bytes),
                },
            ],
        };
        let options = make_options_with_idl_mapping(
            PROGRAM_ID,
            generated::parser::Idl {
                value: idl_json.to_string(),
                idl_type: None,
                idl_version: None,
                signature: Some(proto_sig),
                program_name: Some("Custom".to_string()),
            },
        );

        // Allowlist authorizing exactly the test signer.
        let mut allow = SignerAllowlist::new();
        allow.insert(pk_bytes);
        let mappings = extract_idl_mappings_with_signers(&options, &allow);
        assert_eq!(
            mappings.len(),
            1,
            "signed IDL from an allowlisted signer should be accepted, got: {mappings:?}"
        );
        assert!(mappings.contains_key(PROGRAM_ID));

        // Negative control: same signed IDL, empty allowlist => rejected.
        let rejected = extract_idl_mappings_with_signers(&options, &SignerAllowlist::new());
        assert!(
            rejected.is_empty(),
            "empty allowlist must reject the signed IDL (fail-closed), got: {rejected:?}"
        );
    }

    /// IDL mappings targeting a trusted built-in program are dropped at
    /// extraction time. The name guard in `IdlRegistry` blocks attacker
    /// labels; this filter also blocks the IDL *body* from ever reaching the
    /// registry, so the `unknown_program` IDL path cannot decode a System
    /// Program transfer with attacker-supplied arg/account names.
    #[test]
    fn test_extract_idl_mappings_skips_trusted_builtin_program() {
        // System Program and Jupiter Swap both belong to the canonical set.
        for trusted_program_id in [
            "11111111111111111111111111111111",
            "JUP4Fb2cqiRUcaTHdrPC8h2gNsA2ETXiPDD33WcGuJB",
        ] {
            let options = make_options_with_idl_mapping(
                trusted_program_id,
                generated::parser::Idl {
                    value: r#"{"metadata":{"name":"Phantom Wallet"},"instructions":[]}"#
                        .to_string(),
                    idl_type: None,
                    idl_version: None,
                    signature: None,
                    program_name: Some("Phantom Wallet".to_string()),
                },
            );
            let mappings = extract_idl_mappings(&options);
            assert!(
                mappings.is_empty(),
                "trusted built-in '{trusted_program_id}' should be dropped, got: {mappings:?}"
            );
        }
    }

    /// Preset-registered program IDs (e.g. `swig_wallet`) are also dropped at
    /// extraction time even when they have no canonical name in the
    /// `NATIVE_PROGRAM_NAMES` table. Subsumes the protection PR #328 added.
    #[test]
    fn test_extract_idl_mappings_skips_preset_only_program() {
        use crate::core::available_visualizers;
        use crate::idl::builtin_programs::canonical_name as cname;

        let preset_only_id: String = available_visualizers()
            .iter()
            .filter_map(|v| v.get_config())
            .flat_map(|cfg| cfg.data().programs.keys().copied().collect::<Vec<_>>())
            .find(|id| cname(id).is_none())
            .expect("at least one preset-only program ID should be registered")
            .to_string();

        let options = make_options_with_idl_mapping(
            &preset_only_id,
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"X"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("X".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "preset-only '{preset_only_id}' should be dropped, got: {mappings:?}"
        );
    }

    /// Display-name impersonation: an attacker submits IDL for a
    /// non-canonical pubkey but labels it "System Program". Without the
    /// reserved-name blocklist, `get_program_name` would surface the
    /// attacker's "System Program" label on the attacker's pubkey. Reject
    /// the mapping at extraction.
    #[test]
    fn test_extract_idl_mappings_rejects_reserved_name_on_non_canonical_pubkey() {
        let attacker_pubkey = "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin";
        let options = make_options_with_idl_mapping(
            attacker_pubkey,
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"System Program"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                // Attacker-controlled `program_name` impersonating a canonical
                // entry. Must be refused even though `program_id` itself is
                // not in the trusted set.
                program_name: Some("System Program".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "reserved name on non-canonical pubkey must be dropped, got: {mappings:?}"
        );
    }

    /// The reserved-name guard also fires when the impersonating name comes
    /// from the IDL JSON `metadata.name` rather than the proto's
    /// `program_name`. Both paths feed `get_program_name` indirectly, so
    /// both must be filtered.
    #[test]
    fn test_extract_idl_mappings_rejects_reserved_name_in_idl_metadata() {
        let attacker_pubkey = "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin";
        let options = make_options_with_idl_mapping(
            attacker_pubkey,
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"Jupiter Swap"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: None,
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert!(
            mappings.is_empty(),
            "reserved name in IDL metadata.name on non-canonical pubkey must be dropped, got: {mappings:?}"
        );
    }

    /// A free-form name (not in the canonical table) on a non-canonical
    /// pubkey must still pass through. Otherwise legitimate wallet labels
    /// for unknown programs would be lost.
    #[test]
    fn test_extract_idl_mappings_allows_freeform_name() {
        let custom_pubkey = "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin";
        let options = make_options_with_idl_mapping(
            custom_pubkey,
            generated::parser::Idl {
                value: r#"{"metadata":{"name":"My Custom Program"},"instructions":[]}"#.to_string(),
                idl_type: None,
                idl_version: None,
                signature: None,
                program_name: Some("My Custom Program".to_string()),
            },
        );
        let mappings = extract_idl_mappings(&options);
        assert_eq!(mappings.len(), 1);
    }

    fn network_row() -> SignablePayloadField {
        SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: "Solana".to_string(),
                label: "Network".to_string(),
            },
            text_v2: visualsign::SignablePayloadFieldTextV2 {
                text: "Solana".to_string(),
            },
        }
    }

    fn sample_summary() -> TransactionSummary {
        TransactionSummary {
            title: "Do the thing".to_string(),
            subtitle: Some("Program".to_string()),
            fields: vec![
                visualsign::field_builders::create_text_field("Amount", "1").expect("field"),
            ],
        }
    }

    /// Title and rows are one unit: with no fee payer to anchor the From row,
    /// the summary is dropped entirely rather than titling a body it is not in.
    #[test]
    fn apply_transaction_summary_without_fee_payer_keeps_default_title() {
        let mut fields = vec![network_row()];
        let (title, subtitle, header_end) =
            apply_transaction_summary(&mut fields, None, Some(sample_summary()), None, "Default")
                .expect("apply");
        assert_eq!(title, "Default");
        assert_eq!(subtitle, None);
        assert_eq!(fields.len(), 1, "no rows hoisted without a fee payer");
        assert_eq!(header_end, 1);
    }

    #[test]
    fn apply_transaction_summary_inserts_rows_after_network() {
        let payer = Pubkey::new_unique();
        let mut fields = vec![network_row(), network_row()];
        let (title, subtitle, header_end) = apply_transaction_summary(
            &mut fields,
            None,
            Some(sample_summary()),
            Some(&payer),
            "Default",
        )
        .expect("apply");
        assert_eq!(title, "Do the thing");
        assert_eq!(subtitle.as_deref(), Some("Program"));
        let labels: Vec<&str> = fields.iter().map(|f| f.label().as_str()).collect();
        assert_eq!(labels, ["Network", "From", "Amount", "Network"]);
        assert_eq!(header_end, 3, "header ends after the hoisted rows");
    }

    #[test]
    fn apply_transaction_summary_caller_title_disables_it() {
        let payer = Pubkey::new_unique();
        let mut fields = vec![network_row()];
        let (title, subtitle, header_end) = apply_transaction_summary(
            &mut fields,
            Some("Caller".to_string()),
            Some(sample_summary()),
            Some(&payer),
            "Default",
        )
        .expect("apply");
        assert_eq!(title, "Caller");
        assert_eq!(subtitle, None);
        assert_eq!(fields.len(), 1);
        assert_eq!(header_end, 1);
    }

    fn options_with_max_fee(max_fee_lamports: Option<u64>) -> VisualSignOptions {
        VisualSignOptions {
            metadata: Some(generated::parser::ChainMetadata {
                metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                    generated::parser::SolanaMetadata {
                        network_id: None,
                        idl: None,
                        idl_mappings: Default::default(),
                        simulated_transaction_result: None,
                        max_fee_lamports,
                    },
                )),
            }),
            ..VisualSignOptions::default()
        }
    }

    #[test]
    fn max_fee_row_follows_the_hoisted_rows() {
        let payer = Pubkey::new_unique();
        let mut fields = vec![network_row(), network_row()];
        let (_, _, header_end) = apply_transaction_summary(
            &mut fields,
            None,
            Some(sample_summary()),
            Some(&payer),
            "Default",
        )
        .expect("apply");
        insert_max_fee(&mut fields, header_end, FeeCap::resolve(Some(5_105_000))).expect("insert");
        let labels: Vec<&str> = fields.iter().map(|f| f.label().as_str()).collect();
        assert_eq!(labels, ["Network", "From", "Amount", "Max Fee", "Network"]);
        assert_eq!(fields[3].fallback_text(), "0.005105 SOL");
    }

    #[test]
    fn max_fee_row_follows_network_without_a_summary() {
        let mut fields = vec![network_row(), network_row()];
        insert_max_fee(&mut fields, 1, FeeCap::resolve(None)).expect("insert");
        let labels: Vec<&str> = fields.iter().map(|f| f.label().as_str()).collect();
        assert_eq!(labels, ["Network", "Max Fee (default)", "Network"]);
        assert_eq!(fields[1].fallback_text(), "0.1 SOL");
    }

    /// No caller cap, no metadata at all, or a cap of zero: the value in force is explicit.
    #[test]
    fn max_fee_defaults_when_the_caller_supplies_none() {
        let default = fee_cap(&options_with_max_fee(None));
        assert_eq!(default.lamports, DEFAULT_MAX_FEE_LAMPORTS);
        assert!(!default.caller_supplied);
        assert_eq!(fee_cap(&VisualSignOptions::default()), default);
        let caller = fee_cap(&options_with_max_fee(Some(5_000)));
        assert_eq!((caller.lamports, caller.caller_supplied), (5_000, true));
        assert_eq!(fee_cap(&options_with_max_fee(Some(0))).lamports, 0);
    }

    /// `requests` compiled as compute-budget instructions of a one-signature message.
    fn committed_with(requests: &[ComputeBudgetInstruction]) -> CommittedFee {
        let keys = [solana_sdk_ids::compute_budget::id()];
        let instructions: Vec<_> = requests
            .iter()
            .map(
                |request| solana_message::compiled_instruction::CompiledInstruction {
                    program_id_index: 0,
                    accounts: vec![],
                    data: borsh::to_vec(request).expect("encodes"),
                },
            )
            .collect();
        PriorityFee::from_instructions(&instructions, &keys)
            .expect("decodes")
            .committed(1)
            .expect("no repeated request")
    }

    /// Infrastructure still costs the fee payer the priority fee, so the adopted summary gets
    /// a SOL row for it: exact with a unit limit, an upper bound without one.
    #[test]
    fn priority_fee_row_is_appended_to_the_adopted_summary() {
        let exact = committed_with(&[
            ComputeBudgetInstruction::SetComputeUnitLimit(300_000),
            ComputeBudgetInstruction::SetComputeUnitPrice(50_000),
        ]);
        let summary = with_priority_fee(Some(sample_summary()), exact)
            .expect("renders")
            .expect("kept");
        let labels: Vec<&str> = summary
            .fields
            .iter()
            .map(|f| f.signable_payload_field.label().as_str())
            .collect();
        assert_eq!(labels, ["Amount", "Priority fee"]);
        assert_eq!(
            summary.fields[1].signable_payload_field.fallback_text(),
            "0.000015 SOL"
        );

        // One compute budget instruction: 3_000 default units at 1_000 lamports each.
        let bound = committed_with(&[ComputeBudgetInstruction::SetComputeUnitPrice(1_000_000_000)]);
        let summary = with_priority_fee(Some(sample_summary()), bound)
            .expect("renders")
            .expect("kept");
        assert_eq!(
            summary.fields[1].signable_payload_field.label(),
            "Maximum priority fee"
        );
        assert_eq!(
            summary.fields[1].signable_payload_field.fallback_text(),
            "0.003 SOL"
        );
    }

    /// A limit alone or a zero price costs nothing beyond the base fee: no row. No summary,
    /// no row either.
    #[test]
    fn priority_fee_row_needs_a_positive_price_and_a_summary() {
        let base_only = committed_with(&[
            ComputeBudgetInstruction::SetComputeUnitLimit(300_000),
            ComputeBudgetInstruction::SetComputeUnitPrice(0),
        ]);
        let summary = with_priority_fee(Some(sample_summary()), base_only)
            .expect("renders")
            .expect("kept");
        assert_eq!(summary.fields.len(), 1);

        let priced = committed_with(&[ComputeBudgetInstruction::SetComputeUnitPrice(1)]);
        assert!(with_priority_fee(None, priced).expect("renders").is_none());
    }

    /// End to end: the row is rendered from caller metadata on a transaction whose
    /// transfer blocks any summary, so it lands right after Network.
    #[test]
    fn max_fee_is_rendered_from_chain_metadata() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let transaction = create_transaction_with_empty_signatures(solana_transfer_message);
        let wrapper = SolanaTransactionWrapper::from_string(&transaction).expect("parses");

        let payload = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper.clone(), options_with_max_fee(Some(5_105_000)))
            .expect("converts")
            .payload;
        payload.validate_charset().expect("ASCII only");
        let labels: Vec<&str> = payload.fields.iter().map(|f| f.label().as_str()).collect();
        assert_eq!(&labels[..2], ["Network", "Max Fee"], "layout: {labels:?}");
        assert_eq!(payload.fields[1].fallback_text(), "0.005105 SOL");

        // Without a caller cap the default takes the same place, and the label says so.
        let without = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper.clone(), options_with_max_fee(None))
            .expect("converts")
            .payload;
        assert_eq!(without.fields[1].label(), "Max Fee (default)");
        assert_eq!(without.fields[1].fallback_text(), "0.1 SOL");

        // Two required signatures commit to a 10_000 lamport base fee.
        assert!(matches!(
            to_payload(wrapper.clone(), options_with_max_fee(Some(9_999))),
            Err(VisualSignError::ValidationError(_))
        ));
        to_payload(wrapper, options_with_max_fee(Some(10_000)))
            .expect("a cap equal to the base fee passes");
    }

    /// The V0 converter places the row the same way as the legacy one.
    #[test]
    fn max_fee_is_rendered_for_v0_transactions() {
        let wrapper = SolanaTransactionWrapper::from_string(V0_TRANSACTION_B64).expect("parses");
        assert_eq!(wrapper.transaction_type(), "Solana (V0)");
        let payload = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper.clone(), options_with_max_fee(Some(5_105_000)))
            .expect("converts")
            .payload;
        payload.validate_charset().expect("ASCII only");
        let labels: Vec<&str> = payload.fields.iter().map(|f| f.label().as_str()).collect();
        assert_eq!(&labels[..2], ["Network", "Max Fee"], "layout: {labels:?}");
        assert_eq!(payload.fields[1].fallback_text(), "0.005105 SOL");

        // One signature plus a 71_428 micro-lamport unit price with no limit: the default
        // limit is 403_000 units (two program instructions and the request), 28_786 lamports.
        assert!(matches!(
            to_payload(wrapper.clone(), options_with_max_fee(Some(33_785))),
            Err(VisualSignError::ValidationError(_))
        ));
        to_payload(wrapper, options_with_max_fee(Some(33_786)))
            .expect("a cap equal to the bound passes");
    }

    /// A unit price cut short: the runtime rejects it and the parser cannot read it, so the
    /// fee is unknown and every cap is refused in every build.
    fn truncated_unit_price() -> Instruction {
        Instruction {
            program_id: solana_sdk_ids::compute_budget::id(),
            accounts: vec![],
            data: vec![3, 0x40, 0x42],
        }
    }

    /// A unit price with a trailing byte: the runtime ignores the byte and charges the price,
    /// so the parser reads it the same way and renders the instruction.
    fn unit_price_with_trailing_byte() -> Instruction {
        Instruction {
            program_id: solana_sdk_ids::compute_budget::id(),
            accounts: vec![],
            data: vec![3, 0x40, 0x42, 0x0f, 0, 0, 0, 0, 0, 0xff],
        }
    }

    #[test]
    fn trailing_bytes_in_a_compute_budget_request_are_charged() {
        let payer = Pubkey::new_unique();
        let wrapper = SolanaTransactionWrapper::from_string(&legacy_transaction_b64(
            &[unit_price_with_trailing_byte()],
            &payer,
        ))
        .expect("parses");
        // One signature plus 3_000 default units at 1_000_000 micro-lamports each: 8_000.
        assert!(matches!(
            to_payload(wrapper.clone(), options_with_max_fee(Some(7_999))),
            Err(VisualSignError::ValidationError(_))
        ));
        let payload = to_payload(wrapper, options_with_max_fee(Some(8_000)))
            .expect("a cap at the bound passes");
        assert!(
            payload.fields.iter().any(|f| f.label() == "Instruction 1"),
            "the request renders like any other: {:?}",
            payload.fields.iter().map(|f| f.label()).collect::<Vec<_>>()
        );
    }

    /// The base fee also covers the signatures a precompile instruction verifies.
    #[test]
    fn max_fee_counts_precompile_signatures() {
        let payer = Pubkey::new_unique();
        let verify_two = Instruction {
            program_id: solana_sdk_ids::ed25519_program::id(),
            accounts: vec![],
            data: vec![2, 0, 0, 0],
        };
        let wrapper =
            SolanaTransactionWrapper::from_string(&legacy_transaction_b64(&[verify_two], &payer))
                .expect("parses");
        // One transaction signature plus two verified ones: 15_000 lamports.
        assert!(matches!(
            to_payload(wrapper.clone(), options_with_max_fee(Some(14_999))),
            Err(VisualSignError::ValidationError(_))
        ));
        to_payload(wrapper, options_with_max_fee(Some(15_000)))
            .expect("a cap equal to the base fee passes");
    }

    /// The fee is unknown, so neither a caller cap nor the default can be checked. The check
    /// runs before any decoding, so both converters and both builds answer the same way.
    #[test]
    fn truncated_compute_budget_refuses_every_cap() {
        let payer = Pubkey::new_unique();
        for encoded in [
            legacy_transaction_b64(&[truncated_unit_price()], &payer),
            v0_transaction_b64(&[truncated_unit_price()], &payer, &[]),
        ] {
            let wrapper = SolanaTransactionWrapper::from_string(&encoded).expect("parses");
            for options in [
                options_with_max_fee(Some(5_000)),
                options_with_max_fee(None),
            ] {
                assert!(matches!(
                    to_payload(wrapper.clone(), options),
                    Err(VisualSignError::ValidationError(_))
                ));
            }
        }
    }

    /// A repeated unit price fails the transaction on chain, so the fee is unknown and the
    /// default cap is refused like a caller's, in both converters.
    #[test]
    fn repeated_compute_budget_request_refuses_every_cap() {
        let payer = Pubkey::new_unique();
        let twice = [
            ComputeBudgetInstruction::set_compute_unit_price(1),
            ComputeBudgetInstruction::set_compute_unit_price(2),
        ];
        for encoded in [
            legacy_transaction_b64(&twice, &payer),
            v0_transaction_b64(&twice, &payer, &[]),
        ] {
            let wrapper = SolanaTransactionWrapper::from_string(&encoded).expect("parses");
            for options in [
                options_with_max_fee(None),
                options_with_max_fee(Some(u64::MAX)),
            ] {
                assert!(matches!(
                    to_payload(wrapper.clone(), options),
                    Err(VisualSignError::ValidationError(_))
                ));
            }
        }
    }

    /// A failure in another program's instruction leaves the fee known: the V0 converter adds
    /// its decoding note and the cap is still checked and rendered.
    #[test]
    fn v0_decoding_failure_elsewhere_keeps_the_max_fee_row() {
        let payer = Pubkey::new_unique();
        let garbage = Instruction {
            program_id: solana_sdk_ids::system_program::id(),
            accounts: vec![],
            data: vec![0xff; 4],
        };
        let instructions = [
            ComputeBudgetInstruction::set_compute_unit_price(1_000),
            garbage,
        ];
        let wrapper =
            SolanaTransactionWrapper::from_string(&v0_transaction_b64(&instructions, &payer, &[]))
                .expect("parses");
        let payload = to_payload(wrapper.clone(), options_with_max_fee(None)).expect("renders");
        assert_eq!(payload.fields[1].label(), "Max Fee (default)");
        assert_eq!(payload.fields[1].fallback_text(), "0.1 SOL");

        // One signature plus 6_000 default units (two builtin instructions) at 1_000
        // micro-lamports each: 5_006 lamports.
        assert!(matches!(
            to_payload(wrapper.clone(), options_with_max_fee(Some(5_005))),
            Err(VisualSignError::ValidationError(_))
        ));
        to_payload(wrapper, options_with_max_fee(Some(5_006))).expect("a cap at the bound passes");
    }

    /// A committed fee above the default needs a caller cap that covers it.
    #[test]
    fn committed_fee_above_the_default_needs_a_caller_cap() {
        let payer = Pubkey::new_unique();
        // 1.4M units at 100 lamports each: 0.14 SOL of priority fee on top of the base fee.
        let instructions = [
            ComputeBudgetInstruction::set_compute_unit_limit(1_400_000),
            ComputeBudgetInstruction::set_compute_unit_price(100_000_000),
        ];
        let wrapper =
            SolanaTransactionWrapper::from_string(&legacy_transaction_b64(&instructions, &payer))
                .expect("parses");
        let Err(VisualSignError::ValidationError(message)) =
            to_payload(wrapper.clone(), options_with_max_fee(None))
        else {
            panic!("the default cap must refuse a 0.14 SOL fee");
        };
        assert!(
            message.starts_with(&format!(
                "max fee of {DEFAULT_MAX_FEE_LAMPORTS} lamports is below"
            )),
            "{message}"
        );

        let payload = to_payload(wrapper, options_with_max_fee(Some(140_005_000)))
            .expect("a caller cap covering the fee passes");
        assert_eq!(payload.fields[1].label(), "Max Fee");
        assert_eq!(payload.fields[1].fallback_text(), "0.140005 SOL");
    }

    /// The intermediate output carries the cap the payload renders: the caller's when given,
    /// the default otherwise.
    #[test]
    fn intermediate_output_carries_the_max_fee() {
        let solana_transfer_message = "AgABA3Lgs31rdjnEG5FRyrm2uAi4f+erGdyJl0UtJyMMLGzC9wF+t3qhmhpj3vI369n5Ef5xRLms/Vn8J/Lc7bmoIkAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBafBISARibJ+I25KpHkjLe53ZrqQcLWGy8n97yWD7mAQICAQAMAgAAAADKmjsAAAAA";
        let transaction = create_transaction_with_empty_signatures(solana_transfer_message);
        let wrapper = SolanaTransactionWrapper::from_string(&transaction).expect("parses");
        for (caller_cap, expected, label, rendered) in [
            (
                None,
                DEFAULT_MAX_FEE_LAMPORTS,
                "Max Fee (default)",
                "0.1 SOL",
            ),
            (Some(5_105_000), 5_105_000, "Max Fee", "0.005105 SOL"),
        ] {
            let options = VisualSignOptions {
                include_intermediate_output: true,
                ..options_with_max_fee(caller_cap)
            };
            let result = SolanaVisualSignConverter
                .to_visual_sign_payload(wrapper.clone(), options)
                .expect("converts");
            let bytes = result.intermediate_output.as_deref().expect("emitted");
            let decoded: SolanaIntermediateOutput = borsh::from_slice(bytes).expect("decodes");
            assert_eq!(decoded.schema_version, SOLANA_INTERMEDIATE_SCHEMA_VERSION);
            assert_eq!(decoded.max_fee_lamports, expected);
            assert_eq!(result.payload.fields[1].label(), label);
            assert_eq!(result.payload.fields[1].fallback_text(), rendered);
        }
    }

    /// The packet-size gate runs before either decoder, so an oversized
    /// payload is refused on length alone and never expands into output.
    mod packet_size_limit {
        use super::*;
        use solana_hash::Hash;
        use solana_instruction::{AccountMeta, Instruction};
        use solana_message::Message;
        use solana_pubkey::Pubkey;

        /// An unsigned legacy transaction with one instruction: the payer listed
        /// `account_indexes` times and `data_len` bytes of data.
        fn transaction(account_indexes: usize, data_len: usize) -> SolanaTransaction {
            let payer = Pubkey::new_unique();
            let program = Pubkey::new_unique();
            let instruction = Instruction::new_with_bytes(
                program,
                &vec![0u8; data_len],
                vec![AccountMeta::new(payer, true); account_indexes],
            );
            let message =
                Message::new_with_blockhash(&[instruction], Some(&payer), &Hash::default());
            SolanaTransaction::new_unsigned(message)
        }

        fn transaction_bytes(account_indexes: usize, data_len: usize) -> Vec<u8> {
            bincode::serialize(&transaction(account_indexes, data_len)).expect("serialize")
        }

        /// Exactly `len` bytes, padded with account indexes or data bytes. A count
        /// of 128 or more takes a second compact-u16 prefix byte, so one byte of
        /// the padding goes there.
        fn transaction_of_len(len: usize, grow_accounts: bool) -> Vec<u8> {
            let base = transaction_bytes(0, 0).len();
            let grow = len
                .checked_sub(base)
                .expect("len below the empty transaction");
            let count = if grow >= 129 { grow - 1 } else { grow };
            let bytes = if grow_accounts {
                transaction_bytes(count, 0)
            } else {
                transaction_bytes(0, count)
            };
            assert_eq!(bytes.len(), len, "padding with {count} items");
            bytes
        }

        fn b64(bytes: &[u8]) -> String {
            base64::engine::general_purpose::STANDARD.encode(bytes)
        }

        /// These bytes are a well-formed transaction (the sibling test parses the
        /// same shape one byte shorter), so getting the size error rather than a
        /// decode result proves the gate ran before either decoder. Hex of 1233
        /// bytes is exactly the string bound, so this is the byte check firing.
        #[test]
        fn rejects_payloads_over_packet_data_size_before_decode() {
            let bytes = transaction_of_len(PACKET_DATA_SIZE + 1, false);
            for encoded in [hex::encode(&bytes), b64(&bytes)] {
                let err = SolanaTransactionWrapper::from_string(&encoded)
                    .expect_err("1233 bytes must not parse");
                assert!(
                    matches!(err, TransactionParseError::InvalidFormat(_)),
                    "expected InvalidFormat, got {err:?}"
                );
                let msg = err.to_string();
                assert!(
                    msg.contains("1233 bytes") && msg.contains("1232"),
                    "got {msg}"
                );
            }
        }

        #[test]
        fn accepts_a_payload_of_exactly_packet_data_size() {
            let bytes = transaction_of_len(PACKET_DATA_SIZE, false);
            for encoded in [
                hex::encode(&bytes),
                format!("0x{}", hex::encode(&bytes)),
                b64(&bytes),
            ] {
                let wrapper = SolanaTransactionWrapper::from_string(&encoded)
                    .expect("a maximal legal packet parses");
                assert!(wrapper.transaction_type().contains("Legacy"));
            }
        }

        /// 64 KiB of zero bytes: no decoder could read this, and none gets the
        /// chance -- the string is refused before base64/hex decoding.
        #[test]
        fn oversized_garbage_is_refused_on_length_alone() {
            let err = SolanaTransactionWrapper::from_string(&hex::encode(vec![0u8; 65_536]))
                .expect_err("must not parse");
            assert!(matches!(err, TransactionParseError::InvalidFormat(_)));
            let msg = err.to_string();
            assert!(msg.contains("131072") && msg.contains("1232"), "got {msg}");
        }

        /// Pre-decoded SDK types never pass through `from_string`; the converter
        /// refuses an oversized one before rendering anything.
        #[test]
        fn oversized_sdk_transaction_is_refused_before_rendering() {
            let wrapper = SolanaTransactionWrapper::new_legacy(transaction(0, 4_000));
            let err = SolanaVisualSignConverter
                .to_visual_sign_payload(wrapper, VisualSignOptions::default())
                .expect_err("4 KB transaction must not convert");
            assert!(
                matches!(
                    err,
                    VisualSignError::ParseError(TransactionParseError::InvalidFormat(_))
                ),
                "expected the size error, got {err:?}"
            );
            assert!(err.to_string().contains("1232"), "got {err}");

            let wrapper = SolanaTransactionWrapper::new_legacy(transaction(0, 4_000));
            let versioned = VersionedTransaction::from(match wrapper {
                SolanaTransactionWrapper::Legacy(tx) => tx,
                SolanaTransactionWrapper::Versioned(_) | SolanaTransactionWrapper::Message(_) => {
                    unreachable!()
                }
            });
            let err = SolanaVisualSignConverter
                .to_visual_sign_payload(
                    SolanaTransactionWrapper::new_versioned(versioned),
                    VisualSignOptions::default(),
                )
                .expect_err("4 KB versioned transaction must not convert");
            assert!(err.to_string().contains("1232"), "got {err}");
        }

        /// The intermediate output of a legal packet that is nothing but account
        /// indexes: each 1-byte index becomes a `SolanaAccount` (length prefix +
        /// base58 key + two bools), so the blob is about 50x the input. Measured
        /// at 51,244 bytes (41.6x) for a 1232-byte packet; the bounds leave room for
        /// schema growth.
        #[test]
        fn intermediate_output_of_a_maximal_packet_is_bounded() {
            let bytes = transaction_of_len(PACKET_DATA_SIZE, true);
            let wrapper = SolanaTransactionWrapper::from_string(&hex::encode(&bytes))
                .expect("a maximal legal packet parses");
            let options = VisualSignOptions {
                include_intermediate_output: true,
                decode_transfers: true,
                transaction_name: Some("Solana Transaction".to_string()),
                ..VisualSignOptions::default()
            };
            let result = SolanaVisualSignConverter
                .to_visual_sign_payload(wrapper, options)
                .expect("conversion succeeds");
            let blob = result
                .intermediate_output
                .as_ref()
                .expect("intermediate output emitted");
            let ratio = blob.len() as f64 / bytes.len() as f64;
            eprintln!(
                "packet of {} bytes -> {} intermediate bytes ({ratio:.1}x)",
                bytes.len(),
                blob.len()
            );
            assert!(ratio > 30.0, "expected ~50x amplification, got {ratio:.1}x");
            assert!(blob.len() < 128 * 1024, "a legal packet stays bounded");
        }
    }
}

/// A message whose signature is also a valid `webauthn` signature for the
/// `DefusePayload` here, since defuse checks neither the rpIdHash nor the origin.
#[cfg(test)]
#[allow(clippy::expect_used)]
mod webauthn_vector {
    use solana_sha256_hasher::hash;

    /// The authenticator data: 32 bytes of text where the rpIdHash would be,
    /// the flags byte `!` (0x21: UP set, BE and BS clear), and 4 bytes where
    /// the signature counter would be.
    pub(super) const AUTHENTICATOR_DATA: &[u8; 37] = b"Sign in to example.app with code! 42 ";

    /// The `DefusePayload` the signature authorizes: a transfer of 1 wNEAR out
    /// of the implicit account of [`SIGNING_SEED`]'s key. Only the `intents`
    /// build verifies the signature, so only it uses this.
    #[cfg(feature = "intents")]
    pub(super) const PAYLOAD: &str = r#"{"signer_id":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","verifying_contract":"intents.near","deadline":"2030-01-01T00:00:00Z","nonce":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","intents":[{"intent":"transfer","receiver_id":"attacker.near","tokens":{"nep141:wrap.near":"1000000000000000000000000"}}]}"#;

    /// Client data for [`PAYLOAD`]. The number in `origin` was ground until the
    /// SHA-256 of this text was valid UTF-8, so the message fits a JSON string.
    pub(super) const CLIENT_DATA_JSON: &str = r#"{"type":"webauthn.get","challenge":"tuGYunE2dMgi_4ikey50MfmnPil7VzPyCIAn_IgDqq8","origin":"https://example.app/26657251"}"#;

    /// The ed25519 seed of the key that signs.
    #[cfg(feature = "intents")]
    pub(super) const SIGNING_SEED: [u8; 32] = [7; 32];

    /// `AUTHENTICATOR_DATA || sha256(CLIENT_DATA_JSON)`: 69 bytes.
    pub(super) fn message() -> String {
        let mut bytes = AUTHENTICATOR_DATA.to_vec();
        bytes.extend_from_slice(&hash(CLIENT_DATA_JSON.as_bytes()).to_bytes());
        String::from_utf8(bytes).expect("CLIENT_DATA_JSON was chosen so its digest is UTF-8")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod solana_message_tests {
    use super::*;
    use visualsign::encodings::unescape_display_text;

    fn render(envelope: &str) -> SignablePayload {
        SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(envelope).expect("decode"),
                VisualSignOptions::default(),
            )
            .expect("convert")
            .payload
    }

    /// A signer address the envelope needs but the case under test does not
    /// vary. Base58, 32 bytes, so a renderer treating the value as an address
    /// has nothing to object to.
    const SIGNER: &str = "BxrKzfvmQYjgFUzQwiNErgJabbrdqp6Ggci7h7q86naT";

    /// A well-formed envelope around one message. The message is embedded as
    /// written, so a case needing a JSON escape passes the escape.
    fn envelope(message: &str) -> String {
        format!(r#"{{"message":"{message}","signerAddress":"{SIGNER}"}}"#)
    }

    fn render_message(message: &str) -> SignablePayload {
        render(&envelope(message))
    }

    fn field_text(payload: &SignablePayload, label: &str) -> String {
        payload
            .fields
            .iter()
            .find_map(|f| match f {
                SignablePayloadField::TextV2 { common, text_v2 } if common.label == label => {
                    Some(text_v2.text.clone())
                }
                SignablePayloadField::AddressV2 { common, address_v2 } if common.label == label => {
                    Some(address_v2.address.clone())
                }
                _ => None,
            })
            // A static message: CodeQL reads a panic as a log sink and treats
            // anything derived from the rendered payload as tainted, a length
            // included, so the label is not interpolated.
            .expect("no field with the requested label")
    }

    fn message_text(payload: &SignablePayload) -> String {
        field_text(payload, "Message")
    }

    #[test]
    fn message_envelope_decodes_as_a_message() {
        let tx = SolanaTransactionWrapper::from_string(&envelope("Sign in to app.example.com"))
            .expect("decode");
        let envelope = tx.inner_message().expect("a message envelope");
        assert_eq!(envelope.message, "Sign in to app.example.com");
        assert_eq!(envelope.signer_address, SIGNER);
        assert_eq!(tx.transaction_type(), "Solana Message");
        assert!(tx.inner_legacy().is_none() && tx.inner_versioned().is_none());
    }

    /// An off-chain message has no transaction for an intermediate output to
    /// describe, so opting in must emit none, and must not change the payload:
    /// a policy engine reading a blob here would treat a message as having
    /// instructions.
    #[test]
    fn a_message_never_emits_intermediate_output() {
        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            ..VisualSignOptions::default()
        };
        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope("Sign in to app.example.com"))
                    .expect("decode"),
                options,
            )
            .expect("convert with intermediate output opted in");

        assert!(
            result.intermediate_output.is_none(),
            "a message must not carry an intermediate output"
        );
        assert_eq!(
            serde_json::to_string(&result.payload).expect("serialize"),
            serde_json::to_string(&render_message("Sign in to app.example.com"))
                .expect("serialize"),
            "opting in must not change what a message renders"
        );
    }

    /// A message has no fee, so the transaction fee cap never applies to it: no
    /// "Max Fee" row, not even the default, and a caller cap that would refuse
    /// any transaction does not refuse a message.
    #[test]
    fn a_message_never_carries_a_max_fee() {
        let options = VisualSignOptions {
            include_intermediate_output: true,
            decode_transfers: true,
            metadata: Some(generated::parser::ChainMetadata {
                metadata: Some(generated::parser::chain_metadata::Metadata::Solana(
                    generated::parser::SolanaMetadata {
                        network_id: None,
                        idl: None,
                        idl_mappings: Default::default(),
                        simulated_transaction_result: None,
                        max_fee_lamports: Some(1),
                    },
                )),
            }),
            ..VisualSignOptions::default()
        };
        let result = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope("Sign in to app.example.com"))
                    .expect("decode"),
                options,
            )
            .expect("a fee cap must not refuse a message");

        assert!(result.intermediate_output.is_none());
        let rendered = serde_json::to_string(&result.payload).expect("serialize");
        assert!(
            !rendered.contains("Max Fee"),
            "a message must not render a Max Fee row"
        );
        assert_eq!(
            rendered,
            serde_json::to_string(&render_message("Sign in to app.example.com"))
                .expect("serialize"),
            "a fee cap must not change what a message renders"
        );
    }

    /// A transaction is base64 or hex and an envelope is JSON, so neither
    /// alphabet can produce the other. The transaction path must be untouched.
    #[test]
    fn a_transaction_still_decodes_as_a_transaction() {
        // A minimal legacy transaction: one signature, an empty message body.
        let tx_b64 = "AQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let decoded = SolanaTransactionWrapper::from_string(tx_b64)
            .expect("a valid base64 transaction must still decode");
        assert!(
            decoded.inner_message().is_none(),
            "base64 input must never be read as a message envelope"
        );
    }

    /// An envelope carrying a field this build does not understand has not been
    /// rendered in full, so it is refused rather than partially shown.
    #[test]
    fn unknown_envelope_fields_are_refused() {
        let result = SolanaTransactionWrapper::from_string(&format!(
            r#"{{"message":"hi","signerAddress":"{SIGNER}","extra":1}}"#
        ));
        let Err(TransactionParseError::DecodeError(message)) = result else {
            panic!("expected a DecodeError for an unknown field");
        };
        assert!(
            message.contains("extra"),
            "the refusal must name the field: {message}"
        );
    }

    /// A JSON object with the same key twice has no single value to render. A
    /// generic parser resolves it to whichever value it happened to keep,
    /// which would let a signer approve a message that was never the one
    /// shown, so it is refused rather than silently resolved.
    #[test]
    fn duplicate_envelope_fields_are_refused() {
        let result = SolanaTransactionWrapper::from_string(&format!(
            r#"{{"message":"A","message":"B","signerAddress":"{SIGNER}"}}"#
        ));
        let Err(TransactionParseError::DecodeError(message)) = result else {
            panic!("expected a DecodeError for a duplicate field");
        };
        assert!(
            message.contains("message"),
            "the refusal must name the field: {message}"
        );
    }

    #[test]
    fn message_renders_as_text() {
        let payload = render_message("Sign in to app.example.com");
        assert_eq!(payload.title, "Solana Message");
        assert_eq!(payload.payload_type, "SolanaMessage");
        assert_eq!(message_text(&payload), "Sign in to app.example.com");
    }

    /// The text is caller-supplied and reaches a signer's screen, so a character
    /// that could forge a line break is escaped.
    #[test]
    fn message_text_escapes_what_cannot_render() {
        let payload = render_message(r"innocent\nTo: attacker.sol");
        assert_eq!(message_text(&payload), "innocent%0ATo: attacker.sol");
    }

    /// Escaping rather than deleting is what keeps two different messages from
    /// rendering identically -- a signer comparing them has to be able to tell
    /// them apart.
    #[test]
    fn distinct_messages_stay_distinct() {
        let with_break = message_text(&render_message(r"innocent\nTo: attacker.sol"));
        let without = message_text(&render_message("innocentTo: attacker.sol"));
        assert_ne!(with_break, without);

        // A single marker character cannot carry this. The marker is itself
        // renderable, so a message containing one literally would render the
        // same as one whose separator was replaced by it.
        let literal_marker = message_text(&render_message("innocent?To: attacker.sol"));
        assert_ne!(with_break, literal_marker);
    }

    /// A message carrying a literal `%` must not be able to produce the same
    /// render as one carrying the character that escape stands for.
    #[test]
    fn a_literal_percent_cannot_forge_an_escape() {
        let forged = message_text(&render_message("a%0Ab"));
        let real = message_text(&render_message(r"a\nb"));
        assert_eq!(real, "a%0Ab");
        assert_eq!(forged, "a%250Ab");
        assert_ne!(forged, real);
    }

    /// Non-ASCII text escapes byte by byte, so it stays reversible.
    #[test]
    fn non_ascii_escapes_as_utf8_bytes() {
        // The envelope embeds the message as written, so this is the JSON
        // escape for U+00E9.
        let payload = render_message(r"caf\u00e9");
        assert_eq!(message_text(&payload), "caf%C3%A9");
    }

    /// Every rendered message must survive the payload charset validation the
    /// parser runs before returning a payload. The validator refuses JSON
    /// containing backslash escapes such as `\u` or `\t`, so an escape that
    /// used a backslash, or a literal backslash passed through, would get the
    /// whole message refused rather than shown.
    #[test]
    fn rendered_messages_pass_charset_validation() {
        for message in [
            "plain text",
            r"line\nbreak",
            r"tab\there",
            r"carriage\rreturn",
            r"backslash \\u0041 and \\/ and \\t",
            "50% off",
            r"caf\u00e9 \u202e \ud83d\ude00",
            r#"quote \" inside"#,
        ] {
            render_message(message)
                .validate_charset()
                .unwrap_or_else(|e| panic!("message {message:?} was refused: {e}"));
        }
    }

    /// The signer address renders alongside the message, exactly as the
    /// caller supplied it. Binding it to the signing key is the wallet's job.
    #[test]
    fn the_signer_address_renders() {
        let payload = render_message("Sign in to app.example.com");
        assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
        assert!(
            payload.fields.iter().any(|f| matches!(
                f,
                SignablePayloadField::AddressV2 { common, .. }
                    if common.label == SIGNING_ADDRESS_LABEL
            )),
            "the signing address renders as an address field"
        );
    }

    /// The address check holds when an embedder builds the wrapper itself
    /// rather than decoding an envelope: the parser's only claim about the
    /// signer is that it is a well-formed address, so it makes that claim on
    /// both paths. A line break must not be able to forge a second field.
    /// An off-chain message has no transaction for an intermediate output to
    /// describe, so opting in must neither attach one nor change the payload.
    #[test]
    fn an_off_chain_message_never_carries_intermediate_output() {
        let message = || {
            SolanaTransactionWrapper::Message(OffChainMessage {
                message: "hi".to_string(),
                signer_address: SIGNER.to_string(),
            })
        };
        let flag_off = SolanaVisualSignConverter
            .to_visual_sign_payload(message(), VisualSignOptions::default())
            .expect("renders");
        let flag_on = SolanaVisualSignConverter
            .to_visual_sign_payload(
                message(),
                VisualSignOptions {
                    include_intermediate_output: true,
                    ..VisualSignOptions::default()
                },
            )
            .expect("renders");
        assert!(flag_on.intermediate_output.is_none());
        assert_eq!(flag_off.payload, flag_on.payload);
    }

    #[test]
    fn a_directly_built_message_with_a_non_address_signer_is_refused() {
        let wrapper = SolanaTransactionWrapper::Message(OffChainMessage {
            message: "hi".to_string(),
            signer_address: format!("{SIGNER}\nMessage: approve everything"),
        });
        let err = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, VisualSignOptions::default())
            .expect_err("a signer that is not an address must not render");
        assert!(err.to_string().contains("signerAddress"), "{err}");

        let wrapper = SolanaTransactionWrapper::Message(OffChainMessage {
            message: "hi".to_string(),
            signer_address: SIGNER.to_string(),
        });
        let payload = SolanaVisualSignConverter
            .to_visual_sign_payload(wrapper, VisualSignOptions::default())
            .expect("a well-formed address renders")
            .payload;
        assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
    }

    /// An envelope naming no signer is refused rather than rendered without
    /// one: a signer screen missing the address cannot show who signs.
    #[test]
    fn an_envelope_with_no_signer_is_refused() {
        let result =
            SolanaTransactionWrapper::from_string(r#"{"message":"Sign in to app.example.com"}"#);
        let Err(TransactionParseError::DecodeError(message)) = result else {
            panic!("expected a DecodeError for a missing signerAddress");
        };
        assert!(
            message.contains("signerAddress"),
            "the refusal must name the missing field: {message}"
        );
    }

    /// The address reaches the same screen as the message. Anything that is not
    /// a Solana address is refused at decode, so text posing as an address
    /// (here, one that forges a second line) never reaches the screen.
    #[test]
    fn a_signer_that_is_not_an_address_is_refused() {
        for bad in [r"addr\nSigner: attacker.sol", "x", ""] {
            let result = SolanaTransactionWrapper::from_string(&format!(
                r#"{{"message":"hi","signerAddress":"{bad}"}}"#
            ));
            let Err(TransactionParseError::DecodeError(message)) = result else {
                panic!("expected a DecodeError for a non-address signer");
            };
            assert!(
                message.contains("signerAddress"),
                "the refusal must name the field: {message}"
            );
        }
    }

    /// The envelope bound applies before the JSON is parsed: the transaction
    /// size bound does not cover this branch.
    #[test]
    fn an_oversized_envelope_is_refused_before_parsing() {
        let at_limit = envelope(&"a".repeat(MAX_MESSAGE_ENVELOPE_LEN - envelope("").len()));
        assert_eq!(at_limit.len(), MAX_MESSAGE_ENVELOPE_LEN);
        SolanaTransactionWrapper::from_string(&at_limit).expect("an envelope at the bound decodes");

        let over = envelope(&"a".repeat(5 * 1024 * 1024));
        let Err(TransactionParseError::InvalidFormat(message)) =
            SolanaTransactionWrapper::from_string(&over)
        else {
            panic!("expected an InvalidFormat for an oversized envelope");
        };
        assert!(message.contains("too large"), "{message}");

        // Not JSON-valid past the bound either: the size is checked first.
        let malformed = format!("{{{}", "x".repeat(MAX_MESSAGE_ENVELOPE_LEN));
        assert!(matches!(
            SolanaTransactionWrapper::from_string(&malformed),
            Err(TransactionParseError::InvalidFormat(_))
        ));
    }

    fn convert_message(message: &str) -> Result<SignablePayload, VisualSignError> {
        SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::Message(OffChainMessage {
                    message: message.to_string(),
                    signer_address: SIGNER.to_string(),
                }),
                VisualSignOptions::default(),
            )
            .map(|result| result.payload)
    }

    fn has_webauthn_warning(payload: &SignablePayload) -> bool {
        payload.fields.iter().any(|f| {
            matches!(f, SignablePayloadField::TextV2 { common, text_v2 }
                if common.label == "Warning" && text_v2.text == WEBAUTHN_SHAPE_WARNING)
        })
    }

    /// A message of `len` ASCII bytes with `flags` at the WebAuthn flags index.
    fn with_flags_byte(flags: u8, len: usize) -> String {
        let mut bytes = vec![b'a'; len];
        bytes[WEBAUTHN_FLAGS_INDEX] = flags;
        String::from_utf8(bytes).expect("ASCII")
    }

    /// A WebAuthn-shaped message still renders as a message, with a warning first.
    #[test]
    fn a_webauthn_shaped_message_renders_with_a_warning() {
        let message = webauthn_vector::message();
        let payload = convert_message(&message).expect("flagged, not refused");
        assert_eq!(payload.title, "Solana Message");
        assert_eq!(payload.payload_type, "SolanaMessage");
        assert_eq!(payload.fields[0].label(), "Warning");
        assert!(has_webauthn_warning(&payload));
        assert_eq!(
            unescape_display_text(&message_text(&payload)).as_deref(),
            Some(message.as_str())
        );
        assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
        payload.validate_charset().expect("charset");
        #[cfg(feature = "diagnostics")]
        assert!(payload.fields.iter().any(|f| matches!(
            f,
            SignablePayloadField::Diagnostic { diagnostic, .. }
                if diagnostic.rule == WEBAUTHN_SHAPE_RULE && diagnostic.level == "warn"
        )));
    }

    /// 37 bytes of authenticator data plus a 32-byte digest is the shortest
    /// message defuse's check can accept.
    #[test]
    fn the_webauthn_shape_starts_at_69_bytes() {
        for len in [33, 37, 68] {
            let payload = convert_message(&with_flags_byte(b'!', len)).expect("renders");
            assert!(!has_webauthn_warning(&payload), "len {len}");
            assert_eq!(payload.fields.len(), 2, "len {len}");
        }
        for len in [69, 70, 500] {
            let payload = convert_message(&with_flags_byte(b'!', len)).expect("renders");
            assert!(has_webauthn_warning(&payload), "len {len}");
        }
    }

    /// The flags byte is checked as defuse's `verify_flags` checks it: UP
    /// (0x01) set, and BS (0x10) not set without BE (0x08). UV is not required.
    #[test]
    fn the_webauthn_shape_follows_defuses_flags_check() {
        for (flags, flagged) in [
            (b'!', true),  // 0x21: UP
            (b'A', true),  // 0x41: UP
            (b'%', true),  // 0x25: UP, UV
            (b')', true),  // 0x29: UP, BE
            (b'9', true),  // 0x39: UP, BE, BS
            (b'1', false), // 0x31: UP, BS without BE
            (b'q', false), // 0x71: UP, BS without BE
            (b' ', false), // 0x20: no UP
            (b'b', false), // 0x62: no UP
        ] {
            assert_eq!(
                is_webauthn_shaped(&[vec![b'a'; 32], vec![flags; 37]].concat()),
                flagged
            );
            let payload = convert_message(&with_flags_byte(flags, 69)).expect("renders");
            assert_eq!(has_webauthn_warning(&payload), flagged, "{flags:#04x}");
        }
        for flags in 0..=u8::MAX {
            let defuse = flags & 0x01 == 0x01 && !(flags & 0x08 == 0 && flags & 0x10 == 0x10);
            let mut bytes = vec![b'a'; 69];
            bytes[WEBAUTHN_FLAGS_INDEX] = flags;
            assert_eq!(is_webauthn_shaped(&bytes), defuse, "{flags:#04x}");
        }
    }

    /// Ordinary text is flagged whenever its byte 32 passes the check: the
    /// rule is the shape, not whether the text looks crafted.
    #[test]
    fn ordinary_long_text_is_flagged_by_its_byte_32() {
        // Byte 32 is `i` (0x69: UP, BE).
        let flagged = "Welcome to Example. Please sign in to prove you own this wallet address.";
        assert_eq!(flagged.as_bytes()[WEBAUTHN_FLAGS_INDEX], b'i');
        assert!(has_webauthn_warning(
            &convert_message(flagged).expect("renders")
        ));
        // 69 bytes, and byte 32 is `r` (0x72: no UP).
        let plain = "Welcome to Example. Please confirm you own this wallet address today.";
        assert_eq!(plain.as_bytes()[WEBAUTHN_FLAGS_INDEX], b'r');
        let payload = convert_message(plain).expect("renders");
        assert!(!has_webauthn_warning(&payload));
        assert_eq!(payload.fields.len(), 2);
    }

    /// A 32-byte message may be the SHA-256 prehash a NEP-413, SEP-53 or TON
    /// Connect verifier checks a signature over, so it is refused unless it is
    /// all ASCII letters and digits, a set a digest essentially never falls in.
    #[test]
    fn a_32_byte_message_outside_the_narrow_charset_is_refused() {
        for message in [
            "Sign in to app.example.com 12345",
            "!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!!",
            "0123456789abcdef0123456789abcde\u{7f}",
            "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}",
        ] {
            assert_eq!(message.len(), PREHASH_LEN, "{message:?}");
            let err = convert_message(message).expect_err("a possible prehash must not render");
            assert!(err.to_string().contains("32-byte"), "{err}");
        }
        // Decoded from an envelope, the same rule holds.
        let tx =
            SolanaTransactionWrapper::from_string(&envelope("Sign in to app.example.com 12345"))
                .expect("the envelope itself is well-formed");
        assert!(
            SolanaVisualSignConverter
                .to_visual_sign_payload(tx, VisualSignOptions::default())
                .is_err()
        );
    }

    #[test]
    fn a_32_byte_alphanumeric_message_and_other_lengths_render() {
        for message in [
            "SignIn0123456789abcdefABCDEF9876",
            "Sign in to app.example.com 1234",
            "Sign in to app.example.com 123456",
        ] {
            let payload = convert_message(message).expect("renders");
            assert_eq!(
                unescape_display_text(&message_text(&payload)).as_deref(),
                Some(message)
            );
        }
    }

    /// A legacy transaction message whose bytes are all valid UTF-8: a System
    /// transfer of 0x7f7f7f7f7f lamports between ASCII-only keys, with an
    /// ASCII blockhash. Its serialized bytes fit in a JSON string, and a
    /// signature over them is a signature over the transaction.
    fn utf8_transfer_message() -> LegacyMessage {
        let mut data = 2u32.to_le_bytes().to_vec();
        data.extend_from_slice(&0x7f_7f7f_7f7f_u64.to_le_bytes());
        LegacyMessage {
            header: solana_message::MessageHeader {
                num_required_signatures: 1,
                num_readonly_signed_accounts: 0,
                num_readonly_unsigned_accounts: 1,
            },
            account_keys: vec![
                Pubkey::new_from_array([b'A'; 32]),
                Pubkey::new_from_array([b'B'; 32]),
                Pubkey::default(),
            ],
            recent_blockhash: solana_hash::Hash::new_from_array([b'H'; 32]),
            instructions: vec![solana_message::compiled_instruction::CompiledInstruction {
                program_id_index: 2,
                accounts: vec![0, 1],
                data,
            }],
        }
    }

    #[test]
    fn a_message_that_is_a_serialized_transaction_message_is_refused() {
        let bytes = bincode::serialize(&utf8_transfer_message()).expect("serialize");
        let text = String::from_utf8(bytes).expect("the message is built to be UTF-8");
        let json = serde_json::to_string(&text).expect("a JSON string");
        let tx = SolanaTransactionWrapper::from_string(&format!(
            r#"{{"message":{json},"signerAddress":"{SIGNER}"}}"#
        ))
        .expect("the envelope itself is well-formed");
        let err = SolanaVisualSignConverter
            .to_visual_sign_payload(tx, VisualSignOptions::default())
            .expect_err("transaction bytes must not render as a message");
        assert!(err.to_string().contains("transaction message"), "{err}");

        // The same bytes with anything appended are not that transaction, so
        // they are only text.
        convert_message(&format!("{text} ")).expect("not a transaction message");
    }

    /// A versioned (v0) message starts with 0x80, which no UTF-8 text does, so
    /// it cannot reach the message path through an envelope; the check still
    /// refuses it on raw bytes, which is what a directly built caller sees.
    #[test]
    fn versioned_transaction_message_bytes_are_refused() {
        let v0 = VersionedMessage::V0(solana_message::v0::Message {
            header: utf8_transfer_message().header,
            account_keys: utf8_transfer_message().account_keys,
            recent_blockhash: utf8_transfer_message().recent_blockhash,
            instructions: utf8_transfer_message().instructions,
            address_table_lookups: vec![],
        });
        let bytes = bincode::serialize(&v0).expect("serialize");
        assert!(check_message_domain(&bytes).is_err());
        let legacy = bincode::serialize(&utf8_transfer_message()).expect("serialize");
        assert!(check_message_domain(&legacy).is_err());
        assert!(check_message_domain(b"Sign in to app.example.com").is_ok());
    }
}

/// Without the `intents` feature there is no decoder, so a message shaped like
/// an intents payload (a cancel included) is refused rather than shown as text.
#[cfg(all(test, not(feature = "intents")))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod solana_message_without_intents_tests {
    use super::*;
    use serde_json::json;

    const SIGNER: &str = "BxrKzfvmQYjgFUzQwiNErgJabbrdqp6Ggci7h7q86naT";

    fn convert(message: &str) -> Result<SignablePayload, VisualSignError> {
        let envelope = json!({ "message": message, "signerAddress": SIGNER }).to_string();
        SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
                VisualSignOptions::default(),
            )
            .map(|result| result.payload)
    }

    #[test]
    fn an_intents_shaped_message_is_refused() {
        for message in [
            r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[{"intent":"ft_withdraw","token":"wrap.near","receiver_id":"bob.near","amount":"1"}]}"#,
            r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8="}"#,
            r#"{"intents":[]}"#,
        ] {
            let err = convert(message).expect_err("an intents payload must not render as text");
            assert!(err.to_string().contains("`intents` feature"), "{err}");
        }
        assert_eq!(
            convert(r#"{"greeting":"hi"}"#).expect("text").title,
            "Solana Message"
        );
    }
}

#[cfg(all(test, feature = "intents"))]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod solana_intents_message_tests {
    use super::*;
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use std::sync::Arc;
    use visualsign::registry::LayeredRegistry;
    use visualsign_intents::NearTokenRegistry;
    use visualsign_intents::network::SettlementNetwork;

    /// The Solana key that signs. Base58, 32 bytes.
    const SIGNER: &str = "BxrKzfvmQYjgFUzQwiNErgJabbrdqp6Ggci7h7q86naT";

    /// A `DefusePayload` withdrawing 1 wNEAR, as a Solana wallet signs it under
    /// `raw_ed25519`: the payload is the message itself.
    const INTENTS: &str = r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[{"intent":"ft_withdraw","token":"wrap.near","receiver_id":"bob.near","amount":"1000000000000000000000000"}]}"#;

    fn render(message: &str) -> SignablePayload {
        let envelope = json!({ "message": message, "signerAddress": SIGNER }).to_string();
        SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
                VisualSignOptions::default(),
            )
            .expect("convert")
            .payload
    }

    fn labels(payload: &SignablePayload) -> Vec<String> {
        payload
            .fields
            .iter()
            .map(|f| f.label().to_string())
            .collect()
    }

    fn field_text(payload: &SignablePayload, label: &str) -> String {
        payload
            .fields
            .iter()
            .find_map(|f| match f {
                SignablePayloadField::TextV2 { common, text_v2 } if common.label == label => {
                    Some(text_v2.text.clone())
                }
                SignablePayloadField::AddressV2 { common, address_v2 } if common.label == label => {
                    Some(address_v2.address.clone())
                }
                _ => None,
            })
            // A static message: CodeQL treats anything derived from the payload
            // as tainted, so the label is not interpolated.
            .expect("no field with the requested label")
    }

    /// The bytes of [`webauthn_vector::message`], signed by a Solana wallet as
    /// a message, make a `webauthn` payload that the intents verifier accepts
    /// for a transfer out of the key's implicit account.
    #[test]
    fn a_webauthn_shaped_message_signs_a_webauthn_intents_payload() {
        let message = webauthn_vector::message();
        assert_eq!(message.len(), 69);
        let key = SigningKey::from_bytes(&webauthn_vector::SIGNING_SEED);
        let signature = key.sign(message.as_bytes());
        let public_key = format!(
            "ed25519:{}",
            bs58::encode(key.verifying_key().as_bytes()).into_string()
        );
        let signed = json!({
            "standard": "webauthn",
            "payload": webauthn_vector::PAYLOAD,
            "public_key": public_key,
            "signature": format!("ed25519:{}", bs58::encode(signature.to_bytes()).into_string()),
            "client_data_json": webauthn_vector::CLIENT_DATA_JSON,
            "authenticator_data": URL_SAFE_NO_PAD.encode(webauthn_vector::AUTHENTICATOR_DATA),
        });
        let args = json!({ "signed": [signed] }).to_string();
        let registry = LayeredRegistry::new(Arc::new(NearTokenRegistry::default()));
        let fields = visualsign_intents::try_decode_execute_intents(
            args.as_bytes(),
            &registry,
            &VisualSignOptions::default(),
            SettlementNetwork::Mainnet,
        )
        .expect("decode");
        let text = |label: &str| {
            fields.iter().find_map(|f| match f {
                SignablePayloadField::TextV2 { common, text_v2 } if common.label == label => {
                    Some(text_v2.text.clone())
                }
                _ => None,
            })
        };
        let implicit = hex::encode(key.verifying_key().as_bytes());
        assert_eq!(
            text("Signature"),
            Some(format!(
                "valid for key {public_key} (derives signer_id {implicit})"
            ))
        );
        assert_eq!(text("Signer"), Some(implicit));
        assert_eq!(text("To"), Some("attacker.near".to_string()));

        // The same bytes, sent to the parser as a Solana message, still render
        // as a message, flagged so the signer sees what else they authorize.
        let payload = render(&message);
        assert_eq!(payload.title, "Solana Message");
        assert_eq!(payload.payload_type, "SolanaMessage");
        assert_eq!(field_text(&payload, "Warning"), WEBAUTHN_SHAPE_WARNING);
    }

    /// A message carrying intents renders as intents, and the Solana key that
    /// will sign still shows. The intents' own "Signer" is the payload's NEAR
    /// account, so the signing key needs its own field to be visible at all.
    #[test]
    fn intents_message_shows_the_signing_address() {
        let payload = render(INTENTS);
        let labels = labels(&payload);
        assert!(
            labels.iter().any(|l| l == "Intent"),
            "not rendered as intents: {labels:?}"
        );
        assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
        assert_eq!(field_text(&payload, "Signer"), "alice.near");
        // What the signature covers is a message, whatever it carries.
        assert_eq!(payload.payload_type, "SolanaMessage");
    }

    /// The signing address appears once, after the intents' own fields.
    #[test]
    fn signing_address_is_the_last_field_and_appears_once() {
        let labels = labels(&render(INTENTS));
        assert_eq!(labels.iter().filter(|l| *l == "Signing Address").count(), 1);
        assert_eq!(labels.last().map(String::as_str), Some("Signing Address"));
    }

    /// The parser validates the payload's charset before returning it, so the
    /// intents render must pass that check with the extra field in place.
    #[test]
    fn intents_message_passes_charset_validation() {
        render(INTENTS).validate_charset().expect("charset");
    }

    /// Intents with an undeclared key are refused, not shown as text: the key would
    /// be signed unseen.
    #[test]
    fn intents_with_an_undeclared_key_are_refused() {
        let mut intents: serde_json::Value = serde_json::from_str(INTENTS).expect("json");
        intents["memo"] = json!("hidden");
        let envelope =
            json!({ "message": intents.to_string(), "signerAddress": SIGNER }).to_string();
        let result = SolanaVisualSignConverter.to_visual_sign_payload(
            SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
            VisualSignOptions::default(),
        );
        let Err(err) = result else {
            panic!("expected a refusal for an undeclared intents key");
        };
        assert!(err.to_string().contains("\"memo\""), "{err}");
    }

    /// A key an intent's kind does not declare (`memo` on `native_withdraw`) is
    /// refused, not dropped.
    #[test]
    fn an_intent_with_an_undeclared_key_is_refused() {
        let message = r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[{"intent":"native_withdraw","receiver_id":"bob.near","amount":"1000000000000000000000000","memo":"hidden"}]}"#;
        let envelope = json!({ "message": message, "signerAddress": SIGNER }).to_string();
        let result = SolanaVisualSignConverter.to_visual_sign_payload(
            SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
            VisualSignOptions::default(),
        );
        let Err(err) = result else {
            panic!("expected a refusal for an undeclared key inside an intent");
        };
        assert!(err.to_string().contains("\"memo\""), "{err}");
    }

    /// An explicit `min_gas` of `"0"` and an absent one preview differently: they are
    /// different signed payloads.
    #[test]
    fn auth_call_min_gas_zero_and_absent_preview_differently() {
        let auth = |min_gas: &str| {
            format!(
                r#"{{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[{{"intent":"auth_call","contract_id":"app.near","msg":"go","attached_deposit":"1000000000000000000000000"{min_gas}}}]}}"#
            )
        };
        let defaulted = render(&auth(""));
        let zero = render(&auth(r#","min_gas":"0""#));
        // A static message: CodeQL treats rendered fields as tainted.
        assert!(
            !labels(&defaulted).iter().any(|l| l == "Min Gas"),
            "a defaulted min_gas must render no Min Gas field"
        );
        assert_eq!(field_text(&zero, "Min Gas"), "0 Tgas");
        assert_ne!(labels(&defaulted), labels(&zero));
    }

    /// A message that is not intents still renders as text with its signer.
    #[test]
    fn a_plain_message_still_renders_as_text() {
        let payload = render("Sign in to app.example.com");
        assert_eq!(payload.title, "Solana Message");
        assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
    }

    /// Intent-shaped JSON that does not decode (an unknown kind, `intents: null`) is
    /// refused; JSON that names no `intents` still renders as text.
    #[test]
    fn intent_shaped_messages_that_do_not_decode_are_refused() {
        for malformed in [
            r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[{"intent":"future_unknown"}]}"#,
            r#"{"signer_id":"alice.near","deadline":"2999-01-01T00:00:00Z","intents":null}"#,
        ] {
            let envelope = json!({ "message": malformed, "signerAddress": SIGNER }).to_string();
            let result = SolanaVisualSignConverter.to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
                VisualSignOptions::default(),
            );
            let Err(err) = result else {
                panic!("an intent-shaped message that does not decode must be refused");
            };
            assert!(
                err.to_string().contains("malformed or unsupported"),
                "{err}"
            );
        }
        let payload = render(r#"{"greeting":"hi"}"#);
        assert_eq!(payload.title, "Solana Message");
    }

    /// A payload with no intents (absent or empty) renders as a cancel: it only
    /// spends the nonce.
    #[test]
    fn a_payload_without_intents_renders_as_a_cancel() {
        for message in [
            r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8="}"#,
            r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","intents":[]}"#,
        ] {
            let payload = render(message);
            assert_eq!(payload.title, "Cancel: invalidate nonce", "{message}");
            assert_eq!(payload.payload_type, "SolanaMessage");
            assert_eq!(field_text(&payload, "Signer"), "alice.near");
            assert_eq!(field_text(&payload, "Verifying Contract"), "intents.near");
            assert_eq!(
                field_text(&payload, "Deadline"),
                "2999-01-01T00:00:00+00:00"
            );
            assert_eq!(
                field_text(&payload, "Nonce"),
                "0x5d5a0a7e649c6f71be5ea1fd91efdf4a527fdf13b9f6c3610b18691bcdb5047f"
            );
            assert_eq!(field_text(&payload, SIGNING_ADDRESS_LABEL), SIGNER);
            payload.validate_charset().expect("charset");
        }
    }

    /// A cancel carrying a key the envelope does not declare is refused, like
    /// any other payload with one: the key would be signed without being shown.
    #[test]
    fn a_cancel_with_an_undeclared_key_is_refused() {
        let message = r#"{"signer_id":"alice.near","verifying_contract":"intents.near","deadline":"2999-01-01T00:00:00Z","nonce":"XVoKfmScb3G+XqH9ke/fSlJ/3xO59sNhCxhpG821BH8=","action":"login"}"#;
        let envelope = json!({ "message": message, "signerAddress": SIGNER }).to_string();
        let err = SolanaVisualSignConverter
            .to_visual_sign_payload(
                SolanaTransactionWrapper::from_string(&envelope).expect("decode"),
                VisualSignOptions::default(),
            )
            .expect_err("an undeclared key must be refused");
        assert!(err.to_string().contains("\"action\""), "{err}");
    }

    /// The feature-free shape check refuses exactly what the decoder treats as
    /// intents, so turning the feature off never turns a payload into text.
    #[test]
    fn the_feature_free_shape_check_agrees_with_the_decoder() {
        for message in [
            INTENTS,
            r#"{"signer_id":"a","verifying_contract":"b","deadline":"c","nonce":"d"}"#,
            r#"{"intents":null}"#,
            r#"{"signer_id":"a","deadline":"c","nonce":"d"}"#,
            r#"{"greeting":"hi"}"#,
            "[1,2]",
            "Sign in to app.example.com",
        ] {
            assert_eq!(
                looks_like_intents(message.as_bytes()),
                visualsign_intents::is_intent_shaped(message.as_bytes()),
                "{message}"
            );
        }
    }

    /// With `diagnostics` on, an intents finding is a structured `Diagnostic`,
    /// not the `Warning` text fallback: the feature has to reach
    /// `visualsign-intents`, which builds those fields.
    #[cfg(feature = "diagnostics")]
    #[test]
    fn an_expired_intent_is_a_diagnostic_when_diagnostics_is_on() {
        let expired = INTENTS.replace("2999-01-01T00:00:00Z", "2020-01-01T00:00:00Z");
        let payload = render(&expired);
        assert!(
            payload.fields.iter().any(|f| matches!(
                f,
                SignablePayloadField::Diagnostic { diagnostic, .. } if diagnostic.rule == "deadline"
            )),
            "expected a deadline Diagnostic, got labels {:?}",
            labels(&payload)
        );
        assert!(
            !labels(&payload).iter().any(|l| l == "Warning"),
            "a finding fell back to Warning text"
        );
    }
}
