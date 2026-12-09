//! ABI-based function call decoder
//!
//! Decodes function calls using compile-time embedded ABIs.
//! Converts function calldata into structured visualizations.
//!
//! Uses alloy-dyn-abi for runtime type parsing and decoding, supporting
//! all Solidity types including arrays, tuples, structs, and nested types.

use std::sync::Arc;

use alloy_dyn_abi::{DynSolType, DynSolValue, Specifier};
use alloy_json_abi::{Function, JsonAbi};

use visualsign::encodings::escape_display_text;
use visualsign::{
    AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
    SignablePayloadFieldListLayout, SignablePayloadFieldPreviewLayout, SignablePayloadFieldTextV2,
};

use crate::registry::ContractRegistry;

/// Formats a DynSolValue into a human-readable string
fn format_dyn_sol_value(value: &DynSolValue) -> String {
    format_value(value, false)
}

/// Inside a composite, strings are quoted (with `"` escaped) so their content
/// can't pose as a separator or a sibling field.
fn format_value(value: &DynSolValue, nested: bool) -> String {
    match value {
        DynSolValue::Address(addr) => format!("{addr:?}"),
        DynSolValue::Uint(val, _bits) => val.to_string(),
        DynSolValue::Int(val, _bits) => val.to_string(),
        DynSolValue::Bool(b) => b.to_string(),
        DynSolValue::Bytes(bytes) => format!("0x{}", hex::encode(bytes)),
        DynSolValue::FixedBytes(bytes, _size) => format!("0x{}", hex::encode(bytes)),
        DynSolValue::String(s) if nested => {
            format!("\"{}\"", escape_display_text(s).replace('"', "%22"))
        }
        DynSolValue::String(s) => escape_display_text(s),
        DynSolValue::Array(values) | DynSolValue::FixedArray(values) => {
            format!("[{}]", format_items(values))
        }
        DynSolValue::Tuple(values) => format!("({})", format_items(values)),
        DynSolValue::Function(func) => format!("0x{}", hex::encode(func.0)),
        // EIP-712 struct: render like a tuple, with field names where known.
        // The struct name comes from the ABI's free-form `internalType`, so it
        // is shown only when it is an identifier.
        DynSolValue::CustomStruct {
            name,
            prop_names,
            tuple,
        } => {
            let formatted: Vec<String> = tuple
                .iter()
                .enumerate()
                .map(|(i, v)| match prop_names.get(i) {
                    Some(prop) if is_identifier(prop) => {
                        format!("{prop}: {}", format_value(v, true))
                    }
                    _ => format_value(v, true),
                })
                .collect();
            let name = if is_identifier(name) {
                name.as_str()
            } else {
                ""
            };
            format!("{name}({})", formatted.join(", "))
        }
    }
}

fn format_items(values: &[DynSolValue]) -> String {
    let formatted: Vec<String> = values.iter().map(|v| format_value(v, true)).collect();
    formatted.join(", ")
}

fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Decodes function calls using a JSON ABI
pub struct AbiDecoder {
    abi: Arc<JsonAbi>,
}

impl AbiDecoder {
    /// Creates a new decoder for the given ABI
    pub fn new(abi: Arc<JsonAbi>) -> Self {
        Self { abi }
    }

    /// Finds a function by its 4-byte selector
    fn find_function_by_selector(&self, selector: &[u8; 4]) -> Option<&Function> {
        self.abi.functions().find(|f| f.selector() == *selector)
    }

    /// Decodes a function call from calldata
    ///
    /// # Arguments
    /// * `calldata` - Complete calldata including 4-byte function selector
    ///
    /// # Returns
    /// * `Ok((function_name, param_hex))` on success
    /// * `Err` if selector doesn't match any function
    pub fn decode_function(
        &self,
        calldata: &[u8],
    ) -> Result<(String, String), Box<dyn std::error::Error>> {
        if calldata.len() < 4 {
            return Err("Calldata too short for function selector".into());
        }

        let selector: [u8; 4] = calldata[0..4].try_into()?;
        let function = self
            .find_function_by_selector(&selector)
            .ok_or("Function selector not found in ABI")?;

        let input_data = &calldata[4..];
        let param_hex = hex::encode(input_data);

        Ok((function.name.clone(), param_hex))
    }

    /// Creates a PreviewLayout visualization for a function call
    pub fn visualize(
        &self,
        calldata: &[u8],
        _chain_id: u64,
        _registry: Option<&ContractRegistry>,
    ) -> Result<SignablePayloadField, Box<dyn std::error::Error>> {
        if calldata.len() < 4 {
            return Err("Calldata too short".into());
        }

        let selector: [u8; 4] = calldata[0..4].try_into()?;
        let function = self
            .find_function_by_selector(&selector)
            .ok_or("Function not found")?;

        let input_data = &calldata[4..];

        let mut expanded_fields = Vec::new();

        // Only decode if there are parameters
        if !function.inputs.is_empty() {
            // Parse all parameter types
            let param_types: Vec<DynSolType> = function
                .inputs
                .iter()
                .map(|input| {
                    input
                        .resolve()
                        .map_err(|e| format!("Failed to parse type '{}': {}", input.ty, e))
                })
                .collect::<Result<Vec<_>, _>>()?;

            // Calldata params are a tuple encoded without an outer offset word,
            // so decode them as a sequence rather than a single value.
            let tuple_type = DynSolType::Tuple(param_types);

            let decoded = tuple_type.abi_decode_params(input_data).map_err(|e| {
                format!(
                    "Failed to decode parameters: {}. Data length: {}, Data: 0x{}",
                    e,
                    input_data.len(),
                    hex::encode(input_data)
                )
            })?;

            // Extract values from the tuple
            let values = match decoded {
                DynSolValue::Tuple(vals) => vals,
                _ => return Err("Expected tuple from decode".into()),
            };

            // Build fields from decoded values
            for (i, (input, value)) in function.inputs.iter().zip(values.iter()).enumerate() {
                let param_name = if !input.name.is_empty() {
                    input.name.clone()
                } else {
                    format!("param{i}")
                };

                let formatted = format_dyn_sol_value(value);

                let field = AnnotatedPayloadField {
                    signable_payload_field: SignablePayloadField::TextV2 {
                        common: SignablePayloadFieldCommon {
                            fallback_text: formatted.clone(),
                            label: param_name,
                        },
                        text_v2: SignablePayloadFieldTextV2 { text: formatted },
                    },
                    static_annotation: None,
                    dynamic_annotation: None,
                };
                expanded_fields.push(field);
            }
        }

        // Build function signature
        let signature = function.signature();

        let title = SignablePayloadFieldTextV2 {
            text: function.name.clone(),
        };

        let subtitle = SignablePayloadFieldTextV2 {
            text: signature.clone(),
        };

        Ok(SignablePayloadField::PreviewLayout {
            common: SignablePayloadFieldCommon {
                fallback_text: signature,
                label: function.name.clone(),
            },
            preview_layout: SignablePayloadFieldPreviewLayout {
                title: Some(title),
                subtitle: Some(subtitle),
                condensed: None,
                expanded: if expanded_fields.is_empty() {
                    None
                } else {
                    Some(SignablePayloadFieldListLayout {
                        fields: expanded_fields,
                    })
                },
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{Address, U256};

    const SIMPLE_ABI: &str = r#"[
        {
            "type": "function",
            "name": "transfer",
            "inputs": [
                {"name": "to", "type": "address"},
                {"name": "amount", "type": "uint256"}
            ],
            "outputs": [{"name": "", "type": "bool"}],
            "stateMutability": "nonpayable"
        },
        {
            "type": "function",
            "name": "approve",
            "inputs": [
                {"name": "spender", "type": "address"},
                {"name": "amount", "type": "uint256"}
            ],
            "outputs": [{"name": "", "type": "bool"}],
            "stateMutability": "nonpayable"
        }
    ]"#;

    #[test]
    fn test_decoder_creation() {
        let abi: JsonAbi = serde_json::from_str(SIMPLE_ABI).expect("Failed to parse ABI");
        let decoder = AbiDecoder::new(Arc::new(abi));

        // Should be able to look up functions
        let selector = [0xa9, 0x05, 0x9c, 0xbb]; // transfer selector
        assert!(decoder.find_function_by_selector(&selector).is_some());
    }

    #[test]
    fn test_visualize_error_on_empty_calldata() {
        let abi: JsonAbi = serde_json::from_str(SIMPLE_ABI).expect("Failed to parse ABI");
        let decoder = AbiDecoder::new(Arc::new(abi));

        let result = decoder.visualize(&[], 1, None);
        assert!(result.is_err());
    }

    #[test]
    fn test_decode_transfer_with_alloy() {
        use alloy_sol_types::{SolCall, sol};

        let abi: JsonAbi = serde_json::from_str(SIMPLE_ABI).unwrap();
        let decoder = AbiDecoder::new(Arc::new(abi));

        sol! {
            interface IERC20 {
                function transfer(address to, uint256 amount) external returns (bool);
            }
        }

        let to_addr: alloy_primitives::Address = "0x1234567890123456789012345678901234567890"
            .parse()
            .unwrap();
        let call = IERC20::transferCall {
            to: to_addr,
            amount: U256::from(1_000_000u128),
        };
        let calldata = IERC20::transferCall::abi_encode(&call);

        // Test decode_function
        let (func_name, _hex) = decoder.decode_function(&calldata).expect("Decode failed");
        assert_eq!(func_name, "transfer");

        // Test visualize
        let field = decoder
            .visualize(&calldata, 1, None)
            .expect("Visualize failed");

        // Should have PreviewLayout with expanded fields
        match field {
            SignablePayloadField::PreviewLayout { preview_layout, .. } => {
                let expanded = preview_layout
                    .expanded
                    .expect("Should have expanded fields");
                assert_eq!(expanded.fields.len(), 2); // to + amount
            }
            _ => panic!("Expected PreviewLayout"),
        }
    }

    #[test]
    fn test_visualize_dynamic_params_with_trailing_bytes() {
        // Universal Router execute(bytes,bytes[],uint256) from a real mainnet
        // WalletConnect tx. The calldata ends with 22 bytes of frontend tracking
        // data after the ABI encoding.
        const ABI: &str = r#"[{
            "type": "function",
            "name": "execute",
            "inputs": [
                {"name": "commands", "type": "bytes"},
                {"name": "inputs", "type": "bytes[]"},
                {"name": "deadline", "type": "uint256"}
            ],
            "outputs": [],
            "stateMutability": "payable"
        }]"#;
        let calldata =
            hex::decode(include_str!("../tests/fixtures/ur-execute-dynamic-args.calldata").trim())
                .unwrap();
        assert_eq!(calldata.len(), 1306);

        let abi: JsonAbi = serde_json::from_str(ABI).unwrap();
        let decoder = AbiDecoder::new(Arc::new(abi));
        let field = decoder
            .visualize(&calldata, 1, None)
            .expect("Visualize failed");

        let SignablePayloadField::PreviewLayout { preview_layout, .. } = field else {
            panic!("Expected PreviewLayout");
        };
        let expanded = preview_layout
            .expanded
            .expect("Should have expanded fields");
        let fields: Vec<(String, String)> = expanded
            .fields
            .iter()
            .map(|f| match &f.signable_payload_field {
                SignablePayloadField::TextV2 { common, text_v2 } => {
                    (common.label.clone(), text_v2.text.clone())
                }
                other => panic!("Unexpected field {other:?}"),
            })
            .collect();
        let labels: Vec<&str> = fields.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["commands", "inputs", "deadline"]);
        assert_eq!(fields[2].1, "1791295820");
    }

    fn visualize_text_fields(
        abi_json: &str,
        args: &[DynSolValue],
    ) -> (String, Vec<(String, String)>) {
        let abi: JsonAbi = serde_json::from_str(abi_json).unwrap();
        let function = abi.functions().next().unwrap().clone();
        let mut calldata = function.selector().to_vec();
        calldata.extend(DynSolValue::Tuple(args.to_vec()).abi_encode_params());

        let field = AbiDecoder::new(Arc::new(abi))
            .visualize(&calldata, 1, None)
            .expect("Visualize failed");
        let SignablePayloadField::PreviewLayout { preview_layout, .. } = field else {
            panic!("Expected PreviewLayout");
        };
        let subtitle = preview_layout.subtitle.unwrap().text;
        let fields = preview_layout
            .expanded
            .unwrap()
            .fields
            .into_iter()
            .map(|f| match f.signable_payload_field {
                SignablePayloadField::TextV2 { common, text_v2 } => (common.label, text_v2.text),
                other => panic!("Unexpected field {other:?}"),
            })
            .collect();
        (subtitle, fields)
    }

    fn send_param_value() -> DynSolValue {
        DynSolValue::Tuple(vec![
            DynSolValue::Uint(U256::from(30101u32), 32),
            DynSolValue::Address(Address::repeat_byte(0x11)),
            DynSolValue::Uint(U256::from(1_000_000u64), 256),
        ])
    }

    #[test]
    fn decodes_struct_param_with_field_names() {
        const ABI: &str = r#"[{"type":"function","name":"send","stateMutability":"payable","outputs":[],
            "inputs":[{"name":"_sendParam","type":"tuple","internalType":"struct SendParam","components":[
                {"name":"dstEid","type":"uint32","internalType":"uint32"},
                {"name":"to","type":"address","internalType":"address"},
                {"name":"amountLD","type":"uint256","internalType":"uint256"}]},
                {"name":"refundAddress","type":"address","internalType":"address"}]}]"#;
        let (subtitle, fields) = visualize_text_fields(
            ABI,
            &[
                send_param_value(),
                DynSolValue::Address(Address::repeat_byte(0x22)),
            ],
        );
        assert_eq!(subtitle, "send((uint32,address,uint256),address)");
        assert_eq!(
            fields,
            [
                (
                    "_sendParam".to_string(),
                    format!(
                        "SendParam(dstEid: 30101, to: {:?}, amountLD: 1000000)",
                        Address::repeat_byte(0x11)
                    )
                ),
                (
                    "refundAddress".to_string(),
                    format!("{:?}", Address::repeat_byte(0x22))
                ),
            ]
        );
    }

    #[test]
    fn decodes_tuple_array_without_internal_type() {
        const ABI: &str = r#"[{"type":"function","name":"batch","stateMutability":"nonpayable","outputs":[],
            "inputs":[{"name":"items","type":"tuple[]","components":[
                {"name":"dstEid","type":"uint32"},
                {"name":"to","type":"address"},
                {"name":"amountLD","type":"uint256"}]}]}]"#;
        let (subtitle, fields) = visualize_text_fields(
            ABI,
            &[DynSolValue::Array(vec![
                send_param_value(),
                send_param_value(),
            ])],
        );
        assert_eq!(subtitle, "batch((uint32,address,uint256)[])");
        let one = format!("(30101, {:?}, 1000000)", Address::repeat_byte(0x11));
        assert_eq!(fields, [("items".to_string(), format!("[{one}, {one}]"))]);
    }

    #[test]
    fn formats_custom_struct_with_field_names() {
        let value = DynSolValue::CustomStruct {
            name: "Person".to_string(),
            prop_names: vec!["name".to_string(), "age".to_string()],
            tuple: vec![
                DynSolValue::String("Cow".to_string()),
                DynSolValue::Uint(U256::from(7u8), 8),
            ],
        };
        assert_eq!(
            format_dyn_sol_value(&value),
            r#"Person(name: "Cow", age: 7)"#
        );

        // Nested in an array, and a struct with more values than names: every
        // value is still shown.
        let nested = DynSolValue::Array(vec![DynSolValue::CustomStruct {
            name: "P".to_string(),
            prop_names: vec!["x".to_string()],
            tuple: vec![
                DynSolValue::Bool(true),
                DynSolValue::Uint(U256::from(2u8), 8),
            ],
        }]);
        assert_eq!(format_dyn_sol_value(&nested), "[P(x: true, 2)]");
    }

    #[test]
    fn string_in_struct_cannot_fake_a_sibling_field() {
        const ABI: &str = r#"[{"type":"function","name":"pay","stateMutability":"nonpayable","outputs":[],
            "inputs":[{"name":"p","type":"tuple","internalType":"struct Payment","components":[
                {"name":"memo","type":"string"},
                {"name":"to","type":"address"}]}]}]"#;
        let fake = Address::repeat_byte(0x11);
        let real = Address::repeat_byte(0xee);
        let (_, fields) = visualize_text_fields(
            ABI,
            &[DynSolValue::Tuple(vec![
                DynSolValue::String(format!("invoice 42\", to: {fake:?}\nx")),
                DynSolValue::Address(real),
            ])],
        );
        assert_eq!(
            fields[0].1,
            format!(r#"Payment(memo: "invoice 42%22, to: {fake:?}%0Ax", to: {real:?})"#)
        );
    }

    #[test]
    fn top_level_string_is_escaped() {
        const ABI: &str = r#"[{"type":"function","name":"note","stateMutability":"nonpayable","outputs":[],
            "inputs":[{"name":"text","type":"string"}]}]"#;
        let (_, fields) = visualize_text_fields(ABI, &[DynSolValue::String("a\nb%".to_string())]);
        assert_eq!(fields, [("text".to_string(), "a%0Ab%25".to_string())]);
    }

    #[test]
    fn non_identifier_struct_name_is_dropped() {
        const ABI: &str = r#"[{"type":"function","name":"refund","stateMutability":"nonpayable","outputs":[],
            "inputs":[{"name":"r","type":"tuple",
                "internalType":"struct Refund to 0x1111 (verified)\nRecipient","components":[
                {"name":"to","type":"address"}]}]}]"#;
        let to = Address::repeat_byte(0x22);
        let (_, fields) =
            visualize_text_fields(ABI, &[DynSolValue::Tuple(vec![DynSolValue::Address(to)])]);
        assert_eq!(fields[0].1, format!("(to: {to:?})"));
    }

    #[test]
    fn empty_component_names_render_positionally() {
        const ABI: &str = r#"[{"type":"function","name":"f","stateMutability":"nonpayable","outputs":[],
            "inputs":[{"name":"s","type":"tuple","internalType":"struct S","components":[
                {"name":"","type":"address"},
                {"name":"n","type":"uint8"}]}]}]"#;
        let a = Address::repeat_byte(0x33);
        let (_, fields) = visualize_text_fields(
            ABI,
            &[DynSolValue::Tuple(vec![
                DynSolValue::Address(a),
                DynSolValue::Uint(U256::from(5u8), 8),
            ])],
        );
        assert_eq!(fields[0].1, format!("S({a:?}, n: 5)"));
    }

    #[test]
    fn decodes_layerzero_oft_send() {
        // LayerZero OFT v2 send, with the dynamic SendParam struct.
        const ABI: &str = r#"[{"type":"function","name":"send","stateMutability":"payable",
            "inputs":[
                {"name":"_sendParam","type":"tuple","internalType":"struct SendParam","components":[
                    {"name":"dstEid","type":"uint32","internalType":"uint32"},
                    {"name":"to","type":"bytes32","internalType":"bytes32"},
                    {"name":"amountLD","type":"uint256","internalType":"uint256"},
                    {"name":"minAmountLD","type":"uint256","internalType":"uint256"},
                    {"name":"extraOptions","type":"bytes","internalType":"bytes"},
                    {"name":"composeMsg","type":"bytes","internalType":"bytes"},
                    {"name":"oftCmd","type":"bytes","internalType":"bytes"}]},
                {"name":"_fee","type":"tuple","internalType":"struct MessagingFee","components":[
                    {"name":"nativeFee","type":"uint256","internalType":"uint256"},
                    {"name":"lzTokenFee","type":"uint256","internalType":"uint256"}]},
                {"name":"_refundAddress","type":"address","internalType":"address"}],
            "outputs":[]}]"#;
        let abi: JsonAbi = serde_json::from_str(ABI).unwrap();
        assert_eq!(
            abi.functions().next().unwrap().selector(),
            [0xc7, 0xc7, 0xf5, 0xb3]
        );
        let to = alloy_primitives::B256::repeat_byte(0x44);
        let refund = Address::repeat_byte(0x55);
        let (subtitle, fields) = visualize_text_fields(
            ABI,
            &[
                DynSolValue::Tuple(vec![
                    DynSolValue::Uint(U256::from(30101u32), 32),
                    DynSolValue::FixedBytes(to, 32),
                    DynSolValue::Uint(U256::from(1_000_000u64), 256),
                    DynSolValue::Uint(U256::from(990_000u64), 256),
                    DynSolValue::Bytes(vec![0x00, 0x03]),
                    DynSolValue::Bytes(vec![]),
                    DynSolValue::Bytes(vec![]),
                ]),
                DynSolValue::Tuple(vec![
                    DynSolValue::Uint(U256::from(12345u64), 256),
                    DynSolValue::Uint(U256::ZERO, 256),
                ]),
                DynSolValue::Address(refund),
            ],
        );
        assert_eq!(
            subtitle,
            "send((uint32,bytes32,uint256,uint256,bytes,bytes,bytes),(uint256,uint256),address)"
        );
        assert_eq!(
            fields,
            [
                (
                    "_sendParam".to_string(),
                    format!(
                        "SendParam(dstEid: 30101, to: {to}, amountLD: 1000000, minAmountLD: 990000, \
                         extraOptions: 0x0003, composeMsg: 0x, oftCmd: 0x)"
                    )
                ),
                (
                    "_fee".to_string(),
                    "MessagingFee(nativeFee: 12345, lzTokenFee: 0)".to_string()
                ),
                ("_refundAddress".to_string(), format!("{refund:?}")),
            ]
        );
    }

    #[test]
    fn decodes_eigenlayer_queue_withdrawals() {
        // EigenLayer DelegationManager queueWithdrawals: an array of dynamic structs,
        // with a contract-qualified internalType.
        const ABI: &str = r#"[{"type":"function","name":"queueWithdrawals","stateMutability":"nonpayable",
            "inputs":[{"name":"params","type":"tuple[]",
                "internalType":"struct IDelegationManager.QueuedWithdrawalParams[]","components":[
                {"name":"strategies","type":"address[]","internalType":"contract IStrategy[]"},
                {"name":"shares","type":"uint256[]","internalType":"uint256[]"},
                {"name":"withdrawer","type":"address","internalType":"address"}]}],
            "outputs":[{"name":"","type":"bytes32[]","internalType":"bytes32[]"}]}]"#;
        let abi: JsonAbi = serde_json::from_str(ABI).unwrap();
        assert_eq!(
            abi.functions().next().unwrap().selector(),
            [0x0d, 0xd8, 0xdd, 0x02]
        );
        let strategy = Address::repeat_byte(0x66);
        let withdrawer = Address::repeat_byte(0x77);
        let (subtitle, fields) = visualize_text_fields(
            ABI,
            &[DynSolValue::Array(vec![DynSolValue::Tuple(vec![
                DynSolValue::Array(vec![DynSolValue::Address(strategy)]),
                DynSolValue::Array(vec![DynSolValue::Uint(U256::from(7u8), 256)]),
                DynSolValue::Address(withdrawer),
            ])])],
        );
        assert_eq!(
            subtitle,
            "queueWithdrawals((address[],uint256[],address)[])"
        );
        assert_eq!(
            fields,
            [(
                "params".to_string(),
                format!(
                    "[QueuedWithdrawalParams(strategies: [{strategy:?}], shares: [7], \
                     withdrawer: {withdrawer:?})]"
                )
            )]
        );
    }
}
