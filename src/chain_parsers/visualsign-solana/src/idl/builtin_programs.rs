//! Curated set of Solana program IDs whose identity must not be
//! overridable by caller-supplied IDL metadata.
//!
//! Three sources feed this set:
//! 1. Native runtime programs and core SPL programs with a well-known
//!    canonical name (System, Stake, Vote, ComputeBudget, AddressLookupTable,
//!    BPF Loader variants, SPL Token, SPL Token-2022, Associated Token
//!    Account, Memo v1/v2, signature-verify precompiles, Config, Metaplex
//!    Token Metadata, SPL Stake Pool).
//! 2. The 13 dApp programs with built-in IDLs shipped by `solana_parser`
//!    (queried via `ProgramType::from_program_id`).
//! 3. Every program ID registered by an in-crate preset visualizer
//!    (`swig_wallet`, `dflow_aggregator`, the Kamino/Meteora suites, etc.),
//!    enumerated lazily via `available_visualizers()` and cached in a
//!    `OnceLock`. This keeps the trusted set in sync as new presets land
//!    without requiring a parallel hand-maintained list.
//!
//! For any program ID in any of these sources, callers may NOT replace the
//! displayed name or instruction-decoding IDL via `idl_mappings`. Sources
//! 1 and 2 carry a canonical human-readable name (returned by
//! `canonical_name`). Source 3 carries no canonical name (the preset itself
//! drives rendering); these IDs are still "trusted" for the purpose of
//! refusing caller IDL overrides (`is_trusted_program`).
//!
//! `registered_source` answers a narrower, separate question for simulated
//! (inner/CPI) instructions: which of these sources, if any, do we ourselves
//! vouch for this program ID through. It reports source 2 (`ProgramType`) as
//! `ThirdParty` and a caller-supplied `idl_mappings` entry as
//! `CallerSupplied`, rather than folding either into the trusted set -- see
//! [`crate::intermediate::RegisteredSource`].

use crate::core::available_visualizers;
use solana_parser::ProgramType;
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// Canonical names for native Solana runtime programs and core SPL programs.
///
/// These program IDs always resolve to their canonical name regardless of any
/// user-supplied IDL `program_name`. The list is intentionally kept narrow:
/// only programs whose identity is universal across mainnet and whose
/// mislabeling would be deceptive to a signer.
///
/// Sorted by program ID string for easier auditing.
pub(crate) const NATIVE_PROGRAM_NAMES: &[(&str, &str)] = &[
    // System program. Note the base58 representation is all '1's (32 zero bytes).
    ("11111111111111111111111111111111", "System Program"),
    (
        "ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL",
        "Associated Token Account Program",
    ),
    (
        "AddressLookupTab1e1111111111111111111111111",
        "Address Lookup Table Program",
    ),
    ("BPFLoader1111111111111111111111111111111111", "BPF Loader"),
    (
        "BPFLoader2111111111111111111111111111111111",
        "BPF Loader 2",
    ),
    (
        "BPFLoaderUpgradeab1e11111111111111111111111",
        "BPF Loader Upgradeable",
    ),
    (
        "ComputeBudget111111111111111111111111111111",
        "Compute Budget Program",
    ),
    (
        "Config1111111111111111111111111111111111111",
        "Config Program",
    ),
    (
        "Ed25519SigVerify111111111111111111111111111",
        "Ed25519 Signature Verify Program",
    ),
    (
        "KeccakSecp256k11111111111111111111111111111",
        "Secp256k1 Signature Verify Program",
    ),
    (
        "Memo1UhkJRfHyvLMcVucJwxXeuD728EqVDDwQDxFMNo",
        "Memo Program v1",
    ),
    (
        "MemoSq4gqABAXKb96qnH8TysNcWxMyWCqXgDLGmfcHr",
        "Memo Program",
    ),
    (
        "SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy",
        "SPL Stake Pool Program",
    ),
    (
        "Secp256r1SigVerify1111111111111111111111111",
        "Secp256r1 Signature Verify Program",
    ),
    (
        "Stake11111111111111111111111111111111111111",
        "Stake Program",
    ),
    (
        "TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA",
        "SPL Token Program",
    ),
    (
        "TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb",
        "SPL Token-2022 Program",
    ),
    (
        "Vote111111111111111111111111111111111111111",
        "Vote Program",
    ),
    (
        "hausS13jsjafwWwGqZTUQRmWyvyxn9EQpqMwV1PBBmk",
        "Metaplex Auction House Program",
    ),
    (
        "metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s",
        "Metaplex Token Metadata Program",
    ),
    (
        "namesLPneVptA9Z5rqUDD9tMTWEJwofgaYwp8cawRkX",
        "SPL Name Service Program",
    ),
];

/// Returns the canonical name for a program ID if one is on the curated
/// named list (native runtime programs, core SPL programs, or a program
/// with a built-in IDL in `solana_parser`).
///
/// Returns `None` for any program not on the named list. This includes
/// preset-only programs: a preset such as `swig_wallet` covers its program
/// ID via `is_trusted_program` for the purpose of refusing IDL overrides,
/// but the preset itself drives rendering, so there is no static canonical
/// string to return here.
pub fn canonical_name(program_id_str: &str) -> Option<&'static str> {
    if let Some(name) = NATIVE_PROGRAM_NAMES
        .iter()
        .find(|(id, _)| *id == program_id_str)
        .map(|(_, name)| *name)
    {
        return Some(name);
    }

    // `ProgramType::program_name()` returns a `&str` borrowed from the enum
    // value; the names are static string literals in the upstream crate but
    // the lifetime signature ties them to the receiver. Map each variant to
    // the corresponding `&'static str` literal so callers can use the result
    // without holding onto a `ProgramType` value.
    ProgramType::from_program_id(program_id_str)
        .as_ref()
        .map(builtin_idl_program_name)
}

/// Returns the canonical `&'static str` name for a program with a built-in
/// IDL in `solana_parser`. Kept in sync with `ProgramType::program_name()`
/// upstream; the duplication is intentional because the upstream signature
/// returns `&str` tied to the receiver's lifetime.
///
/// Takes `&ProgramType` because `ProgramType` is not `Copy`; callers iterating
/// over a slice would otherwise need to clone every variant.
fn builtin_idl_program_name(p: &ProgramType) -> &'static str {
    match p {
        ProgramType::ApePro => "Ape Pro",
        ProgramType::CandyMachine => "Metaplex Candy Machine",
        ProgramType::Drift => "Drift Protocol V2",
        ProgramType::JupiterLimit => "Jupiter Limit",
        ProgramType::Jupiter => "Jupiter Swap",
        ProgramType::Kamino => "Kamino",
        ProgramType::Lifinity => "Lifinity Swap V2",
        ProgramType::Meteora => "Meteora",
        ProgramType::Openbook => "Openbook",
        ProgramType::Orca => "Orca Whirlpool",
        ProgramType::Raydium => "Raydium",
        ProgramType::Stabble => "Stabble",
        ProgramType::JupiterAggregatorV6 => "Jupiter Aggregator V6",
    }
}

/// Program IDs registered in-crate: by a preset visualizer, or by an IDL compiled in
/// ahead of its preset (a [`preset_idl_configs`] entry).
///
/// Built once at first use from `available_visualizers()` so new presets
/// stay covered as they land. Each preset declares the program IDs it
/// handles via `SolanaIntegrationConfig::data().programs`. The catch-all
/// `unknown_program` preset has an empty `programs` map and therefore
/// contributes nothing here.
///
/// The set holds `&'static str` because the upstream config keys are
/// `&'static str`; the `Box<dyn InstructionVisualizer>` values returned by
/// `available_visualizers()` are dropped after the set is populated, but
/// the static string references survive.
fn preset_program_ids() -> &'static BTreeSet<&'static str> {
    static PRESET_PROGRAM_IDS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    PRESET_PROGRAM_IDS.get_or_init(|| {
        let mut set: BTreeSet<&'static str> = BTreeSet::new();
        for visualizer in available_visualizers() {
            if let Some(config) = visualizer.get_config() {
                for program_id in config.data().programs.keys() {
                    set.insert(*program_id);
                }
            }
        }
        set.extend(preset_idl_configs().keys().map(String::as_str));
        set
    })
}

/// Is the program ID one we refuse to let callers override?
///
/// Superset of `canonical_name(...).is_some()` plus every program ID
/// registered in-crate by a preset visualizer or a compiled-in IDL (Kamino, Meteora, Drift
/// preset paths, `swig_wallet`, `dflow_aggregator`, etc.). Even when a
/// preset has no canonical string (and thus drives its own rendering),
/// caller IDL bodies for that program ID must still be rejected so a
/// future fallback path that consults the registry cannot be steered by
/// an attacker-controlled IDL body.
pub fn is_trusted_program(program_id_str: &str) -> bool {
    canonical_name(program_id_str).is_some() || preset_program_ids().contains(program_id_str)
}

/// Where `program_id_str` is registered, if at all -- see
/// [`crate::intermediate::RegisteredSource`]. `caller_idl_program_ids` is the
/// set of program IDs the caller supplied a custom IDL for (the keys of
/// `IdlRegistry::get_all_configs()`), used only to detect `CallerSupplied`;
/// pass an empty map if unavailable.
pub fn registered_source(
    program_id_str: &str,
    caller_idl_program_ids: &std::collections::BTreeMap<String, solana_parser::CustomIdlConfig>,
) -> crate::intermediate::RegisteredSource {
    use crate::intermediate::RegisteredSource;

    if NATIVE_PROGRAM_NAMES
        .iter()
        .any(|(id, _)| *id == program_id_str)
    {
        RegisteredSource::Native
    } else if preset_program_ids().contains(program_id_str) {
        RegisteredSource::Preset
    } else if ProgramType::from_program_id(program_id_str).is_some() {
        RegisteredSource::ThirdParty
    } else if caller_idl_program_ids.contains_key(program_id_str) {
        RegisteredSource::CallerSupplied
    } else {
        RegisteredSource::Unregistered
    }
}

/// Is the given string a canonical program name reserved for a specific
/// program ID? Used to block display-name impersonation: a caller may not
/// submit an IDL labeled `"System Program"` against an arbitrary pubkey.
///
/// Lookups are case-sensitive and exact-match; near-misses (e.g. trailing
/// whitespace, alternate casing) are intentionally NOT covered here because
/// they don't collide with a canonical label in the rendered output. The
/// canonical-name set is small (~30 entries) so linear scanning is fine.
pub fn is_reserved_canonical_name(name: &str) -> bool {
    if NATIVE_PROGRAM_NAMES.iter().any(|(_, n)| *n == name) {
        return true;
    }
    [
        ProgramType::ApePro,
        ProgramType::CandyMachine,
        ProgramType::Drift,
        ProgramType::JupiterLimit,
        ProgramType::Jupiter,
        ProgramType::Kamino,
        ProgramType::Lifinity,
        ProgramType::Meteora,
        ProgramType::Openbook,
        ProgramType::Orca,
        ProgramType::Raydium,
        ProgramType::Stabble,
        ProgramType::JupiterAggregatorV6,
    ]
    .iter()
    .any(|p| builtin_idl_program_name(p) == name)
}

/// The in-crate Anchor IDL JSON, keyed by program ID, for the decode path: every
/// IDL-backed preset's IDL, plus any IDL compiled in ahead of its preset.
fn preset_idl_configs()
-> &'static std::collections::BTreeMap<String, solana_parser::CustomIdlConfig> {
    use solana_parser::{CustomIdl, CustomIdlConfig};

    static PRESET_IDL_CONFIGS: OnceLock<std::collections::BTreeMap<String, CustomIdlConfig>> =
        OnceLock::new();
    PRESET_IDL_CONFIGS.get_or_init(|| {
        const ENTRIES: &[(&str, &str)] = &[
            // Abra: compiled in ahead of its preset; see `preset_program_ids`.
            (
                "H9Cyw2RRHStwtKTAgGPm3nU48xwQ2Scy8u2gjg82dyQQ",
                include_str!("../presets/abra/abrafi_backed_token.json"),
            ),
            (
                "9cYNMhVvGC2LhgJYZavKVWYZ8T1oqSHYt5ehTddP51yC",
                include_str!("../presets/abra/abrafi_staking_liquid.json"),
            ),
            (
                "DF1ow4tspfHX9JwWJsAb9epbkA8hmpSEAtxXy1V27QBH",
                include_str!("../presets/dflow_aggregator/dflow_aggregator.json"),
            ),
            (
                "dRiftyHA39MWEi3m9aunc5MzRF1JYuBsbn6VPcn33UH",
                include_str!("../presets/drift/drift.json"),
            ),
            (
                "ExponentnaRg3CQbW6dqQNZKXp7gtZ9DGMp1cwC4HAS7",
                include_str!("../presets/exponent_finance/exponent_finance.json"),
            ),
            (
                "jupr81YtYssSyPt8jbnGuiWon5f6x9TcDEFxYe3Bdzi",
                include_str!("../presets/jupiter_borrow/jupiter_borrow.json"),
            ),
            (
                "jup3YeL8QhtSx1e253b2FDvsMNC87fDrgQZivbrndc9",
                include_str!("../presets/jupiter_earn/jupiter_earn.json"),
            ),
            (
                "PERPHjGBqRHArX4DySjwM6UJHiR3sWAatqfdBS2qQJu",
                include_str!("../presets/jupiter_perps/jupiter_perps.json"),
            ),
            (
                "JUP6LkbZbjS1jKKwapdHNy74zcZ3tLUZoi5QNyVTaV4",
                include_str!("../presets/jupiter_swap/jupiter_agg_v6.json"),
            ),
            (
                "KLend2g3cP87fffoy8q1mQqGKjrxjC8boSyAYavgmjD",
                include_str!("../presets/kamino_borrow/kamino_borrow.json"),
            ),
            (
                "FarmsPZpWu9i7Kky8tPN37rs2TpmMrAZrC7S7vJa91Hr",
                include_str!("../presets/kamino_farms/kamino_farms.json"),
            ),
            (
                "LiMoM9rMhrdYrfzUCxQppvxCSG1FcrUK9G8uLq4A1GF",
                include_str!("../presets/kamino_limit/kamino_limit.json"),
            ),
            (
                "KvauGMspG5k6rtzrqqn7WNn3oZdyKqLKwK2XWQ8FLjd",
                include_str!("../presets/kamino_vault/kamino_vault.json"),
            ),
            (
                "MFv2hWf31Z9kbCa1snEPdcgp7X3GK4Y9EtyMkRxBUGA",
                include_str!("../presets/marginfi/marginfi.json"),
            ),
            (
                "VLTX1ishMBbcX3rdBWGssxawAo1Q2X2qxYFYqiGodVg",
                include_str!("../presets/metadao_conditional_vault/metadao_conditional_vault.json"),
            ),
            (
                "FUTARELBfJfQ8RDGhg1wdhddq1odMAJUePHFuBYfUxKq",
                include_str!("../presets/metadao_futarchy/metadao_futarchy.json"),
            ),
            (
                "cpamdpZCGKUy5JxQXB4dcpGPiikHawvSWAd6mEn1sGG",
                include_str!("../presets/meteora_damm_v2/meteora_damm_v2.json"),
            ),
            (
                "LBUZKhRxPF3XUpBCjp4YzTKgLccjZhTSDM9YuVaPwxo",
                include_str!("../presets/meteora_dlmm/meteora_dlmm.json"),
            ),
            (
                "BUNDDh4P5XviMm1f3gCvnq2qKx6TGosAGnoUK12e7cXU",
                include_str!("../presets/neutral_trade/neutral_trade.json"),
            ),
            (
                "onreuGhHHgVzMWSkj2oQDLDtvvGvoepBPkqyaubFcwe",
                include_str!("../presets/onre_app/onre_app.json"),
            ),
            (
                "whirLbMiicVdio4qvUfM5KAg6Ct8VwpYzGff3uctyCc",
                include_str!("../presets/orca_whirlpool/orca_whirlpool.json"),
            ),
            (
                "SQDS4ep65T869zMMBKyuUq6aD6EgTu8psMjkvj52pCf",
                include_str!("../presets/squads_multisig/squads_multisig_program.json"),
            ),
            (
                "govYkyQ3ePtGULAtY6V75qjWE8UH4vCUVQ1W4HdCAZU",
                include_str!("../presets/svm_governance/svmgov_program.json"),
            ),
        ];

        ENTRIES
            .iter()
            .map(|(program_id, json)| {
                (
                    (*program_id).to_string(),
                    CustomIdlConfig {
                        idl: CustomIdl::Json((*json).to_string()),
                        override_builtin: true,
                    },
                )
            })
            .collect()
    })
}

/// One committed preset IDL: the program it is registered under and the
/// file it lives in.
///
/// [`preset_idl_sources`] produces these; they are the public, tested answer
/// to "which programs do the presets decode, and where are their IDLs?",
/// used by the nightly sync workflow to decide what to re-fetch and where a
/// refreshed IDL has to land.
#[derive(Clone, Debug)]
pub struct PresetIdlSource {
    /// Base58 program id the IDL is registered under.
    pub program_id: String,
    /// Preset directory under `src/presets/`, e.g. `jupiter_swap`.
    pub preset_dir: &'static str,
    /// IDL file name inside the preset directory, e.g. `jupiter_agg_v6.json`.
    pub idl_file: &'static str,
    /// The IDL JSON, exactly the committed file's bytes.
    pub idl_json: &'static str,
}

impl PresetIdlSource {
    /// Path of the committed IDL relative to the repository root.
    pub fn idl_path(&self) -> String {
        format!(
            "src/chain_parsers/visualsign-solana/src/presets/{}/{}",
            self.preset_dir, self.idl_file
        )
    }
}

/// The committed preset IDLs, one entry per program id, sorted by program id.
///
/// Joins the program-id registrations (the `ENTRIES` list in
/// `preset_idl_configs`, plus marginfi, which registers its IDL in its own
/// preset module) to the `PRESET_IDLS` file list `build.rs` reflects out of
/// `src/presets/`, so every JSON file under a preset directory is paired
/// with its program id and its on-disk location.
pub fn preset_idl_sources() -> Vec<PresetIdlSource> {
    // JSON -> program id, the same join the provenance test uses. A JSON
    // registered under two ids would collapse here; the coverage test
    // below refuses that by checking every PRESET_IDLS entry is covered.
    let mut by_json: std::collections::BTreeMap<&str, String> = preset_idl_configs()
        .iter()
        .filter_map(|(program_id, config)| {
            let solana_parser::CustomIdl::Json(json) = &config.idl else {
                return None;
            };
            Some((json.as_str(), program_id.clone()))
        })
        .collect();
    by_json.insert(
        include_str!("../presets/marginfi/marginfi.json"),
        crate::presets::marginfi::MARGINFI_PROGRAM_ID.to_string(),
    );
    let mut sources: Vec<PresetIdlSource> = crate::PRESET_IDLS
        .iter()
        .filter_map(|(preset_dir, idl_file, idl_json)| {
            // `remove`: an entry picked up twice (or left over because a
            // PRESET_IDLS json matched nothing) is caught by the coverage
            // test, which requires an exact one-to-one pairing.
            by_json.remove(idl_json).map(|program_id| PresetIdlSource {
                program_id,
                preset_dir,
                idl_file,
                idl_json,
            })
        })
        .collect();
    sources.sort_by(|a, b| a.program_id.cmp(&b.program_id));
    sources
}

/// The presets' `IdlRecord`s, parsed and serialized once per process.
///
/// [`preset_idl_configs`] holds raw JSON; turning it into records means a
/// parse plus a re-serialize for the hash JSON on every entry. That cost is
/// identical on every request -- the presets are compiled in and never vary --
/// so it is paid once here instead of per request inside
/// `construct_idl_records_map`.
///
/// Callers layer their own records over this (see
/// [`crate::intermediate::lookup_idl_record`]) rather than merging into it, so
/// the map is never cloned.
pub fn preset_idl_records()
-> &'static std::collections::BTreeMap<String, solana_parser::solana::structs::IdlRecord> {
    use solana_parser::solana::structs::IdlRecord;

    static PRESET_IDL_RECORDS: OnceLock<std::collections::BTreeMap<String, IdlRecord>> =
        OnceLock::new();
    PRESET_IDL_RECORDS.get_or_init(|| {
        preset_idl_configs()
            .iter()
            .filter_map(|(program_id, config)| {
                let solana_parser::CustomIdl::Json(json) = &config.idl else {
                    return None;
                };
                // A preset that fails to parse is dropped rather than fataled:
                // it degrades to `Unregistered` at decode time, which is the
                // same outcome as not shipping the IDL at all.
                let idl = solana_parser::decode_idl_data(json).ok()?;
                Some((
                    program_id.clone(),
                    IdlRecord {
                        program_id: program_id.clone(),
                        program_name: format!(
                            "Preset Program {}",
                            &program_id[..8.min(program_id.len())]
                        ),
                        program_type: None,
                        custom_idl: Some(idl),
                        custom_idl_json: Some(json.clone()),
                        custom_idl_hash: None,
                        override_builtin: true,
                        is_preset: true,
                    },
                ))
            })
            .collect()
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::collections::BTreeSet;

    /// Program id each preset IDL JSON is registered under, keyed by the IDL
    /// JSON itself, from the `ENTRIES` list in `preset_idl_configs`.
    fn idl_json_program_ids() -> BTreeMap<&'static str, &'static str> {
        preset_idl_configs()
            .iter()
            .filter_map(|(program_id, config)| {
                let solana_parser::CustomIdl::Json(json) = &config.idl else {
                    return None;
                };
                Some((json.as_str(), program_id.as_str()))
            })
            .collect()
    }

    /// String field of a provenance record, if present and a string.
    fn record_str<'a>(record: &'a serde_json::Value, field: &str) -> Option<&'a str> {
        record.get(field).and_then(serde_json::Value::as_str)
    }

    /// The exact command that regenerates `record`, per its `source`.
    /// Embedded in assertion messages so a failure tells the developer what
    /// to run, not just that something is stale. Paths are repo-root
    /// relative, so the commands work pasted from the repo root.
    fn provenance_regenerate_command(
        record: &serde_json::Value,
        program_id: &str,
        idl_rel: &str,
        record_rel: &str,
    ) -> String {
        let get = |field: &str| -> String {
            match record_str(record, field) {
                Some(value) => value.to_string(),
                None => format!("<{field}>"),
            }
        };
        match record_str(record, "source") {
            Some("onchain") => format!(
                "cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- {program_id} \
                 --out {idl_rel} --provenance {record_rel}"
            ),
            Some("repo") => format!(
                "cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-repo {} \
                 --commit {} --path {} --idl {idl_rel} --program-id {program_id}",
                get("repo"),
                get("commit"),
                get("path")
            ),
            Some("issuer") => format!(
                "cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-issuer {} \
                 --notes {} --idl {idl_rel} --program-id {program_id}",
                get("supplied_by"),
                get("notes")
            ),
            Some("unknown") => format!(
                "cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-unknown {} \
                 --idl {idl_rel} --program-id {program_id}",
                get("notes")
            ),
            _ => format!(
                "cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-unknown \
                 <why-the-origin-is-unknown> --idl {idl_rel} --program-id {program_id}"
            ),
        }
    }

    #[test]
    fn system_program_is_trusted() {
        assert_eq!(
            canonical_name("11111111111111111111111111111111"),
            Some("System Program"),
        );
        assert!(is_trusted_program("11111111111111111111111111111111"));
    }

    #[test]
    fn spl_token_is_trusted() {
        assert_eq!(
            canonical_name("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA"),
            Some("SPL Token Program"),
        );
    }

    #[test]
    fn jupiter_builtin_idl_program_is_trusted() {
        // Covered via solana_parser::ProgramType, not via the native list.
        assert_eq!(
            canonical_name("JUP4Fb2cqiRUcaTHdrPC8h2gNsA2ETXiPDD33WcGuJB"),
            Some("Jupiter Swap"),
        );
    }

    #[test]
    fn random_program_is_not_trusted() {
        // Random base58 program ID that is neither native nor a built-in dApp.
        assert!(canonical_name("9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin").is_none());
        assert!(!is_trusted_program(
            "9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin"
        ));
    }

    #[test]
    fn metaplex_token_metadata_is_trusted() {
        // High-value impersonation target: owns every Solana NFT's
        // name/URI/creator metadata.
        assert_eq!(
            canonical_name("metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s"),
            Some("Metaplex Token Metadata Program"),
        );
    }

    #[test]
    fn spl_stake_pool_is_trusted() {
        assert_eq!(
            canonical_name("SPoo1Ku8WFXoNDMHPsrGSTSG1Y47rzgn41SLUNakuHy"),
            Some("SPL Stake Pool Program"),
        );
    }

    #[test]
    fn metaplex_auction_house_is_trusted() {
        assert_eq!(
            canonical_name("hausS13jsjafwWwGqZTUQRmWyvyxn9EQpqMwV1PBBmk"),
            Some("Metaplex Auction House Program"),
        );
    }

    #[test]
    fn spl_name_service_is_trusted() {
        assert_eq!(
            canonical_name("namesLPneVptA9Z5rqUDD9tMTWEJwofgaYwp8cawRkX"),
            Some("SPL Name Service Program"),
        );
    }

    #[test]
    fn preset_only_program_is_trusted() {
        // A preset visualizer ID without a corresponding `ProgramType`
        // entry must still be refused as a target for caller IDL overrides.
        // `swig_wallet` is one such preset; pick its program ID from the
        // preset registry rather than hardcoding so this test stays
        // accurate if the preset's covered IDs change.
        let preset_id = preset_program_ids()
            .iter()
            .find(|id| canonical_name(id).is_none())
            .copied()
            .expect("at least one preset-only program ID should exist");
        assert!(is_trusted_program(preset_id));
        // No canonical name for preset-only programs (preset handles rendering).
        assert_eq!(canonical_name(preset_id), None);
    }

    #[test]
    fn unknown_program_preset_contributes_no_ids() {
        // `unknown_program` is the catch-all preset; its `programs` map is
        // empty so it must not pollute the preset-trusted set.
        let preset_ids = preset_program_ids();
        // Sanity: the set should be non-empty (specific presets exist) but
        // shouldn't contain the trivial-empty-marker behavior of catching
        // every base58 string.
        assert!(!preset_ids.is_empty());
        assert!(!preset_ids.contains("9xQeWvG816bUx9EPjHmaT23yvVM2ZWbrrpZb9PusVFin"));
    }

    #[test]
    fn reserved_names_are_blocked() {
        assert!(is_reserved_canonical_name("System Program"));
        assert!(is_reserved_canonical_name("SPL Token Program"));
        assert!(is_reserved_canonical_name("Jupiter Swap"));
        assert!(is_reserved_canonical_name(
            "Metaplex Token Metadata Program"
        ));
        // Free-form names that don't match a canonical entry must pass.
        assert!(!is_reserved_canonical_name("My Custom Program"));
        assert!(!is_reserved_canonical_name(""));
        // Exact match: a near-miss is NOT blocked because it does not collide
        // with a rendered canonical label.
        assert!(!is_reserved_canonical_name("system program"));
        assert!(!is_reserved_canonical_name("System Program "));
    }

    #[test]
    fn preset_idl_sources_cover_every_preset_idl_exactly_once() {
        let sources = preset_idl_sources();
        assert!(
            !sources.is_empty(),
            "build.rs should discover the preset IDLs"
        );

        // Every PRESET_IDLS file is covered, exactly once, and nothing else.
        let mut expected: Vec<(&str, &str)> = crate::PRESET_IDLS
            .iter()
            .map(|(preset, idl_file, _)| (*preset, *idl_file))
            .collect();
        let mut covered: Vec<(&str, &str)> = sources
            .iter()
            .map(|source| (source.preset_dir, source.idl_file))
            .collect();
        expected.sort();
        covered.sort();
        assert_eq!(covered, expected);

        // Sorted by program id, and each program id names exactly one IDL.
        let ids: Vec<&str> = sources
            .iter()
            .map(|source| source.program_id.as_str())
            .collect();
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();
        assert_eq!(
            ids, sorted_ids,
            "preset_idl_sources must be sorted by program id"
        );
        let mut unique_ids = sorted_ids.clone();
        unique_ids.dedup();
        assert_eq!(
            sorted_ids.len(),
            unique_ids.len(),
            "program ids must be unique"
        );

        // Each entry points at the JSON file it was joined by, and its path
        // is where the file actually lives in the repo.
        for source in &sources {
            let idl_rel = source.idl_path();
            // idl_path is repo-root relative; CARGO_MANIFEST_DIR is the
            // crate root, which is three levels down.
            let crate_rel = idl_rel
                .strip_prefix("src/chain_parsers/visualsign-solana/")
                .unwrap_or(&idl_rel);
            let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            let committed = std::fs::read_to_string(manifest_dir.join(crate_rel))
                .unwrap_or_else(|e| panic!("failed to read {idl_rel}: {e}"));
            assert_eq!(
                committed, source.idl_json,
                "{idl_rel} and its source disagree"
            );
        }
    }

    #[test]
    fn preset_idls_are_registered() {
        let by_json = idl_json_program_ids();
        assert!(
            !crate::PRESET_IDLS.is_empty(),
            "build.rs should discover the preset IDLs"
        );
        for (preset, _idl_file, idl_json) in crate::PRESET_IDLS {
            assert!(
                by_json.contains_key(idl_json),
                "preset IDL src/presets/{preset}/... is embedded via PRESET_IDLS but \
                 not registered under any program id; add it to ENTRIES in \
                 preset_idl_configs"
            );
        }
        // And the other way: every ENTRIES line has an IDL file under presets/,
        // or the intermediate output decodes a program whose preset IDL is gone.
        // Count the registered entries themselves, not `by_json`: that map is
        // keyed by IDL JSON, so two ENTRIES lines sharing one JSON under
        // different program ids would collapse into one and hide a line.
        let registered_json_entries = preset_idl_configs()
            .values()
            .filter(|config| matches!(config.idl, solana_parser::CustomIdl::Json(_)))
            .count();
        assert_eq!(
            registered_json_entries,
            crate::PRESET_IDLS.len(),
            "ENTRIES in preset_idl_configs and the IDL files under presets/ differ in count \
             (an ENTRIES line has no IDL file of its own, or two lines share one)"
        );
    }

    #[test]
    fn preset_idl_provenance_records_match_the_idls() {
        let by_json = idl_json_program_ids();

        // (preset dir, IDL file name) -> embedded provenance record JSON.
        let records: BTreeMap<(&str, &str), &str> = crate::PRESET_IDL_PROVENANCE
            .iter()
            .map(|(preset, idl_file, record)| ((*preset, *idl_file), *record))
            .collect();

        for (preset, idl_file, idl_json) in crate::PRESET_IDLS {
            let idl_rel =
                format!("src/chain_parsers/visualsign-solana/src/presets/{preset}/{idl_file}");
            let record_rel = format!(
                "src/chain_parsers/visualsign-solana/src/presets/{preset}/{}.provenance.json",
                idl_file.strip_suffix(".json").unwrap_or(*idl_file)
            );
            let program_id = by_json.get(idl_json).copied().unwrap_or_else(|| {
                panic!(
                    "preset IDL {idl_rel} is not registered under any program id; \
                     register it (ENTRIES in preset_idl_configs, or the preset module) \
                     so its provenance record can name it"
                )
            });

            let Some(record_json) = records.get(&(*preset, *idl_file)) else {
                panic!(
                    "missing provenance record {record_rel} for preset IDL {idl_rel}.\n\
                     Create it with one of (see docs/chains/solana/idl-parsing.mdx):\n\
                     - cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- {program_id} --out {idl_rel} --provenance {record_rel}\n\
                     - cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-repo <https-url> --commit <full-40-hex-sha> --path <idl-path> --idl {idl_rel} --program-id {program_id}\n\
                     - cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-issuer '<who>' --notes '<context>' --idl {idl_rel} --program-id {program_id}\n\
                     - cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-unknown '<why>' --idl {idl_rel} --program-id {program_id}"
                );
            };

            let record: serde_json::Value = serde_json::from_str(record_json).unwrap_or_else(|e| {
                panic!("provenance record {record_rel} is not valid JSON: {e}")
            });

            let source = record_str(&record, "source")
                .unwrap_or_else(|| panic!("provenance record {record_rel} has no string 'source'"));
            assert!(
                matches!(source, "onchain" | "repo" | "issuer" | "unknown"),
                "provenance record {record_rel} has unknown 'source' {source:?} \
                 (expected onchain, repo, issuer or unknown)"
            );

            // Common fields.
            assert_eq!(
                record_str(&record, "program_id"),
                Some(program_id),
                "provenance record {record_rel} names the wrong program id. \
                 Regenerate it with:\n  {}",
                provenance_regenerate_command(&record, program_id, &idl_rel, &record_rel)
            );
            let recorded_at = record_str(&record, "recorded_at").unwrap_or_else(|| {
                panic!("provenance record {record_rel} has no string 'recorded_at'")
            });
            assert!(
                recorded_at.ends_with('Z') || recorded_at.ends_with("+00:00"),
                "provenance record {record_rel} 'recorded_at' {recorded_at:?} must be \
                 a UTC ISO-8601 timestamp"
            );

            // The hash ties the record to the exact IDL bytes: changing the
            // IDL without re-recording fails here.
            let digest = hex::encode(solana_sha256_hasher::hash(idl_json.as_bytes()).to_bytes());
            assert_eq!(
                record_str(&record, "idl_sha256"),
                Some(digest.as_str()),
                "the IDL and its provenance record disagree: {idl_rel} changed \
                 without updating {record_rel}. Regenerate the record with:\n  {}",
                provenance_regenerate_command(&record, program_id, &idl_rel, &record_rel)
            );

            // Per-source required fields.
            match source {
                "onchain" => {
                    let idl_account = record_str(&record, "idl_account").unwrap_or_else(|| {
                        panic!("'onchain' record {record_rel} has no string 'idl_account'")
                    });
                    assert!(
                        !idl_account.is_empty(),
                        "'onchain' record {record_rel} has an empty 'idl_account'"
                    );
                    let rpc_slot = record
                        .get("rpc_slot")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or_else(|| {
                            panic!("'onchain' record {record_rel} has no integer 'rpc_slot'")
                        });
                    assert!(
                        rpc_slot > 0,
                        "'onchain' record {record_rel} 'rpc_slot' {rpc_slot} must be the \
                         slot of the getAccountInfo reply"
                    );
                    let last_deployed = record.get("program_last_deployed_slot");
                    assert!(
                        last_deployed.is_some_and(|v| v.is_null() || v.as_u64().is_some()),
                        "'onchain' record {record_rel} 'program_last_deployed_slot' must \
                         be an integer slot or null"
                    );
                    // New records name the Rust tool; records committed before
                    // it replaced the Python script keep the script's path.
                    let tool = record_str(&record, "tool");
                    assert!(
                        matches!(
                            tool,
                            Some("solana-idl-fetch" | "scripts/fetch-solana-idl.py")
                        ),
                        "'onchain' record {record_rel} 'tool' {tool:?} must name the fetch tool \
                         (solana-idl-fetch, or scripts/fetch-solana-idl.py for older records)"
                    );
                }
                "repo" => {
                    let repo = record_str(&record, "repo").unwrap_or_else(|| {
                        panic!("'repo' record {record_rel} has no string 'repo'")
                    });
                    assert!(
                        repo.starts_with("https://"),
                        "'repo' record {record_rel} 'repo' {repo:?} must be an https URL"
                    );
                    let commit = record_str(&record, "commit").unwrap_or_else(|| {
                        panic!("'repo' record {record_rel} has no string 'commit'")
                    });
                    assert_eq!(
                        commit.len(),
                        40,
                        "'repo' record {record_rel} 'commit' {commit:?} must be a full \
                         40-character SHA"
                    );
                    assert!(
                        commit
                            .chars()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                        "'repo' record {record_rel} 'commit' {commit:?} must be lowercase hex"
                    );
                    let path = record_str(&record, "path").unwrap_or_else(|| {
                        panic!("'repo' record {record_rel} has no string 'path'")
                    });
                    assert!(
                        !path.is_empty(),
                        "'repo' record {record_rel} has an empty 'path'"
                    );
                }
                "issuer" => {
                    let supplied_by = record_str(&record, "supplied_by").unwrap_or_else(|| {
                        panic!("'issuer' record {record_rel} has no string 'supplied_by'")
                    });
                    assert!(
                        !supplied_by.is_empty(),
                        "'issuer' record {record_rel} has an empty 'supplied_by'"
                    );
                    assert!(
                        record_str(&record, "notes").is_some(),
                        "'issuer' record {record_rel} has no string 'notes'"
                    );
                }
                "unknown" => {
                    let notes = record_str(&record, "notes").unwrap_or_else(|| {
                        panic!("'unknown' record {record_rel} has no string 'notes'")
                    });
                    assert!(
                        !notes.is_empty(),
                        "'unknown' record {record_rel} must say in 'notes' why the \
                         origin can't be established"
                    );
                }
                _ => unreachable!("'source' checked against the known list above"),
            }
        }

        // No orphans: every embedded record must describe a known preset IDL,
        // so a renamed or deleted IDL can't leave a stale record behind.
        let idl_keys: BTreeSet<(&str, &str)> = crate::PRESET_IDLS
            .iter()
            .map(|(preset, idl_file, _)| (*preset, *idl_file))
            .collect();
        for (preset, idl_file, _) in crate::PRESET_IDL_PROVENANCE {
            assert!(
                idl_keys.contains(&(*preset, *idl_file)),
                "provenance record for src/presets/{preset}/{idl_file} describes no \
                 known preset IDL; remove the record or fix its name"
            );
        }
    }

    /// An IDL compiled in ahead of its preset registers and trusts its program like a preset.
    #[test]
    fn compiled_in_abra_idls_register_their_programs() {
        for program_id in [
            "H9Cyw2RRHStwtKTAgGPm3nU48xwQ2Scy8u2gjg82dyQQ",
            "9cYNMhVvGC2LhgJYZavKVWYZ8T1oqSHYt5ehTddP51yC",
        ] {
            assert!(preset_program_ids().contains(program_id), "{program_id}");
            assert!(is_trusted_program(program_id), "{program_id}");
            assert_eq!(
                registered_source(program_id, &std::collections::BTreeMap::new()),
                crate::intermediate::RegisteredSource::Preset,
                "{program_id}"
            );
            let idl = preset_idl_records()
                .get(program_id)
                .and_then(|record| record.custom_idl.as_ref());
            assert!(
                idl.is_some_and(|idl| !idl.instructions.is_empty()),
                "{program_id} has a decoded IDL with instructions"
            );
            for instruction in idl
                .map(|idl| idl.instructions.as_slice())
                .unwrap_or_default()
            {
                let len = instruction.discriminator.as_ref().map_or(0, Vec::len);
                assert_eq!(len, 8, "{program_id} {}", instruction.name);
            }
        }
    }
}
