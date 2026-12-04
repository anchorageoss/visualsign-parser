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

use visualsign::{
    AnnotatedPayloadField, SignablePayloadField, SignablePayloadFieldCommon,
    SignablePayloadFieldListLayout, SignablePayloadFieldPreviewLayout, SignablePayloadFieldTextV2,
};

use crate::registry::ContractRegistry;

/// Formats a DynSolValue into a human-readable string
fn format_dyn_sol_value(value: &DynSolValue) -> String {
    match value {
        DynSolValue::Address(addr) => format!("{addr:?}"),
        DynSolValue::Uint(val, _bits) => val.to_string(),
        DynSolValue::Int(val, _bits) => val.to_string(),
        DynSolValue::Bool(b) => b.to_string(),
        DynSolValue::Bytes(bytes) => format!("0x{}", hex::encode(bytes)),
        DynSolValue::FixedBytes(bytes, _size) => format!("0x{}", hex::encode(bytes)),
        DynSolValue::String(s) => s.clone(),
        DynSolValue::Array(values) | DynSolValue::FixedArray(values) => {
            if values.is_empty() {
                "[]".to_string()
            } else {
                let formatted: Vec<String> = values.iter().map(format_dyn_sol_value).collect();
                format!("[{}]", formatted.join(", "))
            }
        }
        DynSolValue::Tuple(values) => {
            let formatted: Vec<String> = values.iter().map(format_dyn_sol_value).collect();
            format!("({})", formatted.join(", "))
        }
        DynSolValue::Function(func) => format!("0x{}", hex::encode(func.0)),
        // EIP-712 struct: render like a tuple, with field names where known.
        DynSolValue::CustomStruct {
            name,
            prop_names,
            tuple,
        } => {
            let formatted: Vec<String> = tuple
                .iter()
                .enumerate()
                .map(|(i, v)| match prop_names.get(i) {
                    Some(prop) => format!("{prop}: {}", format_dyn_sol_value(v)),
                    None => format_dyn_sol_value(v),
                })
                .collect();
            format!("{name}({})", formatted.join(", "))
        }
    }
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
        assert_eq!(format_dyn_sol_value(&value), "Person(name: Cow, age: 7)");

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
}
