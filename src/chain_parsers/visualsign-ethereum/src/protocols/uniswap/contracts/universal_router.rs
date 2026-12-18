use alloy_primitives::{Address, Bytes, U256};
use alloy_sol_types::{SolCall as _, SolType, SolValue, sol};
use chrono::{TimeZone, Utc};
use num_enum::TryFromPrimitive;
use visualsign::{SignablePayloadField, SignablePayloadFieldCommon, SignablePayloadFieldTextV2};

use crate::protocols::uniswap::config::{COMMAND_TYPE_MASK_7_BIT, RouterVersion, UniswapConfig};
use crate::protocols::uniswap::contracts::permit2::Permit2Visualizer;
use crate::registry::{ContractRegistry, ContractType};
use crate::visualizer::CalldataVisualizer;

// Uniswap Universal Router interface definitions
//
// Official Documentation:
// - Technical Reference: https://docs.uniswap.org/contracts/universal-router/technical-reference
// - Contract Source: https://github.com/Uniswap/universal-router/blob/main/contracts/interfaces/IUniversalRouter.sol
//
// The Universal Router supports function overloading with two execute variants:
// 1. execute(bytes,bytes[],uint256) - with deadline parameter for time-bound execution
// 2. execute(bytes,bytes[]) - without deadline for flexible execution
//
// Each function gets a unique 4-byte selector based on its signature.
sol! {
    interface IUniversalRouter {
        /// @notice Executes encoded commands along with provided inputs. Reverts if deadline has expired.
        /// @param commands A set of concatenated commands, each 1 byte in length
        /// @param inputs An array of byte strings containing abi encoded inputs for each command
        /// @param deadline The deadline by which the transaction must be executed
        function execute(bytes calldata commands, bytes[] calldata inputs, uint256 deadline) external payable;

        /// @notice Executes encoded commands along with provided inputs (no deadline check)
        /// @param commands A set of concatenated commands, each 1 byte in length
        /// @param inputs An array of byte strings containing abi encoded inputs for each command
        function execute(bytes calldata commands, bytes[] calldata inputs) external payable;
    }
}

// Command parameter structures
//
// These structs define the ABI-encoded parameters for each command type.
// Reference: https://docs.uniswap.org/contracts/universal-router/technical-reference
// Source: https://github.com/Uniswap/universal-router/blob/main/contracts/modules/uniswap/v3/V3SwapRouter.sol
sol! {
    /// Parameters for V3_SWAP_EXACT_IN command
    struct V3SwapExactInputParams {
        address recipient;
        uint256 amountIn;
        uint256 amountOutMinimum;
        bytes path;
        bool payerIsUser;
    }

    /// Parameters for V3_SWAP_EXACT_OUT command
    struct V3SwapExactOutputParams {
        address recipient;
        uint256 amountOut;
        uint256 amountInMaximum;
        bytes path;
        bool payerIsUser;
    }

    /// Parameters for PAY_PORTION command
    struct PayPortionParams {
        address token;
        address recipient;
        uint256 bips;
    }

    /// Parameters for UNWRAP_WETH command
    struct UnwrapWethParams {
        address recipient;
        uint256 amountMinimum;
    }

    /// Parameters for V2_SWAP_EXACT_IN command
    /// Source: https://github.com/Uniswap/universal-router/blob/main/contracts/modules/uniswap/v2/V2SwapRouter.sol
    /// function v2SwapExactInput(address recipient, uint256 amountIn, uint256 amountOutMinimum, address[] calldata path, address payer)
    struct V2SwapExactInputParams {
        address recipient;
        uint256 amountIn;
        uint256 amountOutMinimum;
        address[] path;
        address payer;
    }

    /// Parameters for V2_SWAP_EXACT_OUT command
    struct V2SwapExactOutputParams {
        uint256 amountOut;
        uint256 amountInMaximum;
        address[] path;
        address recipient;
    }

    /// Parameters for WRAP_ETH command
    /// Source: https://github.com/Uniswap/universal-router/blob/v1.2.2/contracts/base/Dispatcher.sol
    /// (same ABI through 2.2.0, e.g. https://github.com/Uniswap/universal-router/blob/2.1.1/contracts/base/Dispatcher.sol)
    /// (address recipient, uint256 amountMin) = abi.decode(inputs, (address, uint256));
    struct WrapEthParams {
        address recipient;
        uint256 amountMin;
    }

    /// Parameters for SWEEP command
    /// Source: https://github.com/Uniswap/universal-router/blob/v1.2.2/contracts/base/Dispatcher.sol
    /// (same ABI through 2.2.0, e.g. https://github.com/Uniswap/universal-router/blob/2.1.1/contracts/base/Dispatcher.sol)
    /// (address token, address recipient, uint256 amountMin) = abi.decode(inputs, (address, address, uint256));
    struct SweepParams {
        address token;
        address recipient;
        uint256 amountMinimum;
    }

    /// Parameters for TRANSFER command
    /// Source: https://github.com/Uniswap/universal-router/blob/v1.2.2/contracts/base/Dispatcher.sol
    /// (same ABI through 2.2.0, e.g. https://github.com/Uniswap/universal-router/blob/2.1.1/contracts/base/Dispatcher.sol)
    /// (address token, address recipient, uint256 value) = abi.decode(inputs, (address, address, uint256));
    struct TransferParams {
        address token;
        address recipient;
        uint256 value;
    }

    /// Parameters for PERMIT2_TRANSFER_FROM command
    /// Source: https://github.com/Uniswap/universal-router/blob/v1.2.2/contracts/base/Dispatcher.sol
    /// (same ABI through 2.2.0, e.g. https://github.com/Uniswap/universal-router/blob/2.1.1/contracts/base/Dispatcher.sol)
    /// (address token, address recipient, uint160 amount) = abi.decode(inputs, (address, address, uint160));
    struct Permit2TransferFromParams {
        address token;
        address recipient;
        uint160 amount;
    }

    /// Parameters for PERMIT2_PERMIT command
    struct PermitDetails {
        address token;
        uint160 amount;
        uint48 expiration;
        uint48 nonce;
    }

    struct PermitSingle {
        PermitDetails details;
        address spender;
        uint256 sigDeadline;
    }

    struct Permit2PermitParams {
        PermitSingle permitSingle;
        bytes signature;
    }
}

// Command IDs for Universal Router
//
// Reference: https://docs.uniswap.org/contracts/universal-router/technical-reference
// Source: https://github.com/Uniswap/universal-router/blob/main/contracts/libraries/Commands.sol
//
// Commands are encoded as single bytes and define the operation to execute.
// The Universal Router processes these commands sequentially.
#[derive(Copy, Clone, Debug, Eq, PartialEq, TryFromPrimitive)]
#[repr(u8)]
pub enum Command {
    V3SwapExactIn = 0x00,
    V3SwapExactOut = 0x01,
    Permit2TransferFrom = 0x02,
    Permit2PermitBatch = 0x03,
    Sweep = 0x04,
    Transfer = 0x05,
    PayPortion = 0x06,

    V2SwapExactIn = 0x08,
    V2SwapExactOut = 0x09,
    Permit2Permit = 0x0a,
    WrapEth = 0x0b,
    UnwrapWeth = 0x0c,
    Permit2TransferFromBatch = 0x0d,
    BalanceCheckErc20 = 0x0e,

    V4Swap = 0x10,
    V3PositionManagerPermit = 0x11,
    V3PositionManagerCall = 0x12,
    V4InitializePool = 0x13,
    V4PositionManagerCall = 0x14,

    ExecuteSubPlan = 0x21,

    /// Exists on V2.1.1 and V2.2.0 routers only, whose mask keeps bit 6.
    AcrossV4DepositV3 = 0x40,
}

/// `FLAG_ALLOW_REVERT` in a command byte: the command may fail without
/// reverting the whole `execute` call.
const FLAG_ALLOW_REVERT: u8 = 0x80;

/// Mask used when the router is not known. It keeps bit 6, so a byte of
/// `0x40` and up is never shown as a different, lower command. Bytes `0x41` to
/// `0x7f` are unknown under this mask. [`is_not_a_command_of`] also shows `0x40`
/// as unknown, since only V2.1.1 and V2.2.0 routers have it, and `0x10` to
/// `0x14`, since the command set of V1.2 routers differs there.
const DEFAULT_COMMAND_TYPE_MASK: u8 = COMMAND_TYPE_MASK_7_BIT;

/// True when `cmd` is not what the router of `version` runs for that type.
///
/// With no version known, `0x10` to `0x14` and `0x40` are the only types the
/// parser would otherwise name. Bytes `0x41` to `0x7f` are already unknown
/// under the 7-bit default mask.
/// - The types `0x10` to `0x14` are other commands on V1.2 routers (SEAPORT_V1_5,
///   LOOKS_RARE_V2, NFTX, CRYPTOPUNKS) or none. They are the V4 and
///   position-manager commands the [`Command`] enum names on V2.0 and later only.
/// - `ACROSS_V4_DEPOSIT_V3` exists on V2.1.1 and V2.2.0 routers only.
///
/// Such types are shown as unknown, with their input.
fn is_not_a_command_of(version: Option<RouterVersion>, cmd: Command) -> bool {
    match cmd {
        Command::AcrossV4DepositV3 => {
            !matches!(version, Some(RouterVersion::V2_1_1 | RouterVersion::V2_2_0))
        }
        Command::V4Swap
        | Command::V3PositionManagerPermit
        | Command::V3PositionManagerCall
        | Command::V4InitializePool
        | Command::V4PositionManagerCall => version.is_none_or(|v| v == RouterVersion::V1_2),
        _ => false,
    }
}

/// One command byte of an `execute` call, as the on-chain dispatcher reads it.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct MappedCommand {
    /// Position of the byte in `commands`, which is also its index in `inputs`.
    raw_index: usize,
    /// The command type (`byte & COMMAND_TYPE_MASK`), or `None` when it is not a known [`Command`].
    command: Option<Command>,
    /// The command type bits, kept for display when `command` is `None`.
    type_bits: u8,
    allow_revert: bool,
}

impl MappedCommand {
    /// Name shown for the command, with the allow-revert marker when set.
    fn label(&self) -> String {
        let name = match self.command {
            Some(cmd) => format!("{cmd:?}"),
            None => format!("Unknown command 0x{:02x}", self.type_bits),
        };
        if self.allow_revert {
            format!("{name} (allow revert)")
        } else {
            name
        }
    }
}

/// Maps every raw command byte to a [`MappedCommand`].
///
/// The dispatcher masks each byte with the router's `COMMAND_TYPE_MASK`
/// (`0x3f` or `0x7f`, depending on the deployed version) and reads
/// `FLAG_ALLOW_REVERT` from bit 7, so both are decoded here. No byte is
/// dropped, and `raw_index` is the position the Universal Router uses to
/// index into the `inputs` array (`dispatch(commands[i], inputs[i])`).
fn map_commands(raw: &[u8], version: Option<RouterVersion>) -> Vec<MappedCommand> {
    let type_mask = version.map_or(DEFAULT_COMMAND_TYPE_MASK, RouterVersion::command_type_mask);
    raw.iter()
        .enumerate()
        .map(|(raw_index, &b)| {
            let type_bits = b & type_mask;
            MappedCommand {
                raw_index,
                command: Command::try_from(type_bits)
                    .ok()
                    .filter(|cmd| !is_not_a_command_of(version, *cmd)),
                type_bits,
                allow_revert: b & FLAG_ALLOW_REVERT != 0,
            }
        })
        .collect()
}

/// Visualizer for Uniswap Universal Router
///
/// Handles the `execute` function from IUniversalRouter interface:
/// <https://github.com/Uniswap/universal-router/blob/dev/contracts/interfaces/IUniversalRouter.sol>
pub struct UniversalRouterVisualizer {}

impl UniversalRouterVisualizer {
    /// Visualizes Uniswap Universal Router Execute commands
    ///
    /// # Arguments
    /// * `input` - The calldata bytes
    /// * `chain_id` - The chain ID for registry lookups
    /// * `registry` - Optional registry for resolving token symbols
    pub fn visualize_tx_commands(
        &self,
        input: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> Option<SignablePayloadField> {
        self.visualize_tx_commands_for_router(input, chain_id, None, registry)
    }

    /// Like [`Self::visualize_tx_commands`], but reads command bytes with the
    /// `COMMAND_TYPE_MASK` of the router at `router`. An unregistered or
    /// absent router gets the 7-bit mask, and `0x10` to `0x14` and `0x40` are
    /// shown as unknown.
    pub(crate) fn visualize_tx_commands_for_router(
        &self,
        input: &[u8],
        chain_id: u64,
        router: Option<Address>,
        registry: Option<&ContractRegistry>,
    ) -> Option<SignablePayloadField> {
        if input.len() < 4 {
            return None;
        }
        let version = router.and_then(|r| UniswapConfig::universal_router_version(chain_id, r));

        // Try decoding with deadline first (3-parameter version)
        if let Ok(call) = IUniversalRouter::execute_0Call::abi_decode(input) {
            let deadline_val: i64 = match call.deadline.try_into() {
                Ok(val) => val,
                Err(_) => return None,
            };
            let deadline = if deadline_val > 0 {
                Utc.timestamp_opt(deadline_val, 0)
                    .single()
                    .map(|dt| dt.to_string())
            } else {
                None
            };
            return Self::visualize_commands(
                &call.commands.0,
                &call.inputs,
                deadline,
                chain_id,
                version,
                registry,
            );
        }

        // Try decoding without deadline (2-parameter version)
        if let Ok(call) = IUniversalRouter::execute_1Call::abi_decode(input) {
            return Self::visualize_commands(
                &call.commands.0,
                &call.inputs,
                None,
                chain_id,
                version,
                registry,
            );
        }

        None
    }

    /// Helper function to visualize commands (shared by both execute variants)
    fn visualize_commands(
        commands: &[u8],
        inputs: &[alloy_primitives::Bytes],
        deadline: Option<String>,
        chain_id: u64,
        version: Option<RouterVersion>,
        registry: Option<&ContractRegistry>,
    ) -> Option<SignablePayloadField> {
        let mapped = map_commands(commands, version);
        // Display-only view of the command names for the fallback text.
        let command_labels: Vec<String> = mapped.iter().map(MappedCommand::label).collect();
        let mut detail_fields = Vec::new();

        for (display_idx, entry) in mapped.iter().enumerate() {
            // Pair with `inputs[raw_index]`. The Universal Router's Solidity
            // dispatcher calls `dispatch(commands[i], inputs[i])` indexed by
            // raw command position, and no command byte is dropped here, so
            // every command keeps its own slot in `inputs`.
            let input_bytes = inputs.get(entry.raw_index).map(|b| &b.0[..]);

            // A command type this visualizer does not know is shown, not skipped.
            let Some(cmd) = &entry.command else {
                let input_text = match input_bytes {
                    Some(bytes) => format!("Input: 0x{}", hex::encode(bytes)),
                    None => "Input: None".to_string(),
                };
                detail_fields.push(SignablePayloadField::PreviewLayout {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{} {input_text}", entry.label()),
                        label: format!("Command {}", display_idx + 1),
                    },
                    preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                        title: Some(visualsign::SignablePayloadFieldTextV2 {
                            text: entry.label(),
                        }),
                        subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text: input_text }),
                        condensed: None,
                        expanded: None,
                    },
                });
                continue;
            };

            // Decode command-specific parameters
            let field = if let Some(bytes) = input_bytes {
                match cmd {
                    Command::V3SwapExactIn => {
                        Self::decode_v3_swap_exact_in(bytes, chain_id, registry)
                    }
                    Command::V3SwapExactOut => {
                        Self::decode_v3_swap_exact_out(bytes, chain_id, registry)
                    }
                    Command::V2SwapExactIn => {
                        Self::decode_v2_swap_exact_in(bytes, chain_id, registry)
                    }
                    Command::V2SwapExactOut => {
                        Self::decode_v2_swap_exact_out(bytes, chain_id, registry)
                    }
                    Command::PayPortion => Self::decode_pay_portion(bytes, chain_id, registry),
                    Command::WrapEth => Self::decode_wrap_eth(bytes, chain_id, registry),
                    Command::UnwrapWeth => Self::decode_unwrap_weth(bytes, chain_id, registry),
                    Command::Sweep => Self::decode_sweep(bytes, chain_id, registry),
                    Command::Transfer => Self::decode_transfer(bytes, chain_id, registry),
                    Command::Permit2TransferFrom => {
                        Self::decode_permit2_transfer_from(bytes, chain_id, registry)
                    }
                    Command::Permit2Permit => {
                        Self::decode_permit2_permit(bytes, chain_id, registry)
                    }
                    _ => {
                        // For unimplemented commands, show hex
                        let input_hex = format!("0x{}", hex::encode(bytes));
                        SignablePayloadField::TextV2 {
                            common: SignablePayloadFieldCommon {
                                fallback_text: format!("{cmd:?} input: {input_hex}"),
                                label: format!("{cmd:?}"),
                            },
                            text_v2: SignablePayloadFieldTextV2 {
                                text: format!("Input: {input_hex}"),
                            },
                        }
                    }
                }
            } else {
                SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{cmd:?} input: None"),
                        label: format!("{cmd:?}"),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Input: None".to_string(),
                    },
                }
            };

            // Wrap the field in a PreviewLayout for consistency
            let label = format!("Command {}", display_idx + 1);
            let wrapped_field = match field {
                SignablePayloadField::TextV2 { common, text_v2 } => {
                    SignablePayloadField::PreviewLayout {
                        common: SignablePayloadFieldCommon {
                            fallback_text: common.fallback_text,
                            label,
                        },
                        preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                            title: Some(visualsign::SignablePayloadFieldTextV2 {
                                text: common.label,
                            }),
                            subtitle: Some(text_v2),
                            condensed: None,
                            expanded: None,
                        },
                    }
                }
                _ => field,
            };

            // Show that the command may fail without reverting the call.
            let wrapped_field = match wrapped_field {
                SignablePayloadField::PreviewLayout {
                    mut common,
                    mut preview_layout,
                } if entry.allow_revert => {
                    common.fallback_text.push_str(" (allow revert)");
                    if let Some(title) = preview_layout.title.as_mut() {
                        title.text.push_str(" (allow revert)");
                    }
                    SignablePayloadField::PreviewLayout {
                        common,
                        preview_layout,
                    }
                }
                other => other,
            };

            detail_fields.push(wrapped_field);
        }

        // Deadline field (optional)
        if let Some(dl) = &deadline {
            detail_fields.push(SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: dl.clone(),
                    label: "Deadline".to_string(),
                },
                text_v2: SignablePayloadFieldTextV2 { text: dl.clone() },
            });
        }

        Some(SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: if let Some(dl) = &deadline {
                    format!(
                        "Uniswap Universal Router Execute: {} commands ([{}]), deadline {}",
                        command_labels.len(),
                        command_labels.join(", "),
                        dl
                    )
                } else {
                    format!(
                        "Uniswap Universal Router Execute: {} commands ([{}])",
                        command_labels.len(),
                        command_labels.join(", ")
                    )
                },
                label: "Universal Router".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "Uniswap Universal Router Execute".to_string(),
                }),
                subtitle: if let Some(dl) = &deadline {
                    Some(visualsign::SignablePayloadFieldTextV2 {
                        text: format!("{} commands, deadline {}", command_labels.len(), dl),
                    })
                } else {
                    Some(visualsign::SignablePayloadFieldTextV2 {
                        text: format!("{} commands", command_labels.len()),
                    })
                },
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout {
                    fields: detail_fields
                        .into_iter()
                        .map(|f| visualsign::AnnotatedPayloadField {
                            signable_payload_field: f,
                            static_annotation: None,
                            dynamic_annotation: None,
                        })
                        .collect(),
                }),
            },
        })
    }

    /// Decodes a Uniswap V3 swap path into raw byte positions.
    ///
    /// Paths are encoded as: token(20) | fee(3) | token(20) | fee(3) | ... | token(20).
    /// A valid N-hop path therefore has length 20 + N * 23.
    ///
    /// Returns `(first_token, last_token, leading_fee, trailing_fee, hop_count)` or `None`
    /// for malformed paths, where `first_token` is the leading 20 bytes, `last_token` is
    /// the trailing 20 bytes, `leading_fee` is the fee immediately after `first_token`
    /// (`path[20..23]`), and `trailing_fee` is the fee immediately before `last_token`
    /// (`path[len-23..len-20]`). On a single-hop path the two fees coincide.
    ///
    /// The helper is intentionally semantics-free: token and fee role assignment depends
    /// on the caller's swap direction.
    ///
    /// - ExactIn paths are encoded `tokenIn || fee_0 || ... || tokenOut`, where execution
    ///   flows left-to-right, so callers alias `first_token = tokenIn`,
    ///   `last_token = tokenOut`, first-execution-hop fee = `leading_fee`.
    /// - ExactOut paths are encoded in reverse (`tokenOut || fee_{N-1} || ... || tokenIn`)
    ///   per Uniswap V3 convention (see `SwapRouter.exactOutputInternal` /
    ///   `Path.decodeFirstPool`). Execution flows right-to-left from the signer's view,
    ///   so callers alias `first_token = tokenOut`, `last_token = tokenIn`, and the
    ///   first-execution-hop fee (the fee the signer's input pays first) is
    ///   `trailing_fee`, not `leading_fee`.
    fn decode_v3_path(path: &[u8]) -> Option<(Address, Address, u32, u32, usize)> {
        // Single hop minimum: 20 + 23 = 43 bytes. Each additional hop adds 23 bytes.
        if path.len() < 43 || !(path.len() - 20).is_multiple_of(23) {
            return None;
        }
        let first_token = Address::from_slice(&path[0..20]);
        let leading_fee = u32::from_be_bytes([0, path[20], path[21], path[22]]);
        let last_token_start = path.len() - 20;
        let last_token = Address::from_slice(&path[last_token_start..]);
        let trailing_fee_start = last_token_start - 3;
        let trailing_fee = u32::from_be_bytes([
            0,
            path[trailing_fee_start],
            path[trailing_fee_start + 1],
            path[trailing_fee_start + 2],
        ]);
        let hops = (path.len() - 20) / 23;
        Some((first_token, last_token, leading_fee, trailing_fee, hops))
    }

    /// Decodes V3_SWAP_EXACT_IN command parameters
    /// Uses abi_decode_params for proper ABI decoding of raw calldata bytes
    fn decode_v3_swap_exact_in(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        // Define the parameter types for V3SwapExactIn
        // (address recipient, uint256 amountIn, uint256 amountOutMinimum, bytes path, bool payerIsUser)
        type V3SwapParams = (Address, U256, U256, Bytes, bool);

        // Decode the ABI-encoded parameters
        let params = match V3SwapParams::abi_decode_params(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("V3 Swap Exact In: 0x{}", hex::encode(bytes)),
                        label: "V3 Swap Exact In".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let (recipient, amount_in, amount_out_min, path, _payer_is_user) = params;

        // Decode V3 path. For multi-hop paths, the output token MUST be read from the
        // FINAL 20 bytes, not from offset 23..43 (which is the first intermediate token).
        // ExactIn paths flow in execution order, so the first-execution-hop fee is the
        // leading fee. `trailing_fee` (the last execution hop's fee) is intentionally
        // discarded here, the caller surfaces only the first-hop fee for disclosure.
        let (token_in, token_out, fee, _trailing_fee, hops) = match Self::decode_v3_path(&path) {
            Some(decoded) => decoded,
            None => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: "V3 Swap Exact In: Invalid path".to_string(),
                        label: "V3 Swap Exact In".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("Path length: {} bytes (expected 20 + N*23)", path.len()),
                    },
                };
            }
        };

        // Resolve token symbols
        let token_in_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_in))
            .unwrap_or_else(|| format!("{token_in:?}"));
        let token_out_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_out))
            .unwrap_or_else(|| format!("{token_out:?}"));

        // Format amounts directly from U256 so values above u128::MAX are surfaced
        // accurately instead of silently truncated to "0".
        let (amount_in_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_in, amount_in))
            .unwrap_or_else(|| (amount_in.to_string(), token_in_symbol.clone()));

        let (amount_out_min_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_out, amount_out_min))
            .unwrap_or_else(|| (amount_out_min.to_string(), token_out_symbol.clone()));

        // Calculate first-hop fee percentage. For multi-hop paths each hop may use a
        // different fee tier; we surface the first one and disclose the hop count.
        let fee_pct = fee as f64 / 10000.0;
        let text = if hops == 1 {
            format!(
                "Swap {amount_in_str} {token_in_symbol} for >={amount_out_min_str} {token_out_symbol} via V3 ({fee_pct}% fee) to {recipient:?}"
            )
        } else {
            format!(
                "Swap {amount_in_str} {token_in_symbol} for >={amount_out_min_str} {token_out_symbol} via V3 ({hops} hops, first fee {fee_pct}%) to {recipient:?}"
            )
        };

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_in_symbol.clone(),
                        label: "Input Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_in_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: amount_in_str.clone(),
                        label: "Input Amount".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: amount_in_str.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_out_symbol.clone(),
                        label: "Output Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_out_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!(">={amount_out_min_str}"),
                        label: "Minimum Output".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!(">={amount_out_min_str}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{fee_pct}%"),
                        label: "Fee Tier".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{fee_pct}%"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{recipient:?}"),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{recipient:?}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "V3 Swap Exact In".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "V3 Swap Exact In".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes PAY_PORTION command parameters
    fn decode_pay_portion(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let params = match <PayPortionParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Pay Portion: 0x{}", hex::encode(bytes)),
                        label: "Pay Portion".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let token_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, params.token))
            .unwrap_or_else(|| format!("{:?}", params.token));

        // Convert bips to percentage (10000 bips = 100%).
        // Bips realistically fits in u128 (Uniswap caps at 10_000), but the on-chain
        // type is uint256, so we must surface oversized values rather than silently
        // displaying "0%" for a transfer that pays out the entire balance.
        let percentage_str = match u128::try_from(params.bips) {
            Ok(bips_value) => {
                let bips_pct = (bips_value as f64) / 100.0;
                if bips_pct >= 1.0 {
                    format!("{bips_pct:.2}%")
                } else {
                    format!("{bips_pct:.4}%")
                }
            }
            Err(_) => format!("{} bips (raw)", params.bips),
        };

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_symbol.clone(),
                        label: "Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: percentage_str.clone(),
                        label: "Percentage".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: percentage_str.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{:?}", params.recipient),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{:?}", params.recipient),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        let text = format!(
            "Pay {} of {} to {}",
            percentage_str, token_symbol, params.recipient
        );

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Pay Portion".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "Pay Portion".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes UNWRAP_WETH command parameters
    fn decode_unwrap_weth(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let params = match <UnwrapWethParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Unwrap WETH: 0x{}", hex::encode(bytes)),
                        label: "Unwrap WETH".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        // Get WETH address for this chain and format the amount.
        // WETH is registered in the token registry via UniswapConfig::register_common_tokens.
        // Format directly from U256 so values above u128::MAX surface accurately
        // instead of being silently truncated to "0".
        let amount_min_str =
            crate::protocols::uniswap::config::UniswapConfig::weth_address(chain_id)
                .and_then(|weth_addr| {
                    registry.and_then(|r| {
                        r.format_token_amount_u256(chain_id, weth_addr, params.amountMinimum)
                    })
                })
                .map(|(amt, _)| amt)
                .unwrap_or_else(|| params.amountMinimum.to_string());

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: amount_min_str.clone(),
                        label: "Minimum Amount".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!(">={amount_min_str} WETH"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{:?}", params.recipient),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{:?}", params.recipient),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        let text = format!(
            "Unwrap >={} WETH to ETH for {}",
            amount_min_str, params.recipient
        );

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Unwrap WETH".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "Unwrap WETH".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes V3_SWAP_EXACT_OUT command parameters
    /// Uses abi_decode_params for proper ABI decoding of raw calldata bytes
    fn decode_v3_swap_exact_out(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        // Define the parameter types for V3SwapExactOut
        // (address recipient, uint256 amountOut, uint256 amountInMaximum, bytes path, bool payerIsUser)
        type V3SwapOutParams = (Address, U256, U256, Bytes, bool);

        // Decode the ABI-encoded parameters
        let params = match V3SwapOutParams::abi_decode_params(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("V3 Swap Exact Out: 0x{}", hex::encode(bytes)),
                        label: "V3 Swap Exact Out".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let (recipient, amount_out, amount_in_max, path, _payer_is_user) = params;

        // Decode V3 path. ExactOut paths are encoded in reverse vs ExactIn per Uniswap V3
        // convention (see `SwapRouter.exactOutputInternal` / `Path.decodeFirstPool`): the
        // on-chain layout is `tokenOut || fee_{N-1} || ... || fee_0 || tokenIn`. The helper
        // returns raw byte positions, so we alias `first_token = tokenOut`,
        // `last_token = tokenIn`. Execution flows right-to-left from the signer's view, so
        // the first-execution-hop fee (the fee the signer's input pays first) is the
        // helper's `trailing_fee`, NOT `leading_fee`. The leading fee corresponds to the
        // final hop (tokenMid -> tokenOut) and is intentionally discarded for disclosure.
        let (token_out, token_in, _leading_fee, fee, hops) = match Self::decode_v3_path(&path) {
            Some(decoded) => decoded,
            None => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: "V3 Swap Exact Out: Invalid path".to_string(),
                        label: "V3 Swap Exact Out".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("Path length: {} bytes (expected 20 + N*23)", path.len()),
                    },
                };
            }
        };

        // Resolve token symbols
        let token_in_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_in))
            .unwrap_or_else(|| format!("{token_in:?}"));
        let token_out_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_out))
            .unwrap_or_else(|| format!("{token_out:?}"));

        // Format amounts directly from U256 so values above u128::MAX are surfaced
        // accurately instead of silently truncated to "0".
        let (amount_out_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_out, amount_out))
            .unwrap_or_else(|| (amount_out.to_string(), token_out_symbol.clone()));

        let (amount_in_max_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_in, amount_in_max))
            .unwrap_or_else(|| (amount_in_max.to_string(), token_in_symbol.clone()));

        // Calculate first-hop fee percentage. For multi-hop paths each hop may use a
        // different fee tier; we surface the first one and disclose the hop count.
        let fee_pct = fee as f64 / 10000.0;
        let text = if hops == 1 {
            format!(
                "Swap <={amount_in_max_str} {token_in_symbol} for {amount_out_str} {token_out_symbol} via V3 ({fee_pct}% fee) to {recipient:?}"
            )
        } else {
            format!(
                "Swap <={amount_in_max_str} {token_in_symbol} for {amount_out_str} {token_out_symbol} via V3 ({hops} hops, first fee {fee_pct}%) to {recipient:?}"
            )
        };

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_in_symbol.clone(),
                        label: "Input Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_in_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("<={amount_in_max_str}"),
                        label: "Maximum Input".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("<={amount_in_max_str}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_out_symbol.clone(),
                        label: "Output Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_out_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: amount_out_str.clone(),
                        label: "Output Amount".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: amount_out_str.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{fee_pct}%"),
                        label: "Fee Tier".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{fee_pct}%"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{recipient:?}"),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{recipient:?}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "V3 Swap Exact Out".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "V3 Swap Exact Out".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes V2_SWAP_EXACT_IN command parameters
    /// (address recipient, uint256 amountIn, uint256 amountOutMinimum, address[] path, bool payerIsUser)
    fn decode_v2_swap_exact_in(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        use alloy_sol_types::sol_data;

        type V2SwapParams = (
            sol_data::Address,
            sol_data::Uint<256>,
            sol_data::Uint<256>,
            sol_data::Array<sol_data::Address>,
            sol_data::Bool,
        );

        let params = match V2SwapParams::abi_decode_params(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("V2 Swap Exact In: 0x{}", hex::encode(bytes)),
                        label: "V2 Swap Exact In".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let (recipient, amount_in, amount_out_minimum, path_array, _payer_is_user) = params;
        let path = path_array.as_slice();

        if path.is_empty() {
            return SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: "V2 Swap Exact In: Empty path".to_string(),
                    label: "V2 Swap Exact In".to_string(),
                },
                text_v2: SignablePayloadFieldTextV2 {
                    text: "Swap path is empty".to_string(),
                },
            };
        }

        let token_in = path[0];
        let token_out = path[path.len() - 1];

        let token_in_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_in))
            .unwrap_or_else(|| format!("{token_in:?}"));
        let token_out_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_out))
            .unwrap_or_else(|| format!("{token_out:?}"));

        // Format amounts directly from U256 so values above u128::MAX are surfaced
        // accurately instead of silently truncated to "0".
        let (amount_in_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_in, amount_in))
            .unwrap_or_else(|| (amount_in.to_string(), token_in_symbol.clone()));

        let (amount_out_min_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_out, amount_out_minimum))
            .unwrap_or_else(|| (amount_out_minimum.to_string(), token_out_symbol.clone()));

        let hops = path.len() - 1;
        let text = format!(
            "Swap {amount_in_str} {token_in_symbol} for >={amount_out_min_str} {token_out_symbol} via V2 ({hops} hops) to {recipient:?}"
        );

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_in_symbol.clone(),
                        label: "Input Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_in_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: amount_in_str.clone(),
                        label: "Input Amount".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: amount_in_str.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_out_symbol.clone(),
                        label: "Output Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_out_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!(">={amount_out_min_str}"),
                        label: "Minimum Output".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!(">={amount_out_min_str}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: hops.to_string(),
                        label: "Hops".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: hops.to_string(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{recipient:?}"),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{recipient:?}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "V2 Swap Exact In".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "V2 Swap Exact In".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes V2_SWAP_EXACT_OUT command parameters
    /// (address recipient, uint256 amountOut, uint256 amountInMaximum, address[] path, bool payerIsUser)
    fn decode_v2_swap_exact_out(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        use alloy_sol_types::sol_data;

        type V2SwapOutParams = (
            sol_data::Address,
            sol_data::Uint<256>,
            sol_data::Uint<256>,
            sol_data::Array<sol_data::Address>,
            sol_data::Bool,
        );

        let params = match V2SwapOutParams::abi_decode_params(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("V2 Swap Exact Out: 0x{}", hex::encode(bytes)),
                        label: "V2 Swap Exact Out".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let (recipient, amount_out, amount_in_maximum, path_array, _payer_is_user) = params;
        let path = path_array.as_slice();

        if path.is_empty() {
            return SignablePayloadField::TextV2 {
                common: SignablePayloadFieldCommon {
                    fallback_text: "V2 Swap Exact Out: Empty path".to_string(),
                    label: "V2 Swap Exact Out".to_string(),
                },
                text_v2: SignablePayloadFieldTextV2 {
                    text: "Swap path is empty".to_string(),
                },
            };
        }

        let token_in = path[0];
        let token_out = path[path.len() - 1];

        let token_in_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_in))
            .unwrap_or_else(|| format!("{token_in:?}"));
        let token_out_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, token_out))
            .unwrap_or_else(|| format!("{token_out:?}"));

        // Format amounts directly from U256 so values above u128::MAX are surfaced
        // accurately instead of silently truncated to "0".
        let (amount_out_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_out, amount_out))
            .unwrap_or_else(|| (amount_out.to_string(), token_out_symbol.clone()));

        let (amount_in_max_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, token_in, amount_in_maximum))
            .unwrap_or_else(|| (amount_in_maximum.to_string(), token_in_symbol.clone()));

        let hops = path.len() - 1;
        let text = format!(
            "Swap <={amount_in_max_str} {token_in_symbol} for {amount_out_str} {token_out_symbol} via V2 ({hops} hops) to {recipient:?}"
        );

        // Create individual parameter fields
        let fields = vec![
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_in_symbol.clone(),
                        label: "Input Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_in_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("<={amount_in_max_str}"),
                        label: "Maximum Input".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("<={amount_in_max_str}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: token_out_symbol.clone(),
                        label: "Output Token".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: token_out_symbol.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: amount_out_str.clone(),
                        label: "Output Amount".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: amount_out_str.clone(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: hops.to_string(),
                        label: "Hops".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: hops.to_string(),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
            visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("{recipient:?}"),
                        label: "Recipient".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: format!("{recipient:?}"),
                    },
                },
                static_annotation: None,
                dynamic_annotation: None,
            },
        ];

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "V2 Swap Exact Out".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "V2 Swap Exact Out".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 { text }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }

    /// Decodes WRAP_ETH command parameters
    /// Note: WRAP_ETH wraps msg.value and checks that it's >= amountMin.
    /// The amountMin is a minimum check, not the actual amount being wrapped.
    fn decode_wrap_eth(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let params = match <WrapEthParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Wrap ETH: 0x{}", hex::encode(bytes)),
                        label: "Wrap ETH".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        // Format amount with ETH decimals (18).
        // Get WETH address for this chain to use its decimals. Format directly from
        // U256 so values above u128::MAX surface accurately instead of being silently
        // truncated to "0".
        let amount_min_str =
            crate::protocols::uniswap::config::UniswapConfig::weth_address(chain_id)
                .and_then(|weth_addr| {
                    registry.and_then(|r| {
                        r.format_token_amount_u256(chain_id, weth_addr, params.amountMin)
                    })
                })
                .map(|(amt, _)| amt)
                .unwrap_or_else(|| {
                    // Fallback: format as ETH with 18 decimals manually
                    crate::fmt::format_ether(params.amountMin)
                });

        let text = format!(
            "Wrap >={amount_min_str} ETH to WETH for {:?}",
            params.recipient
        );

        SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Wrap ETH".to_string(),
            },
            text_v2: SignablePayloadFieldTextV2 { text },
        }
    }

    /// Decodes SWEEP command parameters
    fn decode_sweep(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let params = match <SweepParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Sweep: 0x{}", hex::encode(bytes)),
                        label: "Sweep".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let token_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, params.token))
            .unwrap_or_else(|| format!("{:?}", params.token));

        // Format amount with token decimals directly from U256 so values above
        // u128::MAX are surfaced accurately instead of silently truncated to "0".
        let (amount_min_str, _) = registry
            .and_then(|r| r.format_token_amount_u256(chain_id, params.token, params.amountMinimum))
            .unwrap_or_else(|| (params.amountMinimum.to_string(), token_symbol.clone()));

        let text = format!(
            "Sweep >={amount_min_str} {token_symbol} to {:?}",
            params.recipient
        );

        SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Sweep".to_string(),
            },
            text_v2: SignablePayloadFieldTextV2 { text },
        }
    }

    /// Decodes TRANSFER command parameters
    /// (address token, address recipient, uint256 value)
    fn decode_transfer(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        // Uniswap Universal Router sentinel `Constants.CONTRACT_BALANCE = 1 << 255`:
        // transfers the router's entire current balance of `token` to `recipient`.
        const CONTRACT_BALANCE: U256 = U256::from_limbs([0, 0, 0, 1u64 << 63]);

        let params = match <TransferParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Transfer: 0x{}", hex::encode(bytes)),
                        label: "Transfer".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let token_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, params.token))
            .unwrap_or_else(|| format!("{:?}", params.token));

        let amount_str = if params.value == CONTRACT_BALANCE {
            "full contract balance of".to_string()
        } else {
            registry
                .and_then(|r| r.format_token_amount_u256(chain_id, params.token, params.value))
                .map(|(amt, _)| amt)
                .unwrap_or_else(|| params.value.to_string())
        };

        let text = format!(
            "Transfer {amount_str} {token_symbol} to {:?}",
            params.recipient
        );

        SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Transfer".to_string(),
            },
            text_v2: SignablePayloadFieldTextV2 { text },
        }
    }

    /// Decodes PERMIT2_TRANSFER_FROM command parameters
    /// (address token, address recipient, uint160 amount)
    fn decode_permit2_transfer_from(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let params = match <Permit2TransferFromParams as SolValue>::abi_decode(bytes) {
            Ok(p) => p,
            Err(_) => {
                return SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: format!("Permit2 Transfer From: 0x{}", hex::encode(bytes)),
                        label: "Permit2 Transfer From".to_string(),
                    },
                    text_v2: SignablePayloadFieldTextV2 {
                        text: "Failed to decode parameters".to_string(),
                    },
                };
            }
        };

        let token_symbol = registry
            .and_then(|r| r.get_token_symbol(chain_id, params.token))
            .unwrap_or_else(|| format!("{:?}", params.token));

        let (amount_str, _) = registry
            .and_then(|r| {
                r.format_token_amount_u256(chain_id, params.token, U256::from(params.amount))
            })
            .unwrap_or_else(|| (params.amount.to_string(), token_symbol.clone()));

        let text = format!(
            "Transfer {amount_str} {token_symbol} to {:?} via Permit2",
            params.recipient
        );

        SignablePayloadField::TextV2 {
            common: SignablePayloadFieldCommon {
                fallback_text: text.clone(),
                label: "Permit2 Transfer From".to_string(),
            },
            text_v2: SignablePayloadFieldTextV2 { text },
        }
    }

    /// Decodes PERMIT2_PERMIT (0x0a) command by delegating to Permit2Visualizer
    fn decode_permit2_permit(
        bytes: &[u8],
        chain_id: u64,
        registry: Option<&ContractRegistry>,
    ) -> SignablePayloadField {
        let visualizer = Permit2Visualizer;
        visualizer
            .visualize_calldata(bytes, chain_id, registry)
            .unwrap_or_else(|| Self::show_decode_error(bytes, &"Failed to decode parameters"))
    }

    /// Helper function to display decoding error with raw hex slots
    fn show_decode_error(bytes: &[u8], err: &dyn std::fmt::Display) -> SignablePayloadField {
        let hex_data = format!("0x{}", hex::encode(bytes));
        let chunk_size = 32;
        let mut fields = vec![];

        for (i, chunk) in bytes.chunks(chunk_size).enumerate() {
            let chunk_hex = format!("0x{}", hex::encode(chunk));
            fields.push(visualsign::AnnotatedPayloadField {
                signable_payload_field: SignablePayloadField::TextV2 {
                    common: SignablePayloadFieldCommon {
                        fallback_text: chunk_hex.clone(),
                        label: format!("Slot {i}"),
                    },
                    text_v2: SignablePayloadFieldTextV2 { text: chunk_hex },
                },
                static_annotation: None,
                dynamic_annotation: None,
            });
        }

        SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: hex_data.clone(),
                label: "Permit2 Permit".to_string(),
            },
            preview_layout: visualsign::SignablePayloadFieldPreviewLayout {
                title: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: "Permit2 Permit (Failed to Decode)".to_string(),
                }),
                subtitle: Some(visualsign::SignablePayloadFieldTextV2 {
                    text: format!("Error: {}, Length: {} bytes", err, bytes.len()),
                }),
                condensed: None,
                expanded: Some(visualsign::SignablePayloadFieldListLayout { fields }),
            },
        }
    }
}

/// ContractVisualizer implementation for Uniswap Universal Router
pub struct UniversalRouterContractVisualizer {
    inner: UniversalRouterVisualizer,
}

impl UniversalRouterContractVisualizer {
    pub fn new() -> Self {
        Self {
            inner: UniversalRouterVisualizer {},
        }
    }
}

impl Default for UniversalRouterContractVisualizer {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::visualizer::ContractVisualizer for UniversalRouterContractVisualizer {
    fn contract_type(&self) -> &str {
        crate::protocols::uniswap::config::UniswapUniversalRouter::short_type_id()
    }

    fn visualize(
        &self,
        context: &crate::context::VisualizerContext,
    ) -> Result<Option<Vec<visualsign::AnnotatedPayloadField>>, visualsign::vsptrait::VisualSignError>
    {
        let (contract_registry, _visualizer_builder) =
            crate::registry::ContractRegistry::with_default_protocols();

        if let Some(field) = self.inner.visualize_tx_commands_for_router(
            &context.calldata,
            context.chain_id,
            Some(context.current_contract),
            Some(&contract_registry),
        ) {
            let annotated = visualsign::AnnotatedPayloadField {
                signable_payload_field: field,
                static_annotation: None,
                dynamic_annotation: None,
            };

            Ok(Some(vec![annotated]))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{VisualizerContext, VisualizerContextParams};
    use crate::visualizer::ContractVisualizer;
    use alloy_primitives::{Bytes, U256};
    use std::sync::Arc;
    use visualsign::{
        AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
        SignablePayloadFieldListLayout, SignablePayloadFieldPreviewLayout,
        SignablePayloadFieldTextV2,
    };

    fn encode_execute_call(commands: &[u8], inputs: Vec<Vec<u8>>, deadline: u64) -> Vec<u8> {
        let inputs_bytes = inputs.into_iter().map(Bytes::from).collect::<Vec<_>>();
        IUniversalRouter::execute_0Call {
            commands: Bytes::from(commands.to_vec()),
            inputs: inputs_bytes,
            deadline: U256::from(deadline),
        }
        .abi_encode()
    }

    #[test]
    fn test_visualize_tx_commands_empty_input() {
        assert_eq!(
            UniversalRouterVisualizer {}.visualize_tx_commands(&[], 1, None),
            None
        );
        assert_eq!(
            UniversalRouterVisualizer {}.visualize_tx_commands(&[0x01, 0x02, 0x03], 1, None),
            None
        );
    }

    #[test]
    fn test_visualize_tx_commands_invalid_deadline() {
        // deadline is not convertible to i64 (u64::MAX)
        let input = encode_execute_call(&[0x00], vec![vec![0x01, 0x02]], u64::MAX);
        assert_eq!(
            UniversalRouterVisualizer {}.visualize_tx_commands(&input, 1, None),
            None
        );
    }

    #[test]
    fn test_visualize_tx_commands_single_command_with_deadline() {
        let commands = vec![Command::V3SwapExactIn as u8];
        let inputs = vec![vec![0xde, 0xad, 0xbe, 0xef]];
        let deadline = 1_700_000_000u64; // 2023-11-13T12:26:40Z
        let input = encode_execute_call(&commands, inputs.clone(), deadline);

        // Build expected field
        let dt = chrono::Utc.timestamp_opt(deadline as i64, 0).unwrap();
        let deadline_str = dt.to_string();

        assert_eq!(
            UniversalRouterVisualizer {}
                .visualize_tx_commands(&input, 1, None)
                .unwrap(),
            SignablePayloadField::PreviewLayout {
                common: SignablePayloadFieldCommon {
                    fallback_text: format!(
                        "Uniswap Universal Router Execute: 1 commands ([V3SwapExactIn]), deadline {deadline_str}"
                    ),
                    label: "Universal Router".to_string(),
                },
                preview_layout: SignablePayloadFieldPreviewLayout {
                    title: Some(SignablePayloadFieldTextV2 {
                        text: "Uniswap Universal Router Execute".to_string(),
                    }),
                    subtitle: Some(SignablePayloadFieldTextV2 {
                        text: format!("1 commands, deadline {deadline_str}"),
                    }),
                    condensed: None,
                    expanded: Some(SignablePayloadFieldListLayout {
                        fields: vec![
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "V3 Swap Exact In: 0xdeadbeef".to_string(),
                                        label: "Command 1".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "V3 Swap Exact In".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Failed to decode parameters".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::TextV2 {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: deadline_str.clone(),
                                        label: "Deadline".to_string(),
                                    },
                                    text_v2: SignablePayloadFieldTextV2 {
                                        text: deadline_str.clone(),
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                        ],
                    }),
                },
            }
        );
    }

    #[test]
    fn test_visualize_tx_commands_multiple_commands_no_deadline() {
        let commands = vec![
            Command::V3SwapExactIn as u8,
            Command::Transfer as u8,
            Command::WrapEth as u8,
        ];
        let inputs = vec![vec![0x01, 0x02], vec![0x03, 0x04, 0x05], vec![0x06]];
        let deadline = 0u64;
        let input = encode_execute_call(&commands, inputs.clone(), deadline);

        assert_eq!(
            UniversalRouterVisualizer {}
                .visualize_tx_commands(&input, 1, None)
                .unwrap(),
            SignablePayloadField::PreviewLayout {
                common: SignablePayloadFieldCommon {
                    fallback_text:
                        "Uniswap Universal Router Execute: 3 commands ([V3SwapExactIn, Transfer, WrapEth])"
                            .to_string(),
                    label: "Universal Router".to_string(),
                },
                preview_layout: SignablePayloadFieldPreviewLayout {
                    title: Some(SignablePayloadFieldTextV2 {
                        text: "Uniswap Universal Router Execute".to_string(),
                    }),
                    subtitle: Some(SignablePayloadFieldTextV2 {
                        text: "3 commands".to_string(),
                    }),
                    condensed: None,
                    expanded: Some(SignablePayloadFieldListLayout {
                        fields: vec![
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "V3 Swap Exact In: 0x0102".to_string(),
                                        label: "Command 1".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "V3 Swap Exact In".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Failed to decode parameters".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "Transfer: 0x030405".to_string(),
                                        label: "Command 2".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "Transfer".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Failed to decode parameters".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "Wrap ETH: 0x06".to_string(),
                                        label: "Command 3".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "Wrap ETH".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Failed to decode parameters".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                        ],
                    }),
                },
            }
        );
    }

    #[test]
    fn test_visualize_tx_commands_command_without_input() {
        // Only one command, but no input for it
        let commands = vec![Command::Sweep as u8];
        let inputs = vec![]; // No input
        let deadline = 1_700_000_000u64;
        let input = encode_execute_call(&commands, inputs.clone(), deadline);

        let dt = chrono::Utc.timestamp_opt(deadline as i64, 0).unwrap();
        let deadline_str = dt.to_string();

        assert_eq!(
            UniversalRouterVisualizer {}
                .visualize_tx_commands(&input, 1, None)
                .unwrap(),
            SignablePayloadField::PreviewLayout {
                common: SignablePayloadFieldCommon {
                    fallback_text: format!(
                        "Uniswap Universal Router Execute: 1 commands ([Sweep]), deadline {deadline_str}",
                    ),
                    label: "Universal Router".to_string(),
                },
                preview_layout: SignablePayloadFieldPreviewLayout {
                    title: Some(SignablePayloadFieldTextV2 {
                        text: "Uniswap Universal Router Execute".to_string(),
                    }),
                    subtitle: Some(SignablePayloadFieldTextV2 {
                        text: format!("1 commands, deadline {deadline_str}"),
                    }),
                    condensed: None,
                    expanded: Some(SignablePayloadFieldListLayout {
                        fields: vec![
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "Sweep input: None".to_string(),
                                        label: "Command 1".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "Sweep".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Input: None".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::TextV2 {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: deadline_str.clone(),
                                        label: "Deadline".to_string(),
                                    },
                                    text_v2: SignablePayloadFieldTextV2 {
                                        text: deadline_str.clone(),
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                        ],
                    }),
                },
            }
        );
    }

    #[test]
    fn test_visualize_tx_commands_real_transaction() {
        // Real transaction from Etherscan with 4 commands:
        // 1. V3SwapExactIn (0x00)
        // 2. V3SwapExactIn (0x00)
        // 3. PayPortion (0x06)
        // 4. UnwrapWeth (0x0c)
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();

        // Transaction input data (execute function call)
        let input_hex = "3593564c000000000000000000000000000000000000000000000000000000000000006000000000000000000000000000000000000000000000000000000000000000a0000000000000000000000000000000000000000000000000000000006918f83f00000000000000000000000000000000000000000000000000000000000000040000060c000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000004000000000000000000000000000000000000000000000000000000000000008000000000000000000000000000000000000000000000000000000000000001a000000000000000000000000000000000000000000000000000000000000002c000000000000000000000000000000000000000000000000000000000000003400000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000d02ab486cedc00000000000000000000000000000000000000000000000000000000cb274a57755e600000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000002be71bdfe1df69284f00ee185cf0d95d0c7680c0d4000bb8c02aaa39b223fe8d0a0e5c4f27ead9083c756cc20000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000340aad21b3b70000000000000000000000000000000000000000000000000000000032e42284d704100000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000002be71bdfe1df69284f00ee185cf0d95d0c7680c0d4002710c02aaa39b223fe8d0a0e5c4f27ead9083c756cc20000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000060000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2000000000000000000000000000000fee13a103a10d593b9ae06b3e05f2e7e1c000000000000000000000000000000000000000000000000000000000000001900000000000000000000000000000000000000000000000000000000000000400000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000fe0b6cdc4c628c0";
        let input = hex::decode(input_hex).unwrap();

        let result = UniversalRouterVisualizer {}.visualize_tx_commands(&input, 1, Some(&registry));
        assert!(result.is_some(), "Should decode transaction successfully");

        // Verify the result contains decoded information
        let field = result.unwrap();
        if let SignablePayloadField::PreviewLayout {
            common,
            preview_layout,
        } = field
        {
            // Check that the fallback text mentions 4 commands
            assert!(
                common.fallback_text.contains("4 commands"),
                "Expected '4 commands' in: {}",
                common.fallback_text
            );

            // Check that expanded section exists
            assert!(
                preview_layout.expanded.is_some(),
                "Expected expanded section"
            );

            if let Some(list_layout) = preview_layout.expanded {
                // Should have 5 fields: 4 commands + 1 deadline
                assert_eq!(
                    list_layout.fields.len(),
                    5,
                    "Expected 5 fields (4 commands + deadline)"
                );

                // Print decoded commands to verify they're human-readable
                println!("\n=== Decoded Transaction ===");
                println!("Fallback text: {}", common.fallback_text);
                for (i, annotated_field) in list_layout.fields.iter().enumerate() {
                    match &annotated_field.signable_payload_field {
                        SignablePayloadField::PreviewLayout {
                            common: field_common,
                            preview_layout: field_preview,
                        } => {
                            println!("\nCommand {}: {}", i + 1, field_common.label);
                            if let Some(title) = &field_preview.title {
                                println!("  Title: {}", title.text);
                            }
                            if let Some(subtitle) = &field_preview.subtitle {
                                println!("  Detail: {}", subtitle.text);

                                // Verify that decoded commands contain tokens, amounts, or decode failures
                                if i < 2 {
                                    // First two are swaps - should mention WETH, address, or decode failure
                                    assert!(
                                        subtitle.text.contains("WETH")
                                            || subtitle.text.contains("0x")
                                            || subtitle.text.contains("Failed to decode"),
                                        "Swap command should mention WETH, token address, or decode failure"
                                    );
                                }
                            }
                        }
                        SignablePayloadField::TextV2 {
                            common: field_common,
                            text_v2,
                        } => {
                            println!("\n{}: {}", field_common.label, text_v2.text);
                        }
                        _ => {}
                    }
                }
                println!("\n=== End Decoded Transaction ===\n");
            }
        } else {
            panic!("Expected PreviewLayout, got different field type");
        }
    }

    #[test]
    fn test_visualize_tx_commands_unrecognized_command() {
        // 0xff is not a valid Command (type 0x7f, allow-revert set), so it is
        // shown as unknown with its own input. The `Transfer` byte is at raw
        // index 1, so it must pair with `inputs[1] = 0x02` (NOT
        // `inputs[0] = 0x01`).
        let commands = vec![0xff, Command::Transfer as u8];
        let inputs = vec![vec![0x01], vec![0x02]];
        let deadline = 0u64;
        let input = encode_execute_call(&commands, inputs.clone(), deadline);

        assert_eq!(
            UniversalRouterVisualizer {}
                .visualize_tx_commands(&input, 1, None)
                .unwrap(),
            SignablePayloadField::PreviewLayout {
                common: SignablePayloadFieldCommon {
                    fallback_text: "Uniswap Universal Router Execute: 2 commands ([Unknown command 0x7f (allow revert), Transfer])"
                        .to_string(),
                    label: "Universal Router".to_string(),
                },
                preview_layout: SignablePayloadFieldPreviewLayout {
                    title: Some(SignablePayloadFieldTextV2 {
                        text: "Uniswap Universal Router Execute".to_string(),
                    }),
                    subtitle: Some(SignablePayloadFieldTextV2 {
                        text: "2 commands".to_string(),
                    }),
                    condensed: None,
                    expanded: Some(SignablePayloadFieldListLayout {
                        fields: vec![
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text:
                                            "Unknown command 0x7f (allow revert) Input: 0x01"
                                                .to_string(),
                                        label: "Command 1".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "Unknown command 0x7f (allow revert)"
                                                .to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Input: 0x01".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                            AnnotatedPayloadField {
                                signable_payload_field: SignablePayloadField::PreviewLayout {
                                    common: SignablePayloadFieldCommon {
                                        fallback_text: "Transfer: 0x02".to_string(),
                                        label: "Command 2".to_string(),
                                    },
                                    preview_layout: SignablePayloadFieldPreviewLayout {
                                        title: Some(SignablePayloadFieldTextV2 {
                                            text: "Transfer".to_string(),
                                        }),
                                        subtitle: Some(SignablePayloadFieldTextV2 {
                                            text: "Failed to decode parameters".to_string(),
                                        }),
                                        condensed: None,
                                        expanded: None,
                                    },
                                },
                                static_annotation: None,
                                dynamic_annotation: None,
                            },
                        ],
                    }),
                },
            }
        );
    }

    #[test]
    fn test_visualize_tx_commands_allow_revert_flag_preserves_alignment() {
        // Regression: the exact input-index misalignment attack scenario.
        //
        // `0x80` is `FLAG_ALLOW_REVERT | V3SwapExactIn (0x00)`. The Solidity
        // dispatcher masks off the flag and executes V3SwapExactIn with
        // `inputs[0]`, then proceeds to `Transfer` with `inputs[1]`.
        //
        // The visualizer must pair `Transfer` (raw index 1) with `inputs[1]`
        // (the real transfer payload), not `inputs[0]` (the swap payload),
        // or a malicious dApp could display a benign-looking transfer while
        // a different transfer executes.
        //
        // Compose the flagged byte from its parts so the test still
        // matches its narrative if `Command::V3SwapExactIn`'s discriminant
        // is ever reassigned.
        let flag_allow_revert_v3_swap_exact_in: u8 =
            FLAG_ALLOW_REVERT | (Command::V3SwapExactIn as u8);

        // Build a Transfer-shaped payload: (address token, address recipient,
        // uint256 value). This is the data the on-chain Transfer actually
        // consumes, so it must be the data the visualizer decodes.
        let token: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let recipient: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let real_transfer_input = TransferParams {
            token,
            recipient,
            value: U256::from(42u64),
        }
        .abi_encode();

        // A benign-looking but unrelated input that lives in slot 0. If the
        // bug regresses, the visualizer would attempt to decode this as a
        // Transfer (and almost certainly mis-decode it), and crucially the
        // user would not see the real recipient `0x2222...` or amount 42.
        let decoy_input = vec![0xde, 0xad, 0xbe, 0xef];

        let commands = vec![flag_allow_revert_v3_swap_exact_in, Command::Transfer as u8];
        let inputs = vec![decoy_input, real_transfer_input];
        let deadline = 0u64;
        let input = encode_execute_call(&commands, inputs, deadline);

        let result = UniversalRouterVisualizer {}
            .visualize_tx_commands(&input, 1, None)
            .unwrap();

        let SignablePayloadField::PreviewLayout { preview_layout, .. } = result else {
            panic!("Expected PreviewLayout");
        };
        let expanded = preview_layout.expanded.expect("expanded section");

        // Locate the Transfer field by title rather than by positional index.
        let transfer_preview = expanded
            .fields
            .iter()
            .find_map(|f| match &f.signable_payload_field {
                SignablePayloadField::PreviewLayout { preview_layout, .. }
                    if preview_layout
                        .title
                        .as_ref()
                        .is_some_and(|t| t.text == "Transfer") =>
                {
                    Some(preview_layout)
                }
                _ => None,
            })
            .expect("Transfer field present in expanded fields");
        let subtitle_text = &transfer_preview
            .subtitle
            .as_ref()
            .expect("transfer subtitle")
            .text;

        // The visualizer must display the real Transfer payload (to=0x2222...,
        // amount=42), proving it consumed `inputs[1]` (the raw index of the
        // Transfer byte) and NOT `inputs[0]` (the decoy).
        assert!(
            subtitle_text.contains("42"),
            "Transfer subtitle must reflect the real amount=42 payload, got: {subtitle_text}",
        );
        assert!(
            subtitle_text.to_lowercase().contains("2222"),
            "Transfer subtitle must reflect the real recipient 0x2222..., got: {subtitle_text}",
        );
        assert!(
            !subtitle_text.to_lowercase().contains("deadbeef"),
            "Transfer must not be decoded from the decoy 0xdeadbeef input, got: {subtitle_text}",
        );
    }

    #[test]
    fn test_visualize_tx_commands_unknown_between_known_preserves_alignment() {
        // Three commands where the middle byte is unknown. All three are shown.
        // The known commands sit at raw indices 0 and 2, so they must pair with
        // `inputs[0]` and `inputs[2]` respectively. Pairing the second one with
        // `inputs[1]`, the unknown command's slot, would shift its input.
        let commands = vec![
            Command::V3SwapExactIn as u8,
            0xff, // unknown
            Command::Transfer as u8,
        ];
        let inputs = vec![vec![0xaa], vec![0xbb], vec![0xcc]];
        let deadline = 0u64;
        let input = encode_execute_call(&commands, inputs, deadline);

        let result = UniversalRouterVisualizer {}
            .visualize_tx_commands(&input, 1, None)
            .unwrap();

        let SignablePayloadField::PreviewLayout { preview_layout, .. } = result else {
            panic!("Expected PreviewLayout");
        };
        let expanded = preview_layout.expanded.expect("expanded section");
        // The unknown byte is shown, so all three commands are listed.
        assert_eq!(expanded.fields.len(), 3);

        let SignablePayloadField::PreviewLayout { common: c0, .. } =
            &expanded.fields[0].signable_payload_field
        else {
            panic!("Expected PreviewLayout for command 0");
        };
        assert_eq!(c0.fallback_text, "V3 Swap Exact In: 0xaa");

        let SignablePayloadField::PreviewLayout { common: c1, .. } =
            &expanded.fields[1].signable_payload_field
        else {
            panic!("Expected PreviewLayout for command 1");
        };
        assert_eq!(
            c1.fallback_text,
            "Unknown command 0x7f (allow revert) Input: 0xbb"
        );

        let SignablePayloadField::PreviewLayout { common: c2, .. } =
            &expanded.fields[2].signable_payload_field
        else {
            panic!("Expected PreviewLayout for command 2");
        };
        // Transfer is at raw index 2, so it must pair with `inputs[2] = 0xcc`,
        // not `inputs[1] = 0xbb`.
        assert_eq!(c2.fallback_text, "Transfer: 0xcc");
    }

    #[test]
    fn test_map_commands_masks_flag_and_keeps_every_byte() {
        let mapped = map_commands(&[0x8a, 0x10, 0x3f, 0xbf], Some(RouterVersion::V2_0));
        let summary: Vec<(usize, Option<Command>, bool)> = mapped
            .iter()
            .map(|m| (m.raw_index, m.command, m.allow_revert))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, Some(Command::Permit2Permit), true),
                (1, Some(Command::V4Swap), false),
                (2, None, false),
                (3, None, true),
            ]
        );
        assert_eq!(mapped[0].label(), "Permit2Permit (allow revert)");
        assert_eq!(mapped[3].label(), "Unknown command 0x3f (allow revert)");
    }

    const ROUTER_V1_2: &str = "0x3fC91A3afd70395Cd496C647d5a6CC9D4B2b7FAD";
    const ROUTER_V2_0: &str = "0x66a9893cc07d91d95644aedd05d03f95e1dba8af";
    const ROUTER_V2_1_1: &str = "0x4C82D1fBFe28C977cBB58D8C7FF8FCF9F70a2cCA";
    const ROUTER_V2_2_0: &str = "0xCb640A86855f1A828c27241bA364348de28abe66";

    /// Summary line of `execute(commands, [0xaa; n])` shown for the router on mainnet.
    fn summary_for_router(router: &str, commands: &[u8]) -> String {
        let inputs = commands.iter().map(|_| vec![0xaa]).collect();
        let input = encode_execute_call(commands, inputs, 0);
        let router: Address = router.parse().unwrap();
        let field = UniversalRouterVisualizer {}
            .visualize_tx_commands_for_router(&input, 1, Some(router), None)
            .unwrap();
        let SignablePayloadField::PreviewLayout { common, .. } = field else {
            panic!("Expected PreviewLayout");
        };
        common.fallback_text
    }

    #[test]
    fn test_command_type_mask_of_the_four_mainnet_routers() {
        let mask = |router: &str| {
            UniswapConfig::universal_router_version(1, router.parse().unwrap())
                .map(RouterVersion::command_type_mask)
        };
        assert_eq!(mask(ROUTER_V1_2), Some(0x3f));
        assert_eq!(mask(ROUTER_V2_0), Some(0x3f));
        assert_eq!(mask(ROUTER_V2_1_1), Some(0x7f));
        assert_eq!(mask(ROUTER_V2_2_0), Some(0x7f));
        // Not a registered router, and a registered router on another chain.
        assert_eq!(mask("0x1111111111111111111111111111111111111111"), None);
        assert_eq!(
            UniswapConfig::universal_router_version(10, ROUTER_V2_2_0.parse().unwrap()),
            None
        );
    }

    fn visualize_through_context(router: &str, commands: &[u8]) -> String {
        struct NoTokens;
        impl crate::context::RegistryBackend for NoTokens {
            fn format_token_amount(&self, amount: u128, _decimals: u8) -> String {
                amount.to_string()
            }
        }

        let (_, visualizer_builder) = crate::registry::ContractRegistry::with_default_protocols();
        let inputs = commands.iter().map(|_| vec![0xaa]).collect();
        let context = VisualizerContext::new(VisualizerContextParams {
            chain_id: 1,
            sender: Address::ZERO,
            current_contract: router.parse().unwrap(),
            calldata: encode_execute_call(commands, inputs, 0),
            registry: Arc::new(NoTokens),
            visualizers: Arc::new(visualizer_builder.build()),
            abi_registry: None,
        });
        let fields = UniversalRouterContractVisualizer::new()
            .visualize(&context)
            .unwrap()
            .unwrap();
        let SignablePayloadField::PreviewLayout { common, .. } = &fields[0].signable_payload_field
        else {
            panic!("Expected PreviewLayout");
        };
        common.fallback_text.clone()
    }

    #[test]
    fn test_contract_visualizer_reads_the_mask_from_current_contract() {
        let on_v2_1_1 = visualize_through_context(ROUTER_V2_1_1, &[0x40]);
        assert!(on_v2_1_1.contains("[AcrossV4DepositV3]"), "{on_v2_1_1}");
        assert!(!on_v2_1_1.contains("V3SwapExactIn"), "{on_v2_1_1}");

        let on_v2_0 = visualize_through_context(ROUTER_V2_0, &[0x40]);
        assert!(on_v2_0.contains("[V3SwapExactIn]"), "{on_v2_0}");
    }

    #[test]
    fn test_v2_router_0x40_is_across_deposit_not_a_swap() {
        for router in [ROUTER_V2_1_1, ROUTER_V2_2_0] {
            let text = summary_for_router(router, &[0x40]);
            assert!(text.contains("[AcrossV4DepositV3]"), "{text}");
            assert!(!text.contains("V3SwapExactIn"), "{text}");
        }
    }

    #[test]
    fn test_v2_router_0xc0_shows_allow_revert_and_is_not_a_swap() {
        let text = summary_for_router(ROUTER_V2_1_1, &[0xc0]);
        assert!(
            text.contains("[AcrossV4DepositV3 (allow revert)]"),
            "{text}"
        );
        assert!(!text.contains("V3SwapExactIn"), "{text}");
    }

    #[test]
    fn test_6_bit_routers_dispatch_0x40_as_command_0x00() {
        // V1.2 and V2.0 routers mask with 0x3f, so on chain `0x40` runs as V3_SWAP_EXACT_IN.
        for router in [ROUTER_V1_2, ROUTER_V2_0] {
            let text = summary_for_router(router, &[0x40, 0xc0]);
            assert!(
                text.contains("[V3SwapExactIn, V3SwapExactIn (allow revert)]"),
                "{text}"
            );
        }
    }

    #[test]
    fn test_v1_2_router_0x20_is_its_own_command_not_command_0x00() {
        // The V1.2 routers run `Commands.sol` with mask 0x3f and `0x20` is
        // SEAPORT_V1_4. It is shown as unknown, with its input, never as a swap.
        let text = summary_for_router(ROUTER_V1_2, &[0x20]);
        assert!(text.contains("[Unknown command 0x20]"), "{text}");
        assert!(!text.contains("V3SwapExactIn"), "{text}");
    }

    /// Summary line for `commands` sent to `router` on `chain_id`, `None` meaning no router given.
    fn summary_for_unknown_router(chain_id: u64, router: Option<Address>) -> String {
        let commands = [0x40, 0xc0, 0x10, 0x90, 0x21, 0x20];
        let inputs = commands.iter().map(|_| vec![0xaa]).collect();
        let input = encode_execute_call(&commands, inputs, 0);
        let field = UniversalRouterVisualizer {}
            .visualize_tx_commands_for_router(&input, chain_id, router, None)
            .unwrap();
        let SignablePayloadField::PreviewLayout { common, .. } = field else {
            panic!("Expected PreviewLayout");
        };
        common.fallback_text
    }

    #[test]
    fn test_unknown_router_keeps_bit_6_and_does_not_name_0x40() {
        // The 7-bit mask keeps `0x40` and `0xc0` apart from type 0x00. A router that
        // may run a 6-bit mask is not told it has ACROSS_V4_DEPOSIT_V3, so both are
        // unknown. A V1.2 router runs another command at `0x10`, so that is unknown
        // too, with and without the flag (`0x90`). `0x20` is no command of the enum
        // under either mask.
        let expected = "Uniswap Universal Router Execute: 6 commands ([Unknown command 0x40, \
                        Unknown command 0x40 (allow revert), Unknown command 0x10, \
                        Unknown command 0x10 (allow revert), ExecuteSubPlan, \
                        Unknown command 0x20])";
        let unregistered: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        // A registered V2.2.0 address, on a chain where it is not registered.
        let wrong_chain: Address = ROUTER_V2_2_0.parse().unwrap();
        assert_eq!(summary_for_unknown_router(1, None), expected);
        assert_eq!(summary_for_unknown_router(1, Some(unregistered)), expected);
        assert_eq!(summary_for_unknown_router(10, Some(wrong_chain)), expected);
    }

    /// `execute` with `0x8a` (`FLAG_ALLOW_REVERT | Permit2Permit`, a valid input) and V4Swap.
    fn allow_revert_permit_call() -> Vec<u8> {
        let mut permit_single = vec![0u8; 192];
        permit_single[12..32].copy_from_slice(&[0x72; 20]);
        permit_single[44..64].copy_from_slice(&[0xff; 20]);
        let commands = vec![0x8a, Command::V4Swap as u8];
        let inputs = vec![permit_single, vec![0xaa]];
        encode_execute_call(&commands, inputs, 0)
    }

    #[test]
    fn test_visualize_tx_commands_no_router_shows_allow_revert_permit2_permit() {
        // Through the public entry point, with no router: the V4Swap type is
        // unknown, the flagged permit keeps its name and its marker.
        let result = UniversalRouterVisualizer {}
            .visualize_tx_commands(&allow_revert_permit_call(), 1, None)
            .unwrap();
        let SignablePayloadField::PreviewLayout {
            common,
            preview_layout,
        } = result
        else {
            panic!("Expected PreviewLayout");
        };
        assert_eq!(
            common.fallback_text,
            "Uniswap Universal Router Execute: 2 commands \
             ([Permit2Permit (allow revert), Unknown command 0x10])"
        );
        let expanded = preview_layout.expanded.expect("expanded section");
        let SignablePayloadField::PreviewLayout { common, .. } =
            &expanded.fields[0].signable_payload_field
        else {
            panic!("Expected PreviewLayout for command 0");
        };
        assert!(
            common.fallback_text.ends_with(" (allow revert)"),
            "{}",
            common.fallback_text
        );
    }

    #[test]
    fn test_registered_router_shows_allow_revert_permit2_permit_fixture() {
        // `0x8a` is `FLAG_ALLOW_REVERT | Permit2Permit`; it executes on chain,
        // so it must appear in the count, the fallback text and the fields.
        let input = allow_revert_permit_call();

        // Read as the service does, with the registered router of the transaction.
        let router: Address = ROUTER_V2_2_0.parse().unwrap();
        let result = UniversalRouterVisualizer {}
            .visualize_tx_commands_for_router(&input, 1, Some(router), None)
            .unwrap();

        let SignablePayloadField::PreviewLayout {
            common,
            preview_layout,
        } = result
        else {
            panic!("Expected PreviewLayout");
        };
        assert_eq!(
            common.fallback_text,
            "Uniswap Universal Router Execute: 2 commands ([Permit2Permit (allow revert), V4Swap])"
        );
        assert_eq!(preview_layout.subtitle.unwrap().text, "2 commands");
        let expanded = preview_layout.expanded.expect("expanded section");
        assert_eq!(expanded.fields.len(), 2);
        let SignablePayloadField::PreviewLayout {
            common,
            preview_layout,
        } = &expanded.fields[0].signable_payload_field
        else {
            panic!("Expected PreviewLayout for command 0");
        };
        assert_eq!(common.label, "Permit2 Permit");
        assert!(
            common.fallback_text.ends_with(" (allow revert)"),
            "{}",
            common.fallback_text
        );
        assert_eq!(
            preview_layout.title.as_ref().unwrap().text,
            "Permit2 Permit (allow revert)"
        );
    }

    /// Fallback text of each command field of `execute` on mainnet. `router` of `None`
    /// goes through the public `visualize_tx_commands`.
    fn command_fallbacks(router: Option<&str>, commands: &[u8]) -> Vec<String> {
        let inputs = commands.iter().map(|_| vec![0xaa]).collect();
        let input = encode_execute_call(commands, inputs, 0);
        let field = match router {
            Some(r) => UniversalRouterVisualizer {}.visualize_tx_commands_for_router(
                &input,
                1,
                Some(r.parse().unwrap()),
                None,
            ),
            None => UniversalRouterVisualizer {}.visualize_tx_commands(&input, 1, None),
        }
        .unwrap();
        let SignablePayloadField::PreviewLayout { preview_layout, .. } = field else {
            panic!("Expected PreviewLayout");
        };
        preview_layout
            .expanded
            .expect("expanded section")
            .fields
            .iter()
            .map(|f| f.signable_payload_field.fallback_text().to_string())
            .collect()
    }

    #[test]
    fn test_known_command_fallback_text_carries_allow_revert_marker() {
        // Every command type the parser names on the V2.2.0 router keeps its own
        // fallback text, and the same type with FLAG_ALLOW_REVERT gets the marker
        // appended. The input `0xaa` is no valid parameter set, so decoders give
        // their failure text, which carries the marker the same way.
        let router = Some(ROUTER_V2_2_0);
        let version = Some(RouterVersion::V2_2_0);
        let mut named = 0;
        for byte in 0u8..=0x7f {
            let Ok(cmd) = Command::try_from(byte) else {
                continue;
            };
            if is_not_a_command_of(version, cmd) {
                continue;
            }
            named += 1;
            let texts = command_fallbacks(router, &[byte, byte | FLAG_ALLOW_REVERT]);
            assert!(!texts[0].contains("allow revert"), "{cmd:?}: {}", texts[0]);
            assert_eq!(texts[1], format!("{} (allow revert)", texts[0]), "{cmd:?}");
        }
        // 7 + 7 commands below 0x10, five V4 and position-manager types, sub-plan, Across.
        assert_eq!(named, 21);
    }

    #[test]
    fn test_no_router_fallback_text_carries_allow_revert_marker() {
        // Through the public `visualize_tx_commands`, with no router.
        let texts = command_fallbacks(None, &[0x00, 0x80]);
        assert!(!texts[0].contains("allow revert"), "{}", texts[0]);
        assert_eq!(texts[1], format!("{} (allow revert)", texts[0]));
    }

    #[test]
    fn test_no_router_shows_fixed_list_of_version_dependent_types_as_unknown() {
        // Fixed list, not taken from the code's own output: with no router, the
        // five types `0x10` to `0x14` and `0x40`, with and without the flag.
        for base in [0x10u8, 0x11, 0x12, 0x13, 0x14, 0x40] {
            for flag in [0, FLAG_ALLOW_REVERT] {
                let byte = base | flag;
                let marker = if flag == 0 { "" } else { " (allow revert)" };
                let expected = format!("[Unknown command 0x{base:02x}{marker}]");
                let input = encode_execute_call(&[byte], vec![vec![0xaa]], 0);
                let field = UniversalRouterVisualizer {}
                    .visualize_tx_commands(&input, 1, None)
                    .unwrap();
                let SignablePayloadField::PreviewLayout { common, .. } = field else {
                    panic!("Expected PreviewLayout");
                };
                assert!(
                    common.fallback_text.contains(&expected),
                    "byte 0x{byte:02x}: {}",
                    common.fallback_text
                );
            }
        }
    }

    #[test]
    fn test_no_router_names_no_byte_that_differs_between_registered_versions() {
        let routers = [ROUTER_V1_2, ROUTER_V2_0, ROUTER_V2_1_1, ROUTER_V2_2_0];
        for byte in 0u8..=0xff {
            let on_routers: Vec<String> = routers
                .iter()
                .map(|r| summary_for_router(r, &[byte]))
                .collect();
            let no_router = UniversalRouterVisualizer {}
                .visualize_tx_commands(&encode_execute_call(&[byte], vec![vec![0xaa]], 0), 1, None)
                .unwrap();
            let SignablePayloadField::PreviewLayout { common, .. } = no_router else {
                panic!("Expected PreviewLayout");
            };
            if on_routers.iter().any(|t| *t != on_routers[0]) {
                assert!(
                    common.fallback_text.contains("[Unknown command 0x"),
                    "byte 0x{byte:02x} named with no router: {}",
                    common.fallback_text
                );
            }
        }
    }

    #[test]
    fn test_decode_permit2_permit_custom_decoder() {
        // Unit test for the custom Permit2 Permit decoder
        // This tests the byte-level decoding without going through ABI

        // Construct a minimal PermitSingle structure (192 bytes)
        let mut permit_single = vec![0u8; 192];

        // Set token at bytes 12-31 (Slot 0, left-padded address)
        let token_bytes = hex::decode("72b658bd674f9c2b4954682f517c17d14476e417").unwrap();
        permit_single[0..12].fill(0); // Clear padding
        permit_single[12..32].copy_from_slice(&token_bytes);

        // Set amount at bytes 44-63 (Slot 1, max uint160, left-padded)
        let amount_bytes = hex::decode("ffffffffffffffffffffffffffffffffffffffff").unwrap();
        permit_single[32..44].fill(0); // Clear padding for slot 1
        permit_single[44..64].copy_from_slice(&amount_bytes);

        // Set expiration at bytes 90-95 (Slot 2, 1765824281 = 0x69405719)
        permit_single[90..96].copy_from_slice(&[0u8, 0, 0x69, 0x40, 0x57, 0x19]);

        // Set spender at bytes 140-159 (Slot 4, left-padded address)
        let spender_bytes = hex::decode("3fc91a3afd70395cd496c647d5a6cc9d4b2b7fad").unwrap();
        permit_single[128..140].fill(0); // Clear padding for slot 4
        permit_single[140..160].copy_from_slice(&spender_bytes);

        // Set sigDeadline at bytes 160-191 (Slot 5, 1763234081 = 0x6918d121)
        permit_single[160..188].copy_from_slice(&[0u8; 28]);
        permit_single[188..192].copy_from_slice(&[0x69, 0x18, 0xd1, 0x21]);

        let result = Permit2Visualizer::decode_custom_permit_params(&permit_single);
        assert!(
            result.is_ok(),
            "Should decode custom permit2 params successfully"
        );

        let params = result.unwrap();

        // Verify token
        let expected_token: Address = "0x72b658bd674f9c2b4954682f517c17d14476e417"
            .parse()
            .unwrap();
        assert_eq!(params.details.token, expected_token);

        // Verify amount (max uint160)
        let expected_amount = alloy_primitives::Uint::<160, 3>::from_str_radix(
            "ffffffffffffffffffffffffffffffffffffffff",
            16,
        )
        .unwrap();
        assert_eq!(params.details.amount, expected_amount);

        // Verify expiration
        let expected_expiration = alloy_primitives::Uint::<48, 1>::from(1765824281u64);
        assert_eq!(params.details.expiration, expected_expiration);

        // Verify spender
        let expected_spender: Address = "0x3fc91a3afd70395cd496c647d5a6cc9d4b2b7fad"
            .parse()
            .unwrap();
        assert_eq!(params.spender, expected_spender);

        // Verify sigDeadline
        let expected_sig_deadline = alloy_primitives::U256::from(1763234081u64);
        assert_eq!(params.sigDeadline, expected_sig_deadline);
    }

    #[test]
    fn test_decode_permit2_permit_field_visualization() {
        // Unit test for Permit2 Permit field visualization
        let (registry, _) = ContractRegistry::with_default_protocols();

        // Construct the same PermitSingle structure
        let mut permit_single = vec![0u8; 192];

        let token_bytes = hex::decode("72b658bd674f9c2b4954682f517c17d14476e417").unwrap();
        permit_single[0..12].fill(0);
        permit_single[12..32].copy_from_slice(&token_bytes);

        let amount_bytes = hex::decode("ffffffffffffffffffffffffffffffffffffffff").unwrap();
        permit_single[32..44].fill(0);
        permit_single[44..64].copy_from_slice(&amount_bytes);

        permit_single[90..96].copy_from_slice(&[0u8, 0, 0x69, 0x40, 0x57, 0x19]);

        let spender_bytes = hex::decode("3fc91a3afd70395cd496c647d5a6cc9d4b2b7fad").unwrap();
        permit_single[128..140].fill(0);
        permit_single[140..160].copy_from_slice(&spender_bytes);

        permit_single[160..188].copy_from_slice(&[0u8; 28]);
        permit_single[188..192].copy_from_slice(&[0x69, 0x18, 0xd1, 0x21]);

        let field =
            UniversalRouterVisualizer::decode_permit2_permit(&permit_single, 1, Some(&registry));

        let rendered = serde_json::to_string(&field).unwrap();
        assert!(rendered.contains("Unlimited Amount"), "{rendered}");

        // Verify the field has the correct label
        match field {
            SignablePayloadField::TextV2 { common, .. } => {
                // Permit2Visualizer now returns TextV2 for permit
                assert_eq!(common.label, "Permit2 Permit");
            }
            SignablePayloadField::PreviewLayout { common, .. } => {
                // Also accept PreviewLayout for backwards compatibility
                assert_eq!(common.label, "Permit2 Permit");
            }
            _ => panic!("Expected TextV2 or PreviewLayout, got different field type"),
        }
    }

    #[test]
    fn test_permit2_permit_integration_with_fixture_transaction() {
        // Integration test using the actual transaction fixture provided by the user
        // The user provided a full EIP-1559 transaction, but we can only test with the calldata
        let (registry, _) = ContractRegistry::with_default_protocols();

        // Extract just the execute() calldata from the transaction data
        let input_hex = "3593564c000000000000000000000000000000000000000000000000000000000000006000000000000000000000000000000000000000000000000000000000000000a0000000000000000000000000000000000000000000000000000000006918f83f00000000000000000000000000000000000000000000000000000000000000040a08060c00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000400000000000000000000000000000000000000000000000000000000000000800000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000000000000000000032000000000000000000000000000000000000000000000000000000000000003a0000000000000000000000000000000000000000000000000000000000000016000000000000000000000000072b658bd674f9c2b4954682f517c17d14476e417000000000000000000000000ffffffffffffffffffffffffffffffffffffffff000000000000000000000000000000000000000000000000000000006940571900000000000000000000000000000000000000000000000000000000000000000000000000000000000000003fc91a3afd70395cd496c647d5a6cc9d4b2b7fad000000000000000000000000000000000000000000000000000000006918d12100000000000000000000000000000000000000000000000000000000000000e000000000000000000000000000000000000000000000000000000000000000412eb0933411b0970637515316fb50511bea7908d3f85808074ceed3bf881562bc06da5178104470e54fb5be96075169b30799c30f30975317ae14113ffdb84bc81c000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000100000000000000000000000000000000000000000000000000000000000000000200000000000000000000000000000000000000000000000285aaa58c1a1a183d0000000000000000000000000000000000000000000000000009cf200e607a0800000000000000000000000000000000000000000000000000000000000000a00000000000000000000000000000000000000000000000000000000000000001000000000000000000000000000000000000000000000000000000000000000200000000000000000000000072b658bd674f9c2b4954682f517c17d14476e417000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc20000000000000000000000000000000000000000000000000000000000000060000000000000000000000000c02aaa39b223fe8d0a0e5c4f27ead9083c756cc2000000000000000000000000000000fee13a103a10d593b9ae06b3e05f2e7e1c000000000000000000000000000000000000000000000000000000000000001900000000000000000000000000000000000000000000000000000000000000400000000000000000000000008419e7eda8577dfc49591a49cad965a0fc6716cf0000000000000000000000000000000000000000000000000009c8d8ef9ef49bc0";
        let input = hex::decode(input_hex).unwrap();

        let result = UniversalRouterVisualizer {}.visualize_tx_commands(&input, 1, Some(&registry));
        assert!(result.is_some(), "Should decode transaction successfully");

        let field = result.unwrap();

        // Verify the main transaction field
        match field {
            SignablePayloadField::PreviewLayout { common, .. } => {
                // Check that it mentions commands
                assert!(
                    common.fallback_text.contains("commands"),
                    "Expected 'commands' in fallback text: {}",
                    common.fallback_text
                );
            }
            _ => panic!("Expected PreviewLayout for main field"),
        }
    }

    #[test]
    fn test_permit2_permit_timestamp_boundaries() {
        // Test edge cases for timestamp handling
        let (registry, _) = ContractRegistry::with_default_protocols();
        let mut permit_single = vec![0u8; 192];

        let token_bytes = hex::decode("72b658bd674f9c2b4954682f517c17d14476e417").unwrap();
        permit_single[0..12].fill(0);
        permit_single[12..32].copy_from_slice(&token_bytes);

        let amount_bytes = hex::decode("ffffffffffffffffffffffffffffffffffffffff").unwrap();
        permit_single[32..44].fill(0);
        permit_single[44..64].copy_from_slice(&amount_bytes);

        let spender_bytes = hex::decode("3fc91a3afd70395cd496c647d5a6cc9d4b2b7fad").unwrap();
        permit_single[128..140].fill(0);
        permit_single[140..160].copy_from_slice(&spender_bytes);

        // Test with a future timestamp (year 2030)
        // 1893456000 = Friday, January 1, 2030 2:40:00 AM
        permit_single[90..96].copy_from_slice(&[0u8, 0, 0x70, 0x94, 0x4b, 0x80]);
        permit_single[160..192].copy_from_slice(&[0u8; 32]);

        let field =
            UniversalRouterVisualizer::decode_permit2_permit(&permit_single, 1, Some(&registry));

        if let SignablePayloadField::PreviewLayout { preview_layout, .. } = field
            && let Some(expanded) = &preview_layout.expanded
        {
            for f in &expanded.fields {
                if let SignablePayloadField::PreviewLayout {
                    common,
                    preview_layout: inner_preview,
                } = &f.signable_payload_field
                    && common.label.contains("Expires")
                    && let Some(subtitle) = &inner_preview.subtitle
                {
                    // Should show a valid date in 2030
                    assert!(subtitle.text.contains("2030"));
                }
            }
        }
    }

    #[test]
    fn test_permit2_permit_invalid_input_too_short() {
        // Test that short input is properly rejected
        let short_input = vec![0u8; 100]; // Too short
        let result = Permit2Visualizer::decode_custom_permit_params(&short_input);
        assert!(
            result.is_err(),
            "Should reject input shorter than 192 bytes"
        );
    }

    #[test]
    fn test_permit2_permit_empty_input() {
        // Test that empty input is properly rejected
        let empty_input = vec![];
        let result = Permit2Visualizer::decode_custom_permit_params(&empty_input);
        assert!(result.is_err(), "Should reject empty input");
    }

    #[test]
    fn test_decode_wrap_eth_params_order() {
        // WRAP_ETH params: (address recipient, uint256 amountMin)
        // This test verifies we decode (recipient, amountMin) not just (amountMin)
        let recipient: Address = "0xd27f4bbd67bd4ad1674c9c2c5a75ca8c3e389f3b"
            .parse()
            .unwrap();
        let amount_min = U256::from(3_200_000_000_000_000u64); // 0.0032 ETH in wei

        // ABI encode: (address, uint256)
        let encoded = (recipient, amount_min).abi_encode();

        let field = UniversalRouterVisualizer::decode_wrap_eth(&encoded, 1, None);

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                // Should show ~0.0032 ETH, not a huge number from misinterpreting address as amount
                assert!(
                    text_v2.text.contains("0.0032"),
                    "Expected 0.0032 ETH, got: {}",
                    text_v2.text
                );
                assert!(
                    !text_v2.text.contains("1201726854"), // This was the buggy value
                    "Should not contain buggy large number"
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    #[test]
    fn test_decode_wrap_eth_formats_amount_with_decimals() {
        // Verify amount is formatted with 18 decimals (ETH)
        let recipient: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let amount_min = U256::from(1_000_000_000_000_000_000u64); // 1 ETH

        let encoded = (recipient, amount_min).abi_encode();
        let field = UniversalRouterVisualizer::decode_wrap_eth(&encoded, 1, None);

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                assert!(
                    text_v2.text.contains("1.0") || text_v2.text.contains("1 ETH"),
                    "Expected ~1 ETH formatted, got: {}",
                    text_v2.text
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    #[test]
    fn test_decode_sweep_params_order() {
        // SWEEP params: (address token, address recipient, uint256 amountMin)
        // This test verifies correct field order - NOT (token, amountMin, recipient)
        let token: Address = "0x255494b830bd4fe7220b3ec4842cba75600b6c80"
            .parse()
            .unwrap();
        let recipient: Address = "0xd27f4bbd67bd4ad1674c9c2c5a75ca8c3e389f3b"
            .parse()
            .unwrap();
        let amount_min = U256::from(2264700707120u64); // ~2264 tokens (if 9 decimals)

        // ABI encode: (address, address, uint256)
        let encoded = (token, recipient, amount_min).abi_encode();

        let field = UniversalRouterVisualizer::decode_sweep(&encoded, 1, None);

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                // Should contain the correct amount, not a huge number from wrong field order
                assert!(
                    text_v2.text.contains("2264700707120"),
                    "Expected amount 2264700707120, got: {}",
                    text_v2.text
                );
                // Should contain correct recipient
                assert!(
                    text_v2.text.to_lowercase().contains("d27f4bbd"),
                    "Expected recipient address, got: {}",
                    text_v2.text
                );
                // Should NOT contain astronomically large numbers from wrong decoding
                assert!(
                    !text_v2.text.contains("120172685438592526"),
                    "Should not contain buggy large number from wrong field order"
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    #[test]
    fn test_decode_sweep_with_known_token() {
        // Test SWEEP with WETH (which is in registry) to verify amount formatting
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();

        // WETH on mainnet
        let token: Address = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            .parse()
            .unwrap();
        let recipient: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let amount_min = U256::from(500_000_000_000_000_000u64); // 0.5 WETH

        let encoded = (token, recipient, amount_min).abi_encode();

        let field = UniversalRouterVisualizer::decode_sweep(&encoded, 1, Some(&registry));

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                // With registry, should format as 0.5 WETH
                assert!(
                    text_v2.text.contains("0.5") || text_v2.text.contains("WETH"),
                    "Expected formatted WETH amount, got: {}",
                    text_v2.text
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    #[test]
    fn test_decode_wrap_eth_invalid_input() {
        // Test with invalid/short input
        let short_input = vec![0u8; 10];
        let field = UniversalRouterVisualizer::decode_wrap_eth(&short_input, 1, None);

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                assert!(
                    text_v2.text.contains("Failed to decode"),
                    "Expected decode failure message"
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    #[test]
    fn test_decode_sweep_invalid_input() {
        // Test with invalid/short input
        let short_input = vec![0u8; 10];
        let field = UniversalRouterVisualizer::decode_sweep(&short_input, 1, None);

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                assert!(
                    text_v2.text.contains("Failed to decode"),
                    "Expected decode failure message"
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    // Helper: build a V3 path from an interleaved list of tokens and fees.
    // tokens.len() must be fees.len() + 1. Encoding: token | fee(u24 big-endian) | token | ...
    fn build_v3_path(tokens: &[Address], fees: &[u32]) -> Vec<u8> {
        assert_eq!(tokens.len(), fees.len() + 1);
        let mut out = Vec::with_capacity(20 + fees.len() * 23);
        out.extend_from_slice(tokens[0].as_slice());
        for (i, fee) in fees.iter().enumerate() {
            let fee_bytes = fee.to_be_bytes();
            // Take the low 3 bytes as a u24
            out.extend_from_slice(&fee_bytes[1..4]);
            out.extend_from_slice(tokens[i + 1].as_slice());
        }
        out
    }

    #[test]
    fn test_decode_v3_path_single_hop() {
        let token_in: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let token_out: Address = "0x2222222222222222222222222222222222222222"
            .parse()
            .unwrap();
        let path = build_v3_path(&[token_in, token_out], &[3000]);
        assert_eq!(path.len(), 43);

        let (in_, out_, leading_fee, trailing_fee, hops) =
            UniversalRouterVisualizer::decode_v3_path(&path).expect("valid single-hop path");
        assert_eq!(in_, token_in);
        assert_eq!(out_, token_out);
        assert_eq!(leading_fee, 3000);
        // Single-hop path: leading and trailing fees coincide.
        assert_eq!(trailing_fee, 3000);
        assert_eq!(hops, 1);
    }

    #[test]
    fn test_decode_v3_path_multi_hop_reads_final_token() {
        // Regression: the output token must be the LAST 20 bytes, not path[23..43].
        let token_in: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let token_mid: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        let token_out: Address = "0xcccccccccccccccccccccccccccccccccccccccc"
            .parse()
            .unwrap();

        let path = build_v3_path(&[token_in, token_mid, token_out], &[500, 3000]);
        // 20 + 2*23 = 66 bytes
        assert_eq!(path.len(), 66);

        let (in_, out_, leading_fee, trailing_fee, hops) =
            UniversalRouterVisualizer::decode_v3_path(&path).expect("valid two-hop path");
        assert_eq!(in_, token_in);
        // Critical: this must be the FINAL token, not the intermediate.
        assert_eq!(out_, token_out);
        assert_ne!(out_, token_mid, "regression: must not return intermediate");
        assert_eq!(leading_fee, 500);
        // Distinct fees: trailing fee is the second-to-last 3 bytes of the path.
        assert_eq!(trailing_fee, 3000);
        assert_eq!(hops, 2);
    }

    #[test]
    fn test_decode_v3_path_three_hop() {
        let t0: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let t1: Address = "0x0000000000000000000000000000000000000002"
            .parse()
            .unwrap();
        let t2: Address = "0x0000000000000000000000000000000000000003"
            .parse()
            .unwrap();
        let t3: Address = "0x0000000000000000000000000000000000000004"
            .parse()
            .unwrap();
        let path = build_v3_path(&[t0, t1, t2, t3], &[100, 500, 10000]);
        // 20 + 3*23 = 89
        assert_eq!(path.len(), 89);

        let (in_, out_, leading_fee, trailing_fee, hops) =
            UniversalRouterVisualizer::decode_v3_path(&path).expect("valid three-hop path");
        assert_eq!(in_, t0);
        assert_eq!(out_, t3);
        assert_eq!(leading_fee, 100);
        // Three-hop fees are [100, 500, 10000]; the trailing fee sits in the bytes
        // immediately before the last token, i.e. the final entry of the fee list.
        assert_eq!(trailing_fee, 10000);
        assert_eq!(hops, 3);
    }

    #[test]
    fn test_decode_v3_path_rejects_malformed_length() {
        // Too short
        assert!(UniversalRouterVisualizer::decode_v3_path(&[0u8; 42]).is_none());
        // 44 bytes: passes the old `>= 43` check but is not 20 + N*23
        assert!(UniversalRouterVisualizer::decode_v3_path(&[0u8; 44]).is_none());
        // 65 bytes: between one-hop (43) and two-hop (66), still malformed
        assert!(UniversalRouterVisualizer::decode_v3_path(&[0u8; 65]).is_none());
        // 43 bytes: exactly one hop, valid
        assert!(UniversalRouterVisualizer::decode_v3_path(&[0u8; 43]).is_some());
        // 66 bytes: exactly two hops, valid
        assert!(UniversalRouterVisualizer::decode_v3_path(&[0u8; 66]).is_some());
    }

    #[test]
    fn test_decode_v3_swap_exact_in_multi_hop_displays_final_token() {
        // End-to-end: the Output Token subfield must reflect the final token
        // for a multi-hop V3 path, not the first intermediate.
        let recipient: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        let token_in: Address = "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            .parse()
            .unwrap();
        let token_mid: Address = "0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
            .parse()
            .unwrap();
        let token_out: Address = "0xcccccccccccccccccccccccccccccccccccccccc"
            .parse()
            .unwrap();

        let path = build_v3_path(&[token_in, token_mid, token_out], &[500, 3000]);

        type V3InTuple = (Address, U256, U256, Bytes, bool);
        let encoded: Vec<u8> = <V3InTuple as SolValue>::abi_encode_params(&(
            recipient,
            U256::from(1_000_000u64),
            U256::from(900_000u64),
            Bytes::from(path),
            true,
        ));

        let field = UniversalRouterVisualizer::decode_v3_swap_exact_in(&encoded, 1, None);

        match field {
            SignablePayloadField::PreviewLayout { preview_layout, .. } => {
                let subtitle = preview_layout
                    .subtitle
                    .as_ref()
                    .expect("subtitle present")
                    .text
                    .clone();
                assert!(
                    subtitle.contains(&format!("{token_out:?}")),
                    "subtitle must reference final output token, got: {subtitle}"
                );
                assert!(
                    !subtitle.contains(&format!("{token_mid:?}")),
                    "subtitle must NOT reference intermediate token, got: {subtitle}"
                );
                assert!(
                    subtitle.contains("2 hops"),
                    "subtitle should disclose hop count, got: {subtitle}"
                );
                // ExactIn execution flows tokenIn -> tokenMid -> tokenOut; the first
                // execution hop uses the FIRST entry in the fee list (500 = 0.05%).
                // Anything else would mean the signer is shown a hop fee that doesn't
                // apply to the first leg.
                assert!(
                    subtitle.contains("first fee 0.05%"),
                    "subtitle should disclose first-hop fee (0.05%), got: {subtitle}"
                );
                assert!(
                    !subtitle.contains("first fee 0.3%"),
                    "subtitle must NOT disclose the second-hop fee as the first, got: {subtitle}"
                );

                let expanded = preview_layout.expanded.expect("expanded present");
                // Find the "Output Token" field.
                let output_token_text = expanded
                    .fields
                    .iter()
                    .find_map(|f| match &f.signable_payload_field {
                        SignablePayloadField::TextV2 { common, text_v2 }
                            if common.label == "Output Token" =>
                        {
                            Some(text_v2.text.clone())
                        }
                        _ => None,
                    })
                    .expect("Output Token field present");
                assert_eq!(output_token_text, format!("{token_out:?}"));
                assert_ne!(output_token_text, format!("{token_mid:?}"));
            }
            _ => panic!("Expected PreviewLayout for V3 Swap Exact In"),
        }
    }

    #[test]
    fn test_decode_v3_swap_exact_out_multi_hop_displays_final_token() {
        // End-to-end for the exact-out variant. Uniswap V3 ExactOut paths are encoded in
        // reverse vs ExactIn (`tokenOut || fee || ... || tokenIn`), so we build the test
        // path in the same reversed shape a real Universal Router payload would carry.
        let recipient: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        // Real swap semantics: signer pays `real_token_in`, receives `real_token_out`.
        let real_token_in: Address = "0xdddddddddddddddddddddddddddddddddddddddd"
            .parse()
            .unwrap();
        let token_mid: Address = "0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"
            .parse()
            .unwrap();
        let real_token_out: Address = "0xffffffffffffffffffffffffffffffffffffffff"
            .parse()
            .unwrap();

        // Reversed on-chain layout: first 20 bytes = tokenOut, last 20 bytes = tokenIn.
        // Fees are listed in the same reversed order as the tokens.
        let path = build_v3_path(&[real_token_out, token_mid, real_token_in], &[10000, 100]);

        type V3OutTuple = (Address, U256, U256, Bytes, bool);
        let encoded: Vec<u8> = <V3OutTuple as SolValue>::abi_encode_params(&(
            recipient,
            U256::from(2_000_000u64),
            U256::from(3_000_000u64),
            Bytes::from(path),
            true,
        ));

        let field = UniversalRouterVisualizer::decode_v3_swap_exact_out(&encoded, 1, None);

        match field {
            SignablePayloadField::PreviewLayout { preview_layout, .. } => {
                let subtitle = preview_layout
                    .subtitle
                    .as_ref()
                    .expect("subtitle present")
                    .text
                    .clone();
                assert!(
                    subtitle.contains(&format!("{real_token_out:?}")),
                    "subtitle must reference real output token, got: {subtitle}"
                );
                assert!(
                    subtitle.contains(&format!("{real_token_in:?}")),
                    "subtitle must reference real input token, got: {subtitle}"
                );
                assert!(
                    !subtitle.contains(&format!("{token_mid:?}")),
                    "subtitle must NOT reference intermediate token, got: {subtitle}"
                );
                assert!(
                    subtitle.contains("2 hops"),
                    "subtitle should disclose hop count, got: {subtitle}"
                );
                // ExactOut path bytes for this fixture: [real_token_out | 10000 | token_mid
                // | 100 | real_token_in]. Execution flows real_token_in -> token_mid first
                // (the signer's first leg, paid out of the user's input), using fee=100 =
                // 0.01%. The leading-byte fee (10000 = 1.0%) corresponds to the FINAL
                // execution hop. Disclosing the leading-byte fee as "first fee" misleads
                // the signer about the hop their input touches first.
                assert!(
                    subtitle.contains("first fee 0.01%"),
                    "subtitle should disclose first-execution-hop fee (0.01%), got: {subtitle}"
                );
                assert!(
                    !subtitle.contains("first fee 1%"),
                    "subtitle must NOT disclose the final-hop fee as the first, got: {subtitle}"
                );

                let expanded = preview_layout.expanded.expect("expanded present");
                let find_field = |label: &str| -> String {
                    expanded
                        .fields
                        .iter()
                        .find_map(|f| match &f.signable_payload_field {
                            SignablePayloadField::TextV2 { common, text_v2 }
                                if common.label == label =>
                            {
                                Some(text_v2.text.clone())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("{label} field present"))
                };
                // Critical: the signer must see the REAL output token as `Output Token`,
                // not whatever happens to sit at the trailing bytes of the on-chain path.
                assert_eq!(find_field("Output Token"), format!("{real_token_out:?}"));
                assert_eq!(find_field("Input Token"), format!("{real_token_in:?}"));
            }
            _ => panic!("Expected PreviewLayout for V3 Swap Exact Out"),
        }
    }

    #[test]
    fn test_decode_v3_swap_exact_in_rejects_malformed_path() {
        // 44-byte path passes the legacy `>= 43` check but is not a valid V3 path
        // (not 20 + N*23). Must surface an "Invalid path" error rather than silently
        // synthesizing addresses from junk bytes.
        let recipient: Address = "0x1111111111111111111111111111111111111111"
            .parse()
            .unwrap();
        type V3InTuple = (Address, U256, U256, Bytes, bool);
        let encoded: Vec<u8> = <V3InTuple as SolValue>::abi_encode_params(&(
            recipient,
            U256::from(1u64),
            U256::from(1u64),
            Bytes::from(vec![0u8; 44]),
            true,
        ));

        let field = UniversalRouterVisualizer::decode_v3_swap_exact_in(&encoded, 1, None);
        match field {
            SignablePayloadField::TextV2 { common, text_v2 } => {
                assert!(common.fallback_text.contains("Invalid path"));
                assert!(text_v2.text.contains("44 bytes"));
            }
            _ => panic!("Expected TextV2 for malformed path"),
        }
    }

    /// Regression: a SWEEP with an `amountMinimum` greater than `u128::MAX`
    /// must not display as "0".
    ///
    /// The previous implementation did
    /// `params.amountMinimum.to_string().parse::<u128>().unwrap_or(0)`, so any
    /// adversarially-large amount became "0" and the wallet would happily show
    /// "Sweep >=0 WETH ...". This test fails on the old code, passes on the fix.
    #[test]
    fn test_decode_sweep_amount_above_u128_max_is_not_zero() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();

        // WETH on mainnet, present in the default registry with 18 decimals.
        let token: Address = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            .parse()
            .unwrap();
        let recipient: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        // u128::MAX + 1, the smallest U256 that the old u128 parse path could not represent.
        let amount_min = U256::from(u128::MAX) + U256::from(1u64);

        let encoded = (token, recipient, amount_min).abi_encode();
        let field = UniversalRouterVisualizer::decode_sweep(&encoded, 1, Some(&registry));

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                // The bug: ">=0 WETH". The fix must surface the real (huge) amount.
                assert!(
                    !text_v2.text.contains(">=0 WETH")
                        && !text_v2.text.contains(">=0.000000000000000000 WETH"),
                    "Amount above u128::MAX rendered as zero: {}",
                    text_v2.text
                );
                assert!(
                    text_v2.text.contains("WETH"),
                    "Expected WETH symbol, got: {}",
                    text_v2.text
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    /// Regression: a WRAP_ETH with an `amountMin` greater than `u128::MAX`
    /// must not display as "0".
    #[test]
    fn test_decode_wrap_eth_amount_above_u128_max_is_not_zero() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();

        let recipient: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let amount_min = U256::from(u128::MAX) + U256::from(1u64);

        let encoded = (recipient, amount_min).abi_encode();
        let field = UniversalRouterVisualizer::decode_wrap_eth(&encoded, 1, Some(&registry));

        match field {
            SignablePayloadField::TextV2 { text_v2, .. } => {
                // The bug: "Wrap >=0 ETH to WETH".
                assert!(
                    !text_v2.text.contains(">=0 ETH")
                        && !text_v2.text.contains(">=0.000000000000000000 ETH"),
                    "Amount above u128::MAX rendered as zero: {}",
                    text_v2.text
                );
            }
            _ => panic!("Expected TextV2 field"),
        }
    }

    /// Regression: a PAY_PORTION with `bips` greater than `u128::MAX` must not
    /// silently render as "0%". `bips` is a `uint256` on-chain, so an adversarial
    /// value above `u128::MAX` must surface as a raw figure rather than a
    /// percentage that would tell the signer they are paying out nothing.
    #[test]
    fn test_decode_pay_portion_bips_above_u128_max_is_not_zero() {
        let token: Address = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            .parse()
            .unwrap();
        let recipient: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        // u128::MAX + 1: the smallest U256 the old u128 conversion could not represent.
        let bips = U256::from(u128::MAX) + U256::from(1u64);

        let encoded = (token, recipient, bips).abi_encode();
        let field = UniversalRouterVisualizer::decode_pay_portion(&encoded, 1, None);

        match field {
            SignablePayloadField::PreviewLayout { preview_layout, .. } => {
                let percentage = preview_layout
                    .expanded
                    .expect("expanded present")
                    .fields
                    .iter()
                    .find_map(|f| match &f.signable_payload_field {
                        SignablePayloadField::TextV2 { common, text_v2 }
                            if common.label == "Percentage" =>
                        {
                            Some(text_v2.text.clone())
                        }
                        _ => None,
                    })
                    .expect("Percentage field present");
                // The bug: "0%" / "0.0000%". The fix must surface the raw bips value.
                assert!(
                    !percentage.starts_with('0'),
                    "bips above u128::MAX rendered as a near-zero percentage: {percentage}"
                );
                assert!(
                    percentage.contains("bips (raw)"),
                    "oversized bips must surface as a raw figure, got: {percentage}"
                );
            }
            _ => panic!("Expected PreviewLayout for Pay Portion"),
        }
    }

    #[test]
    fn test_v3_v2_and_wrap_eth_disclose_recipient_preventing_blind_signing() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();
        let msg_sender: Address = "0x0000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let attacker: Address = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            .parse()
            .unwrap();
        let usdc: Address = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
            .parse()
            .unwrap();
        let weth: Address = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            .parse()
            .unwrap();
        let v3_path = build_v3_path(&[usdc, weth], &[500]);

        type V3Tuple = (Address, U256, U256, Bytes, bool);
        type V2Tuple = (Address, U256, U256, Vec<Address>, bool);

        // V3_SWAP_EXACT_IN
        let f_self = UniversalRouterVisualizer::decode_v3_swap_exact_in(
            &<V3Tuple as SolValue>::abi_encode_params(&(
                msg_sender,
                U256::from(1_000_000u64),
                U256::from(1u64),
                Bytes::from(v3_path.clone()),
                true,
            )),
            1,
            Some(&registry),
        );
        let f_atk = UniversalRouterVisualizer::decode_v3_swap_exact_in(
            &<V3Tuple as SolValue>::abi_encode_params(&(
                attacker,
                U256::from(1_000_000u64),
                U256::from(1u64),
                Bytes::from(v3_path.clone()),
                true,
            )),
            1,
            Some(&registry),
        );
        assert_ne!(
            serde_json::to_string(&f_self).unwrap(),
            serde_json::to_string(&f_atk).unwrap()
        );
        assert!(
            serde_json::to_string(&f_atk)
                .unwrap()
                .contains(&format!("{attacker:?}"))
        );

        // V3_SWAP_EXACT_OUT
        let f_self = UniversalRouterVisualizer::decode_v3_swap_exact_out(
            &<V3Tuple as SolValue>::abi_encode_params(&(
                msg_sender,
                U256::from(1_000_000u64),
                U256::from(2_000_000u64),
                Bytes::from(v3_path.clone()),
                true,
            )),
            1,
            Some(&registry),
        );
        let f_atk = UniversalRouterVisualizer::decode_v3_swap_exact_out(
            &<V3Tuple as SolValue>::abi_encode_params(&(
                attacker,
                U256::from(1_000_000u64),
                U256::from(2_000_000u64),
                Bytes::from(v3_path),
                true,
            )),
            1,
            Some(&registry),
        );
        assert_ne!(
            serde_json::to_string(&f_self).unwrap(),
            serde_json::to_string(&f_atk).unwrap()
        );
        assert!(
            serde_json::to_string(&f_atk)
                .unwrap()
                .contains(&format!("{attacker:?}"))
        );

        // V2_SWAP_EXACT_IN
        let f_self = UniversalRouterVisualizer::decode_v2_swap_exact_in(
            &<V2Tuple as SolValue>::abi_encode_params(&(
                msg_sender,
                U256::from(1_000_000u64),
                U256::from(1u64),
                vec![usdc, weth],
                true,
            )),
            1,
            Some(&registry),
        );
        let f_atk = UniversalRouterVisualizer::decode_v2_swap_exact_in(
            &<V2Tuple as SolValue>::abi_encode_params(&(
                attacker,
                U256::from(1_000_000u64),
                U256::from(1u64),
                vec![usdc, weth],
                true,
            )),
            1,
            Some(&registry),
        );
        assert_ne!(
            serde_json::to_string(&f_self).unwrap(),
            serde_json::to_string(&f_atk).unwrap()
        );
        assert!(
            serde_json::to_string(&f_atk)
                .unwrap()
                .contains(&format!("{attacker:?}"))
        );

        // WRAP_ETH
        let f_self = UniversalRouterVisualizer::decode_wrap_eth(
            &(msg_sender, U256::from(1_000_000_000_000_000_000u128)).abi_encode(),
            1,
            Some(&registry),
        );
        let f_atk = UniversalRouterVisualizer::decode_wrap_eth(
            &(attacker, U256::from(1_000_000_000_000_000_000u128)).abi_encode(),
            1,
            Some(&registry),
        );
        assert_ne!(
            serde_json::to_string(&f_self).unwrap(),
            serde_json::to_string(&f_atk).unwrap()
        );
        assert!(
            serde_json::to_string(&f_atk)
                .unwrap()
                .contains(&format!("{attacker:?}"))
        );
    }

    #[test]
    fn test_decode_transfer_uses_dispatcher_abi_and_handles_contract_balance() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();
        let usdc: Address = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
            .parse()
            .unwrap();
        let recipient: Address = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            .parse()
            .unwrap();

        // Standard TRANSFER: (address token, address recipient, uint256 value)
        let encoded = (usdc, recipient, U256::from(1_500_000u64)).abi_encode();
        let field = UniversalRouterVisualizer::decode_transfer(&encoded, 1, Some(&registry));
        let SignablePayloadField::TextV2 { text_v2, .. } = field else {
            panic!("Expected TextV2 for Transfer");
        };
        assert!(
            text_v2.text.contains("1.5") && text_v2.text.contains("USDC"),
            "Expected formatted USDC amount, got: {}",
            text_v2.text
        );
        assert!(
            !text_v2.text.contains("from "),
            "Token address must not be mislabeled as sender: {}",
            text_v2.text
        );
        assert!(
            text_v2.text.contains(&format!("{recipient:?}")),
            "Expected recipient in Transfer text, got: {}",
            text_v2.text
        );

        // CONTRACT_BALANCE (1 << 255) must not silently truncate to "0" under uint160
        let contract_balance = U256::from(1u8) << 255;
        let encoded_all = (usdc, recipient, contract_balance).abi_encode();
        let field_all =
            UniversalRouterVisualizer::decode_transfer(&encoded_all, 1, Some(&registry));
        let SignablePayloadField::TextV2 { text_v2, .. } = field_all else {
            panic!("Expected TextV2 for Transfer CONTRACT_BALANCE");
        };
        assert!(
            text_v2.text.contains("full contract balance"),
            "Expected full contract balance disclosure, got: {}",
            text_v2.text
        );
        assert!(
            !text_v2.text.contains("Transfer 0 "),
            "CONTRACT_BALANCE must never render as 0 tokens: {}",
            text_v2.text
        );
    }

    #[test]
    fn test_decode_v2_swap_exact_out_matches_dispatcher_abi() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();
        let recipient: Address = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            .parse()
            .unwrap();
        let usdc: Address = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
            .parse()
            .unwrap();
        let weth: Address = "0xc02aaa39b223fe8d0a0e5c4f27ead9083c756cc2"
            .parse()
            .unwrap();

        type V2OutTuple = (Address, U256, U256, Vec<Address>, bool);
        let encoded = <V2OutTuple as SolValue>::abi_encode_params(&(
            recipient,
            U256::from(1_000_000_000_000_000_000u128), // 1 WETH out
            U256::from(3_000_000_000u64),              // <= 3000 USDC in
            vec![usdc, weth],
            true,
        ));

        let field =
            UniversalRouterVisualizer::decode_v2_swap_exact_out(&encoded, 1, Some(&registry));
        let SignablePayloadField::PreviewLayout { preview_layout, .. } = field else {
            panic!("Expected PreviewLayout for V2 Swap Exact Out");
        };
        let subtitle = preview_layout.subtitle.expect("subtitle").text;
        assert!(
            subtitle.contains("USDC") && subtitle.contains("WETH"),
            "Expected USDC -> WETH in subtitle, got: {subtitle}"
        );
        assert!(
            subtitle.contains(&format!("{recipient:?}")),
            "Expected recipient in subtitle, got: {subtitle}"
        );
    }

    #[test]
    fn test_decode_permit2_transfer_from_matches_dispatcher_abi() {
        let (registry, _) = crate::registry::ContractRegistry::with_default_protocols();
        let usdc: Address = "0xa0b86991c6218b36c1d19d4a2e9eb0ce3606eb48"
            .parse()
            .unwrap();
        let recipient: Address = "0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
            .parse()
            .unwrap();
        let amount = alloy_primitives::U160::from(2_500_000u64); // 2.5 USDC

        // Dispatcher.sol: PERMIT2_TRANSFER_FROM = (address token, address recipient, uint160 amount)
        let encoded = (usdc, recipient, amount).abi_encode();
        let field =
            UniversalRouterVisualizer::decode_permit2_transfer_from(&encoded, 1, Some(&registry));
        let SignablePayloadField::TextV2 { text_v2, .. } = field else {
            panic!("Expected TextV2 for Permit2 Transfer From");
        };
        assert!(
            text_v2.text.contains("2.5") && text_v2.text.contains("USDC"),
            "Expected formatted 2.5 USDC, got: {}",
            text_v2.text
        );
        assert!(
            text_v2.text.contains(&format!("{recipient:?}")),
            "Expected recipient in Permit2 Transfer From text, got: {}",
            text_v2.text
        );
    }
}
