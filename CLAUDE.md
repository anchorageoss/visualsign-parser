# CLAUDE.md

This file provides guidance to coding agents (Claude Code and pi) when working with code in this repository. It is symlinked as `AGENTS.md` so both agents load the same instructions.

## Build & Development Commands

All commands run from `src/`:

```bash
make -C src build          # Build all workspace crates
make -C src test           # Build all, then run all tests (integration tests need binaries)
make -C src lint           # fmt-check, lint-shell, then cargo clippy --all-targets -- -D warnings
make -C src lint-shell     # shellcheck every tracked shell script in the digest-pinned container
make -C src fmt            # cargo fmt + rustfmt on Solana presets/integrations (plain `cargo fmt` misses them)
make -C src fmt-check      # Same file set as fmt, check only
make -C src licenses       # cargo-deny, two passes: no copyleft outside the QuorumOS tier; only the listed qos crates inside it (LICENSING.md)
make -C src generated      # Regenerate protobuf types (tonic_build), then fmt
make -C src grpc-server    # Run the gRPC server locally
```

Run a single test:

```bash
cargo test -p visualsign-ethereum test_name
```

Parse a transaction locally:

```bash
cargo run --bin parser_cli -- decode --chain ethereum --network ETHEREUM_MAINNET --output human -t <hex>

# Browse a directory of raw-tx files in a local web UI (feature-gated):
cargo run --bin parser_cli --features serve -- serve --chain ethereum --network ETHEREUM_MAINNET --dir ./txs
```

CI requires: codegen produces no diff, clippy passes with `-D warnings`, all tests pass, and `make -C src licenses` passes. Don't add any GPL, LGPL or AGPL version to the `deny.toml` allowlist to get a dependency in, and don't add a crate to `QUORUMOS_TIER` or `deny-quorumos.toml` unless it must link QuorumOS ([LICENSING.md](LICENSING.md)). Every workspace member (and `tools/tvc-deploy`) declares `license.workspace = true` (Apache-2.0), new ones included; the check fails on a member without a license. The standalone `*/fuzz` workspaces are not checked. Protoc version and hashes are pinned in `.github/protoc.env` (install locally with `scripts/install-protoc.sh`).

**Dependencies are always strictly pinned and validated before they are added or bumped** (full rule: `docs/contributor-guides/best-practices.mdx`, "Pin and validate every dependency").
- Pin exactly:
  - crates through a committed `Cargo.lock` and `--locked`;
  - `cargo install --locked --version =X.Y.Z`;
  - Actions by full commit SHA;
  - images by `tag@sha256:` digest;
  - downloaded binaries by version plus a checked SHA-256.
- Never use `latest`, floating tags, `curl | sh`, or an implicit `PATH` tool for a check CI also runs.
- Before adding or bumping, check:
  - the release is at least 7 days old and not yanked (advisory fixes excepted);
  - the publisher and provenance;
  - `cargo audit`;
  - new transitive crates, build scripts and proc-macros;
  - a `--locked` build and test of every affected workspace.
- Record what you checked in the PR.

## Architecture

**Multi-chain transaction parser** — converts raw blockchain transactions (hex/base64) into structured VisualSign JSON payloads for human-readable display in wallets.

### Core Flow

```
Raw tx bytes → ChainPlugin (CLI) or gRPC request
  → TransactionConverterRegistry (dispatches by chain)
    → VisualSignConverter<T> (chain-specific conversion)
      → SignablePayload (deterministic JSON output)
```

### Workspace Layout (src/)

- **`visualsign`** — Core library: `SignablePayload` types, field builders, `Transaction`/`VisualSignConverter` traits, `DeterministicOrdering` trait, error types
- **`chain_parsers/visualsign-{bitcoin,ethereum,hyperliquid,near,solana,sui,tron,unspecified,zcash}`** — Per-chain converter crates, each behind a parser_app feature. All are on by default except `hyperliquid` and `zcash`. `hyperliquid` is opt-in for parser_app, http-server and the images (on by default only in parser_cli); `visualsign-zcash` is opt-in everywhere (`--features zcash` on parser_app/http-server/cli, not in the image `CHAIN_FEATURES`)
- **`parser/cli`** — CLI binary with `ChainPlugin` trait for per-chain args/metadata/registration
- **`parser/app`** — Enclave/VM binary using vsock + protobuf IPC (links qos_* modules)
- **`parser/grpc-server`** — tonic gRPC server wrapping parser_app
- **`generated`** — Protobuf codegen output (do not edit; run `make generated`)
- **`codegen`** — tonic_build script that generates protobuf types with serde+borsh derives
- **`integration`** — gRPC integration tests against parser_app

### Key Traits

- **`Transaction`** — Parse from string, identify transaction type
- **`VisualSignConverter<T>`** — Convert a `Transaction` into `SignablePayload`
- **`VisualSignConverterAny`** — Type-erased version for polymorphic registry storage
- **`ChainPlugin`** — CLI-only: register converter + build chain metadata from args
- **`DeterministicOrdering`** — Alphabetical field ordering for stable metadata hashing

### Ethereum-Specific Patterns

- **`VisualizerContext`** — Carries chain_id, sender, contract, calldata, registries; cloned with incremented depth for nested calls
- **`ContractRegistry`** — Maps `(chain_id, Address) → TokenMetadata` for token resolution
- **`LayeredRegistry<T>`** — Composes wallet-provided + compiled-in data
- **Protocol decoders** — Use `sol!` macro for type-safe ABI decoding; follow 4-step pattern: decode params → resolve tokens → format amounts → return field
- **Field builders** (`visualsign::field_builders`) — Always use `create_text_field`, `create_amount_field`, `create_number_field`, `create_address_field`, `create_raw_data_field` instead of constructing field structs directly
- **ASCII only** — Use `>=` not `≥`, `->` not `→` (terminal compatibility)

### Testing Patterns

- Fixture-based snapshot tests: `tests/fixtures/{name}.input` + `{name}.expected` pairs per chain crate
- Integration tests in `integration/tests/` use gRPC client against built binaries
- `test_utils` module in `visualsign` provides shared test helpers
- Place all `use` imports at the top of the test module, not inside individual test functions
- IDL roundtrip tests (`visualsign-solana/tests/surfpool_fuzz.rs`) run offline on every `cargo test`: the roundtrip reads nothing from chain. Only `surfpool_lifecycle` and the manual `surfpool_idl_from_env` start a surfpool mainnet fork; those are `#[ignore]` and require the `surfpool` binary on `$PATH`. The `run_idl_roundtrip`/`run_idl_roundtrip_inner` bodies and the `#[macro_export]`ed `idl_tests!` macro live in `tests/common/mod.rs`, reusable from any test file that does `mod common;`. Run with `HELIUS_API_KEY=<key> cargo test -p visualsign-solana --test surfpool_fuzz -- --ignored --test-threads=1`.
  - Upstream IDLs: the single `idl_tests! { name => CONST, ... }` block in `surfpool_fuzz.rs` references `pub const`s from `solana_parser::solana::embedded_idls`, so IDL contents are baked in at compile time; the macro expands each pair into one plain `#[test]` discoverable by cargo, plus a `const NAMED_IDLS: &[&str]` listing every `CONST` from that same invocation. Adding a new IDL: once it's exposed as a `pub const` upstream in `solana_parser`, add a `name => CONST` pair. `idl_tests_cover_all_program_types` is a plain (non-`#[ignore]`) test asserting `NAMED_IDLS` against `solana_parser::ProgramType::all()`, so a rev bump that adds or removes a program type is caught on every `cargo test`, not just surfpool-labeled CI runs — and because `NAMED_IDLS` comes from the same macro invocation as the tests, deleting a pair can't leave a stale, still-"covered" entry behind.
  - Vsp-local preset IDLs: `build.rs` reflects any `.json` file directly under `src/presets/<name>/` into `pub const PRESET_IDLS: &[(&str, &str, &str)]` (preset dir, IDL file name, IDL JSON; the file doesn't need to share the preset's name — e.g. `jupiter_swap/jupiter_agg_v6.json`); `preset_idls_roundtrip` iterates it automatically, so a preset added via the `solana-add-idl` skill needs no test-file edit. `build.rs` also reflects each IDL's provenance record (`<idl>.provenance.json`, written by the `solana-idl-fetch` workspace tool at `src/tools/solana-idl-fetch`) into `pub const PRESET_IDL_PROVENANCE`, and `preset_idl_provenance_records_match_the_idls` in `src/idl/builtin_programs.rs` enforces that every preset IDL has a record whose `idl_sha256` matches the IDL bytes — an IDL cannot be changed (or added) without its record. See `docs/chains/solana/idl-parsing.mdx` for the record schema and the commands that write each source kind. The tool's on-chain fetch exits 0 when the IDL was fetched, 3 when the program publishes no on-chain IDL, 2 on a usage error (clap's code) and 1 on any other error; new `onchain` records carry `tool: solana-idl-fetch`, older committed ones `tool: scripts/fetch-solana-idl.py` (both accepted).
  - To validate a candidate IDL before it's embedded upstream, set `IDL_FILE=<path>` and run `surfpool_idl_from_env` — it skips gracefully when unset.

### Local Dev Container

A unified Docker container (see `images/parser_app/Containerfile`) bundles parser_app + simulator_enclave + parser_host + Go gateway into a single image for non-TEE local development. Same API as production TDX deployment, only difference is no attestation. REST at `:8080`, gRPC at `:44020`. Build with `make non-oci-docker-images` from repo root.

### Workspace Lint Policy

Workspace-level clippy lints are enforced in `src/Cargo.toml`:

- **`unwrap_used = "deny"`** — Use `?` operator or explicit error handling instead of `.unwrap()`
- **`expect_used = "deny"`** — Same; use `?` or `.ok_or_else(|| ...)?`
- **`panic = "deny"`** — Return `Err(...)` instead of `panic!()`
- **`unsafe_code = "forbid"`** — No `unsafe` blocks

Exceptions: test modules use `#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`. Build scripts allow `unwrap_used`. Some crates have temporary crate-level exemptions with `TODO(#231)` pending cleanup.

### Deploy-Time ABI Trust Posture

Whether the parser honours caller-supplied Ethereum ABI mappings that carry no signature
is a deploy-time choice, not a per-request one. `parser_app` requires exactly one of:

- `--accept-unsigned-abis` — unsigned `abi_mappings` are registered. A signature that
  *is* present must still verify (integrity), but its signer is not checked against an
  allowlist.
- `--accept-signatures-from-pubkey <hex>` (repeatable) — every mapping must be signed
  by one of the given secp256k1 keys; unsigned or otherwise-signed mappings are dropped.

This posture only governs Ethereum `abi_mappings`. Solana `idl_mappings` go through a
separate, unsigned-accepting path unaffected by either flag: unsigned IDLs are always
accepted, and the `VISUALSIGN_SOL_IDL_SIGNERS` env var only allowlists signers for
IDLs that *are* signed.

The flags land in the TVC deployment manifest's `pivotArgs`, so a signer can verify
which posture a deployment runs out of band: `tools/tvc-deploy deploy` emits them for
`parser_app`, and `deploy-pivot` passes any pivot's flags (including
`parser_http_server`'s) after `--`. Represented in code by `visualsign::signing::MetadataTrustPolicy`,
threaded through `parser_app::config::ParserConfig` into
`EthereumVisualSignConverter::with_policy`. `parser_grpc_server` currently hardcodes
accept-unsigned (non-attested dev server); exposing the same flags there is a follow-up.
`parser_cli` runs require-signed against the local dev key it signs its own ABI files with.

### Design Decisions

- **Deterministic serialization everywhere** — BTreeMap for proto maps, `DeterministicOrdering` trait, alphabetical field ordering for stable metadata hashing (borsh encoding)
- **Bounded readers** — File loading capped at 10MB to prevent DoS
- **Type-erased converters** — `VisualSignConverterAny` trait objects for polymorphic registry without generics overhead
- **Feature gates for chains** — Ethereum/Solana gated, extensible to new chains
- **Rust edition 2024** on stable channel 1.97.1
- **`payload_type` names the chain and what is signed** — `<Chain>Tx` when the signature covers a transaction (`SolanaTx`, `EthereumTx`, `NearTx`, `TronTx`; Sui predates the convention and emits `Sui`), `<Chain>Message` when it covers an off-chain message (`SolanaMessage`, `NearMessage`; `EthereumMessage` when `personal_sign` lands). Decide by what the signature covers, not by what the payload carries: a Solana message carrying NEAR Intents is still `SolanaMessage`, and a NEP-413 envelope is `NearMessage` even though it renders intents. Keep one `const` per value in the chain crate instead of string literals at each call site. Nothing in this repo branches on the value, and the enclave treats `TurnkeySignablePayload` as opaque JSON (it checks only the attested digest), but wallet clients may display or match it: adding or renaming a value means updating `docs/wallet-integration/` and `docs/chains/`, and saying so in the PR.
- **Unified hex/`0x` handling** — All hex inputs (raw transactions, signatures, public keys, addresses) decode through `visualsign::encodings`: `decode_hex` (strip + decode), `decode_hex_array::<N>` (strip + decode into a fixed-size `[u8; N]`, for fixed-width public keys and signatures), `strip_hex_prefix`, and `split_hex_prefix`. These accept an optional `0x`/`0X` prefix (case-insensitive). Do not hand-roll prefix stripping or fixed-length checks per chain. Where a prefix is mandatory (e.g. JSON-RPC quantities/data), use `split_hex_prefix` and turn `None` into an error. `decode_hex_array`'s error `Display` is a suffix fragment, so callers wrap it as `format!("Invalid {what} {e}")`. New chains and address parsers reuse these rather than introducing their own prefix rules.
- **Signed free-form text is escaped, never filtered** — A message, memo, token id or other text the signer approves goes through `visualsign::encodings::escape_display_text` before it reaches a field. It percent-encodes everything outside printable ASCII (plus `%` and `\`) as UTF-8 bytes, so distinct texts always display distinctly and the result passes `validate_charset`; `unescape_display_text` inverts it. Don't drop characters or replace them with a marker: `a\nb`, `ab`, `a?b` and `aéb` would then look the same to the signer. Text that arrives as bytes goes through `escape_display_bytes` (inverse `unescape_display_bytes`) on the bytes themselves; never `String::from_utf8_lossy` it first, since that maps distinct invalid sequences to the same U+FFFD. Existing call sites that predate the rule (NEAR `charset_safe` in `actions.rs` and the intents render, Solana `arg_rendering`) still filter and are tracked in [#639](https://github.com/anchorageoss/visualsign-parser/issues/639), so don't copy them.
