---
name: solana-add-idl
description: One-time bootstrap for a new Solana program IDL-based visualizer preset. Fetches the IDL (on-chain or user-provided), dispatches a subagent to scaffold a structurally correct, generic decoder, and registers it via build.rs reflection — no edits to presets/mod.rs or any test file. Does not regenerate an existing preset. Semantic refinement (domain labels, token resolution) is a follow-up workflow.
user-invocable: true
---

# Add Solana IDL Visualizer Preset

You are orchestrating the scaffolding of a new Solana program visualizer preset.

## Scope: bootstrap only

This skill scaffolds a **new** preset from zero to a working, registered, charset-safe
baseline. It is a one-time bootstrap, not a repeatable regenerator: once a preset exists,
it is owned by humans/PRs and may diverge from this skill's output through hand
customization (e.g. program-specific nested rendering). Do **not** re-run this skill over a
preset that already exists — regeneration is destructive to that customization. If the
target `presets/<snake_name>/` directory is already present, stop and tell the user rather
than overwriting it. Program-agnostic improvements belong in `crate::core` (e.g.
`core::arg_rendering`) so every future scaffold inherits them; program-specific work stays
in the individual preset.

## Mode Selection

- **Standard** (`/solana-add-idl`): gather inputs, dispatch one Sonnet subagent to scaffold the preset
- **Compare** (`/solana-add-idl compare`): gather inputs, dispatch Sonnet and Opus subagents in parallel to separate temp dirs, then diff their outputs to surface capability gaps

## Scope: what this skill produces and doesn't produce

This skill scaffolds a **structurally correct, semantically generic** preset.

What you get:

- Binary instruction decoded against the IDL via `parse_instruction_with_idl`
- Each on-chain account paired with its IDL-declared name
- Each instruction argument shown as a `text` field with the raw decoded value
- Auto-registered in `available_visualizers()` and `PRESET_IDLS` by `build.rs` reflection — no edits to `presets/mod.rs` or any test file
- A provenance record (`<idl>.provenance.json`) next to the IDL, saying where the IDL came from — written by the fetch script or one of its `--record-*` modes; the `builtin_programs.rs` provenance test refuses an IDL without a matching record
- Crash-safety auto-covered by `tests/fuzz_idl_parsing.rs` (proptest, generative), `fuzz/fuzz_targets/` (cargo-fuzz, generative), and `tests/surfpool_fuzz.rs::preset_idls_roundtrip` (reflective, runs on every `cargo test`)

What it deliberately does **not** produce:

- Domain-specific labels — e.g. `"Swap 1.5 USDC for 0.001 SOL"` rather than `in_token=Pubkey(...), amount_in=1500000, ...`
- Token metadata resolution (mint decimals, symbol lookups) — amounts render as raw integers
- Per-instruction display logic — every instruction goes through the same generic path
- Cross-instruction correlation (e.g. CPI inner-instruction handling)
- Account-role disambiguation beyond IDL parameter names
- Semantic correctness assertions in `tests/semantic_pipeline.rs` — those are program-specific and hand-written

The skill's output is the equivalent of a typed-decoder dump: correct, but not yet wallet-readable.

For a **fully semantic** preset to model after, read `src/chain_parsers/visualsign-solana/src/presets/jupiter_swap/mod.rs`. It hand-rolls a `JupiterSwapInstruction` enum, resolves token metadata via `get_token_info`, and formats each variant through `format_jupiter_swap_instruction` into a single human-readable line (e.g. `"Jupiter Swap: From 1.5 USDC To 0.001 SOL (slippage: 50bps)"`). That's the destination; this skill produces the starting point.

Semantic refinement is intended as a separate workflow (planned: `solana-refine-idl-preset` skill). Until that exists, contributors who want wallet-readable output extend the generated `mod.rs` by hand using `jupiter_swap` as the reference. See **Step 8: What's next** at the end of this skill.

## Step 1: Gather Information

Ask the user for:
1. **Program address** (base58 Solana program ID)
2. **Human-readable name** (e.g. "Squads Multisig", "Marinade Finance", "Jupiter Swap")
3. **VisualizerKind** — one of: `Dex`, `Lending`, `StakingPools`, `Payments`
4. **Subtitle** (optional) — the short label shown under the instruction title in the preview layout. Default is empty (corpus-wide convention for IDL presets); ask the user if they want a custom string.

Derive from the human name:
- `snake_name`: lowercase with underscores (e.g. `marinade_finance`)
- `PascalName`: PascalCase (e.g. `MarinadeFinance`)
- `SCREAMING_SNAKE`: uppercase with underscores (e.g. `MARINADE_FINANCE`)
- `display_name`: human name as-is
- `subtitle_text`: the user-provided subtitle, or `String::new()` if none given

## Step 2: Dispatch

### Standard mode

Dispatch one Agent with **`model: "sonnet"`**, substituting gathered values into the implementation prompt below.

### Compare mode

Dispatch two Agents **in parallel** — one with `model: "sonnet"`, one with `model: "opus"`. Give each a different output directory:

- Sonnet writes to: `/tmp/solana-add-idl-compare/sonnet/`
- Opus writes to: `/tmp/solana-add-idl-compare/opus/`

Both receive the same implementation prompt (below), with only the output directory differing.

After both complete, diff the two output directories:

```bash
diff -ru /tmp/solana-add-idl-compare/sonnet/ /tmp/solana-add-idl-compare/opus/
```

Present the diff to the user and summarize: what did Opus add or do differently? Are any of those patterns general enough to encode in this skill's instructions?

## Step 3: Roundtrip and surfpool validation

The new preset's IDL is covered by `preset_idls_roundtrip`, which auto-discovers it via `PRESET_IDLS` (see Step D) and runs offline on every `cargo test`, so the regular CI job already exercises it: no label or test-file edit needed. It builds a synthetic transaction from the IDL; it does not use live chain data.

To also check the IDL against a surfpool mainnet fork, add the `surfpool` label to trigger `.github/workflows/surfpool-solana.yml`, which runs `cargo test -p visualsign-solana --test surfpool_fuzz -- --ignored --test-threads=1`. A failure fails the job and adds a `test:surfpool-failure` label. The job only fires on non-fork PRs (secrets required for `HELIUS_API_KEY`).

```bash
gh pr edit <PR_NUMBER> --add-label surfpool
```

If adding the label requires repo permissions you don't have, request it via comment instead:

```bash
gh pr comment <PR_NUMBER> --body "Please add the \`surfpool\` label to trigger the live fuzz CI job for the new preset."
```

---

## Implementation Prompt (for subagents)

```
You are scaffolding a Solana program visualizer preset from an Anchor IDL.

## Inputs

- Program address: {PROGRAM_ID}
- snake_name: {snake_name}
- PascalName: {PascalName}
- SCREAMING_SNAKE: {SCREAMING_SNAKE}
- display_name: {display_name}
- VisualizerKind: {VisualizerKind}
- subtitle_text: {subtitle_text}   ← custom subtitle string, or empty for the corpus default
- Output directory: {OUTPUT_DIR}   ← for compare mode; omit in standard mode (write to repo)

## Step A: Fetch the IDL

### Preferred: the repo tool (no Anchor CLI needed)
```bash
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- {PROGRAM_ID} --out /tmp/{PROGRAM_ID}.json
# refreshing an existing preset: summarize what changed against the committed IDL
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- {PROGRAM_ID} --compare src/chain_parsers/visualsign-solana/src/presets/<preset>/<idl>.json > /dev/null
```
Exit code 3 means the program publishes no on-chain IDL; fall back to Option C. (Exit code 2 is a usage error, 1 any other failure.) The same fetch runs in CI as the "Solana: fetch on-chain IDL" workflow (`.github/workflows/solana-idl-fetch.yml`, manual dispatch or `workflow_call`), which uploads the IDL and its provenance record as an artifact.

### Option A: Local Anchor CLI
```bash
anchor idl fetch {PROGRAM_ID} --provider.cluster mainnet
```

### Option B: Docker container
```bash
docker images -q anchor-cli | grep -q . || \
  docker build --platform linux/amd64 -t anchor-cli -f images/anchor-cli/Containerfile images/anchor-cli
docker run --rm --platform linux/amd64 anchor-cli idl fetch {PROGRAM_ID} --provider.cluster mainnet
```

The image ships the pinned Anchor release binary (see `.github/anchor.env`);
no source build and no Solana CLI are involved. Upstream ships only an x86_64
Linux binary, so the image is `linux/amd64`; on arm64 hosts (Apple silicon)
the `--platform` flags run it under emulation.

### Option C: User-provided
If both fail, ask the user for the IDL (file path, URL, or pasted JSON).

Save to: `{OUTPUT_DIR}src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.json`

The IDL **must** have an `instructions` array. Stop and report if missing.

## Step A2: Record where the IDL came from

Every preset IDL needs a provenance record next to it: `{snake_name}.provenance.json`.
A Rust test (`preset_idl_provenance_records_match_the_idls` in
`src/idl/builtin_programs.rs`) refuses an IDL whose record is missing or hashes
different bytes, so this step is mandatory, not optional. Write the record with
one of the four modes of the `solana-idl-fetch` workspace tool (see
`docs/chains/solana/idl-parsing.mdx` for the schema):

```bash
# the IDL came from the on-chain fetch above
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- {PROGRAM_ID} \
  --out src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.json \
  --provenance src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.provenance.json

# the IDL came from a public repo at a known commit (no network)
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-repo <https-url> --commit <full-40-hex-sha> \
  --path <idl-path-in-that-repo> \
  --idl src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.json --program-id {PROGRAM_ID}

# the IDL was supplied out of band by a named party (no network)
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-issuer '<who supplied it>' --notes '<context>' \
  --idl src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.json --program-id {PROGRAM_ID}

# the origin can't be established (no network); keeps the gap visible
cargo run --manifest-path src/Cargo.toml --locked --release -q -p solana-idl-fetch -- --record-unknown '<why not>' \
  --idl src/chain_parsers/visualsign-solana/src/presets/{snake_name}/{snake_name}.json --program-id {PROGRAM_ID}
```

The record modes hash the existing IDL file and never modify it. The on-chain
mode rewrites the IDL together with its record, which is also how you refresh
a preset whose IDL changed on chain.

## Step B: Scaffold config.rs

```rust
use super::{SCREAMING_SNAKE}_PROGRAM_ID;
use crate::core::{SolanaIntegrationConfig, SolanaIntegrationConfigData};
use std::collections::BTreeMap;

pub struct {PascalName}Config;

impl SolanaIntegrationConfig for {PascalName}Config {
    fn new() -> Self { Self }

    fn data(&self) -> &SolanaIntegrationConfigData {
        static DATA: std::sync::OnceLock<SolanaIntegrationConfigData> = std::sync::OnceLock::new();
        DATA.get_or_init(|| {
            let mut programs = BTreeMap::new();
            let mut instructions = BTreeMap::new();
            instructions.insert("*", vec!["*"]);
            programs.insert({SCREAMING_SNAKE}_PROGRAM_ID, instructions);
            SolanaIntegrationConfigData { programs }
        })
    }
}
```

## Step C: Scaffold mod.rs

Use `src/chain_parsers/visualsign-solana/src/presets/dflow_aggregator/mod.rs` as the
structural template. Make these substitutions:
- `DflowAggregator` / `dflow_aggregator` / `DFLOW_AGGREGATOR` → appropriate casing
- Program ID string → {PROGRAM_ID}
- `"DFlow Aggregator"` display strings → the constant `{SCREAMING_SNAKE}_DISPLAY_NAME` (define it once as `const {SCREAMING_SNAKE}_DISPLAY_NAME: &str = "{display_name}";`)
- `include_str!("dflow_aggregator.json")` → `include_str!("{snake_name}.json")`
- `kind()` → returns `{VisualizerKind}("{display_name}")`

**Account resolution** — use `InstructionView`, not `resolve_accounts()`:
```rust
let view = InstructionView::from_context(context);
let data = context.data();
```

`InstructionView::from_context` is infallible and degrades gracefully on v0+ALT
transactions (unresolvable account indices become empty strings rather than
aborting). `context.resolve_accounts()?` aborts on those — do not use it for IDL
presets. Use `view.program_id` for the program ID string and `view.accounts` (a
`Vec<String>`) wherever account pubkeys are needed. Inner helpers take
`accounts: &[String]`.

**Subtitle** — in the `preview_layout` construction, set the subtitle field from
`subtitle_text`. The default is the empty corpus convention; a custom string is used only
if the user supplied one:
```rust
// custom subtitle:
subtitle: Some(SignablePayloadFieldTextV2 { text: "{subtitle_text}".to_string() }),
// default (no subtitle given):
subtitle: Some(SignablePayloadFieldTextV2 { text: String::new() }),
```

**Required imports** (at top of module, NOT inside functions):
```rust
use crate::core::{
    format_arg_value, InstructionView, InstructionVisualizer, SolanaIntegrationConfig,
    VisualizerContext, VisualizerKind,
};
use config::{PascalName}Config;
use solana_parser::{
    Idl, SolanaParsedInstructionData, decode_idl_data, parse_instruction_with_idl,
};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use visualsign::errors::VisualSignError;
use visualsign::field_builders::{create_raw_data_field, create_text_field};
use visualsign::{
    AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
    SignablePayloadFieldListLayout, SignablePayloadFieldPreviewLayout, SignablePayloadFieldTextV2,
};
```

`BTreeMap` (not `HashMap`) — keeps named-account order deterministic.

**Naming accounts** — build the name-to-address map with
`crate::core::name_idl_accounts` (see `src/core/idl_accounts.rs`), never by
zipping the instruction's accounts with the instruction's top-level IDL
accounts. Anchor IDLs can nest a group of accounts inside one instruction
entry (a composite `Accounts` struct used as a field) whose members the
transaction lists inline, so a group shifts every positional pairing after it
onto the wrong address. The helper flattens groups (members are named
`group.member`), pairs by position, and returns the accounts the IDL does not
name as `remaining` — render those with `crate::core::remaining_account_label`
("Remaining Account N").

### Arg rendering: import from crate::core

`format_arg_value` is already included via the import above. Do **not** copy the
function body into the preset — the implementation lives in
`src/chain_parsers/visualsign-solana/src/core/arg_rendering.rs`.

It enforces two constraints that apply to every program:

**Constraint 1 — charset safety.** `SignablePayload::validate_charset` rejects `"`
and `\`. Compact JSON of any object emits `\"` for keys and fails validation.
`format_arg_value` never emits `"` or `\`.

**Constraint 2 — field explosion.** A `[u8; 32]` seed or 76-byte opaque ID would
produce 32 or 76 per-byte fields if recursed into. `format_arg_value` collapses
all-byte arrays into a single `0x`-prefixed hex string.

Use it in `build_parsed_fields` for every program-call arg:
```rust
for (key, value) in &parsed.program_call_args {
    condensed_fields.push(create_text_field(key, &format_arg_value(value))?);
}
// same in expanded_fields
```

For raw-data fields, pass `None` as the second arg of `create_raw_data_field`
unless you already have a precomputed hex string to reuse. For a byte-blob arg
that needs its own encoding beyond what `format_arg_value` gives you, add an
`append_raw_data` helper — see `kamino_vault` or `drift` for the pattern.

### Surface the discriminator (required convention)

`build_parsed_fields` must include the instruction discriminator in the expanded
view of every instruction it decodes, not only in a fallback arm:
```rust
expanded_fields.push(create_text_field("Discriminator", &parsed.discriminator)?);
```

`src/chain_parsers/visualsign-solana/src/preset_conventions.rs` enforces this. For
every preset with an IDL JSON it renders each IDL instruction (discriminator plus
zeroed args) through the preset's visualizer and fails if any result lacks a
`"Discriminator"` field, or if an instruction can't be built or rendered. A
preset without an IDL JSON must be listed in that file's `NON_IDL_PRESETS` with a
reason. `GRANDFATHERED` holds the two older Anchor presets (`jupiter_swap`,
`orca_whirlpool`) that don't surface the field yet; do not add a new preset there.

### Required tests

```rust
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn test_{snake_name}_idl_loads() { /* IDL loads and has instructions */ }

    #[test]
    fn test_{snake_name}_idl_has_discriminators() {
        // IdlInstruction.discriminator is Option<Vec<u8>>
        let idl_json = include_str!("{snake_name}.json");
        let idl: Idl = serde_json::from_str(idl_json).unwrap();
        for ix in &idl.instructions {
            let len = ix.discriminator.as_ref().map(Vec::len).unwrap_or(0);
            assert_eq!(len, 8, "instruction {} missing 8-byte discriminator", ix.name);
        }
    }
}
```

Crash-safety against unknown discriminators / short data does **not** need its
own test here — it's already covered by `tests/fuzz_idl_parsing.rs` (proptest,
generative) and `tests/surfpool_fuzz.rs::preset_idls_roundtrip` (auto-iterates
every preset IDL, see Step D). Do not duplicate those assertions in the
preset's own test module.

## Step D: Registration and test coverage

No manual registration needed. `build.rs` auto-discovers `{PascalName}Visualizer`
from any directory under `src/presets/` — do not edit `presets/mod.rs`, it is
generated. Because Step A saved an IDL JSON at `{snake_name}/{snake_name}.json`,
`build.rs` also adds an entry to `pub const PRESET_IDLS: &[(&str, &str, &str)]`
(preset dir, IDL file name, IDL JSON), which
`tests/surfpool_fuzz.rs::preset_idls_roundtrip` iterates automatically on every
`cargo test` (decode IDL → build synthetic tx from the first
instruction's discriminator → convert → assert non-empty payload). The Step A2
provenance record is picked up the same way (`PRESET_IDL_PROVENANCE`) and
checked by the `builtin_programs.rs` provenance test. No test-file
edit needed for any of these mechanisms.

This only covers crash-safety, not semantic correctness — the auto-roundtrip
asserts the converter doesn't crash, not that the displayed fields read
correctly. If the preset needs CI-level semantic guarantees (specific label
text, amount formatting, fixture-based snapshot expectations), add a
hand-written test in `tests/semantic_pipeline.rs` modelled after the existing
`RAYDIUM_IDL` / `ORCA_IDL` blocks. Otherwise, ship as-is — semantic refinement
is a separate workflow (see Step 8, after this prompt).

## Step E: Code Quality

- `use` statements at top of module, never inside functions
- Inline format strings: `format!("{variable}")` not `format!("{}", variable)`
- ASCII only in user-visible strings: `>=` not `≥`, `->` not `→`
- Rust edition 2024 on nightly

## Step F: Verify

```bash
cargo fmt -p visualsign-solana
cargo clippy -p visualsign-solana --all-targets -- -D warnings
cargo clippy -p visualsign-solana --features diagnostics --all-targets -- -D warnings
cargo test -p visualsign-solana
cargo test -p visualsign-solana --features diagnostics
make -C src test
```

Confirm `PRESET_IDLS` picked up the new IDL:
```bash
cargo build -p visualsign-solana
grep -- '"{snake_name}"' src/target/debug/build/visualsign-solana-*/out/preset_idls.rs
```
If the grep finds nothing, the IDL JSON is at the wrong path — `build.rs` looks
for exactly `src/presets/{snake_name}/{snake_name}.json`.

Both feature configurations must pass. Report any failures before marking done.

`cargo test -p visualsign-solana` runs the `preset_conventions` gate. If it lists
your preset under "decode instructions without a \"Discriminator\" field", add
the `create_text_field("Discriminator", ...)` line from Step C rather than
exempting the preset.
```

---

## Improving this skill

The skill file is the artifact; generated preset files are only evidence it works. Two non-destructive loops surface where the skill needs work — both regenerate into a scratch directory and **never overwrite a committed preset** (see Scope: bootstrap only).

### Loop 1 — corpus diff (does the skill still reproduce known-good presets?)

Regenerate an existing preset into a scratch dir (the same way compare mode writes to `/tmp`), then diff against the committed version:

```bash
git diff --no-index \
  src/chain_parsers/visualsign-solana/src/presets/{snake_name}/mod.rs \
  /tmp/solana-add-idl-regen/{snake_name}/mod.rs
```

Look for:

- **Structural regressions**: fields missing from condensed or expanded, fallback path removed, IDL caching changed from `OnceLock` to per-call
- **Behaviour changes**: field labels renamed, subtitle content changed, extra accounts dropped or added
- **Improvements**: the generated output may be strictly better than the committed version (e.g. added `Remaining Account N` handling) — call these out; they validate the skill is producing higher-quality output than the predecessor

It is an iterative loop, not a one-shot pass:

```
regenerate to scratch -> diff vs committed
  -> finding? -> fix the SKILL (not the preset) -> repeat
    -> clean -> done
```

Per finding, name the specific step or template section affected (e.g. "Step C", "config.rs template", "Required imports"), fix it in the skill, and re-regenerate to confirm clean output. **The skill is the artifact**: if regenerated output needed a manual tweak to compile or pass tests, that tweak belongs in the skill, not in a committed preset. Do not commit the regenerated preset over the existing one.

### Loop 2 — model compare

Compare mode (above) regenerates with Sonnet and Opus into separate scratch dirs and diffs them to surface model capability gaps. Encode any general pattern Opus produces back into this skill so Sonnet reproduces it.

## Step 8: What's next — semantic refinement (optional, follow-up)

Your preset compiles, registers, and survives a roundtrip. A wallet user signing one of these transactions will, however, see raw arg names and integer values, not a recognizable summary. The skill's scope ends here.

If the program's user actions match a family catalogued in the `solana-add-preset` skill (today: receipt tokens -- vaults, backed tokens, liquid staking with a request/claim exit -- and governance votes), use that skill instead: the preset becomes a profile on a shared renderer. Otherwise, to make the preset wallet-readable, three options:

1. **Ship as-is.** For low-traffic programs or where structural display is enough, this is acceptable — the new preset is strictly better than the `unknown_program` fallback.

2. **Hand-extend the generated `mod.rs`**, modelled after `presets/jupiter_swap/mod.rs`. The patterns to copy:
   - Replace the wildcard `"*": ["*"]` in `config.rs` with explicit instruction names so each instruction can be dispatched separately.
   - Introduce a `{PascalName}Instruction` enum with one variant per IDL instruction you care about. See `JupiterSwapInstruction` for the shape (named fields like `in_token`, `out_token`, `slippage_bps`).
   - Add a `parse_{snake_name}_instruction` helper that dispatches on the 8-byte discriminator and decodes args into the enum.
   - Add a `format_{snake_name}_instruction` helper that turns the enum into a human string. Use `get_token_info` from `crate::utils` to resolve mint decimals and symbols for amount fields.
   - Replace generic `create_text_field` calls with semantic ones — `create_amount_field` for token quantities, `create_address_field` for accounts you want clickable in the UI.
   - Add a fixture test in `tests/semantic_pipeline.rs` asserting the formatted output for one or two real on-chain transactions.

3. **Wait for `solana-refine-idl-preset`** — a planned follow-up skill that automates the structural-to-semantic transition. Tracked as future work; not yet available.

Until option 3 exists, option 2 is the path. The structural decoder this skill produced is the scaffolding the semantic layer goes on top of, not a replacement for it.
