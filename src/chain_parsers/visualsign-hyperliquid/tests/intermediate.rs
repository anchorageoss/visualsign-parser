//! Intermediate output: the structured copy of the verified action that a policy
//! engine reads. Envelopes are built here with the crate's own hash, so each one
//! carries the `connectionId` its action really commits to.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use visualsign::vsptrait::{ConversionResult, VisualSignConverterFromString, VisualSignOptions};
use visualsign_hyperliquid::HyperliquidVisualSignConverter;
use visualsign_hyperliquid::hash::{action_msgpack, connection_id};
use visualsign_hyperliquid::intermediate::{
    HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION, HyperliquidIntermediateField,
    HyperliquidIntermediateOutput,
};

const NONCE: u64 = 1_761_091_200_000;
const OPERATOR: &str = "0x00000000000000000000000000000000000000aa";
const GOLDEN_HALT_TRADING: &str = "0100020000006c3107000000546573746e657439050000000000000a000000706572704465706c6f790b00000068616c7454726164696e67002437099a0100000000000000000000020000001000000068616c7454726164696e672e636f696e06000000737472696e67080000006162633a544553541400000068616c7454726164696e672e697348616c74656404000000626f6f6c0400000074727565";

fn l1_envelope(action: &str) -> String {
    l1_envelope_with(action, None, None)
}

fn l1_envelope_with(action: &str, vault: Option<&str>, expires_after: Option<u64>) -> String {
    let vault_bytes: Option<[u8; 20]> = vault.map(|v| {
        let mut out = [0u8; 20];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&v[2 + i * 2..4 + i * 2], 16).unwrap();
        }
        out
    });
    let id = connection_id(
        &action_msgpack(action).unwrap(),
        NONCE,
        vault_bytes.as_ref(),
        expires_after,
    );
    let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
    let vault = vault.map_or_else(|| "null".to_string(), |v| format!(r#""{v}""#));
    let expires_after = expires_after.map_or_else(|| "null".to_string(), |v| v.to_string());
    format!(
        r#"{{"kind":"l1","typedData":{{"domain":{{"chainId":1337,"name":"Exchange","verifyingContract":"0x0000000000000000000000000000000000000000","version":"1"}},"types":{{"Agent":[{{"name":"source","type":"string"}},{{"name":"connectionId","type":"bytes32"}}],"EIP712Domain":[{{"name":"name","type":"string"}},{{"name":"version","type":"string"}},{{"name":"chainId","type":"uint256"}},{{"name":"verifyingContract","type":"address"}}]}},"primaryType":"Agent","message":{{"source":"b","connectionId":"0x{id}"}}}},"action":{action},"nonce":{NONCE},"vaultAddress":{vault},"expiresAfter":{expires_after}}}"#
    )
}

fn vector(name: &str) -> String {
    vectors()
        .into_iter()
        .find(|v| v["name"] == name)
        .unwrap_or_else(|| panic!("no vector {name}"))["unsignedPayload"]
        .as_str()
        .unwrap()
        .to_string()
}

fn convert(payload: &str, include: bool) -> ConversionResult {
    let options = VisualSignOptions {
        include_intermediate_output: include,
        ..VisualSignOptions::default()
    };
    HyperliquidVisualSignConverter
        .to_visual_sign_payload_from_string(payload, options)
        .unwrap()
}

fn output(payload: &str) -> HyperliquidIntermediateOutput {
    let bytes = convert(payload, true).intermediate_output.unwrap();
    borsh::from_slice(&bytes).unwrap()
}

fn fields(items: &[(&str, &str, &str)]) -> Vec<HyperliquidIntermediateField> {
    items
        .iter()
        .map(|(name, data_type, value)| HyperliquidIntermediateField {
            name: (*name).to_string(),
            data_type: (*data_type).to_string(),
            value: (*value).to_string(),
        })
        .collect()
}

#[test]
fn halt_trading_carries_the_signed_fields() {
    let out = output(&l1_envelope(
        r#"{"type":"perpDeploy","haltTrading":{"coin":"abc:TEST","isHalted":true}}"#,
    ));
    assert_eq!(out.schema_version, HYPERLIQUID_INTERMEDIATE_SCHEMA_VERSION);
    assert_eq!(out.kind, "l1");
    assert_eq!(out.network, "Testnet");
    assert_eq!(out.chain_id, 1337);
    assert_eq!(out.action_type, "perpDeploy");
    assert_eq!(out.variant, "haltTrading");
    assert_eq!(out.nonce, NONCE);
    assert_eq!(out.vault_address, "");
    assert_eq!(out.expires_after, "");
    assert_eq!(
        out.fields,
        fields(&[
            ("haltTrading.coin", "string", "abc:TEST"),
            ("haltTrading.isHalted", "bool", "true")
        ])
    );
}

#[test]
fn register_asset2_carries_every_field_in_wire_order() {
    let action = format!(
        r#"{{"type":"perpDeploy","registerAsset2":{{"maxGas":null,"assetRequest":{{"coin":"abc:TEST","szDecimals":2,"oraclePx":"10.0","marginTableId":10,"marginMode":"strictIsolated"}},"dex":"abc","schema":{{"fullName":"Example dex","collateralToken":0,"oracleUpdater":"{OPERATOR}"}}}}}}"#
    );
    let out = output(&l1_envelope(&action));
    assert_eq!(out.variant, "registerAsset2");
    assert_eq!(
        out.fields,
        fields(&[
            ("registerAsset2.maxGas", "null", ""),
            ("registerAsset2.assetRequest.coin", "string", "abc:TEST"),
            ("registerAsset2.assetRequest.szDecimals", "uint64", "2"),
            ("registerAsset2.assetRequest.oraclePx", "string", "10.0"),
            ("registerAsset2.assetRequest.marginTableId", "uint64", "10"),
            (
                "registerAsset2.assetRequest.marginMode",
                "string",
                "strictIsolated"
            ),
            ("registerAsset2.dex", "string", "abc"),
            ("registerAsset2.schema.fullName", "string", "Example dex"),
            ("registerAsset2.schema.collateralToken", "uint64", "0"),
            ("registerAsset2.schema.oracleUpdater", "address", OPERATOR),
        ])
    );
}

#[test]
fn register_asset2_without_a_schema_says_so() {
    let out = output(&l1_envelope(
        r#"{"type":"perpDeploy","registerAsset2":{"maxGas":5,"assetRequest":{"coin":"abc:TWO","szDecimals":0,"oraclePx":"1","marginTableId":3,"marginMode":"noCross"},"dex":"abc","schema":null}}"#,
    ));
    assert_eq!(
        out.fields[0],
        fields(&[("registerAsset2.maxGas", "uint64", "5")])[0]
    );
    assert_eq!(
        out.fields.last().unwrap(),
        &fields(&[("registerAsset2.schema", "null", "")])[0]
    );
}

#[test]
fn set_sub_deployers_indexes_each_grant() {
    let action = format!(
        r#"{{"type":"perpDeploy","setSubDeployers":{{"dex":"abc","subDeployers":[{{"variant":"setOracle","user":"{OPERATOR}","allowed":true}},{{"variant":"haltTrading","user":"{OPERATOR}","allowed":false}}]}}}}"#
    );
    let out = output(&l1_envelope(&action));
    assert_eq!(out.variant, "setSubDeployers");
    assert_eq!(
        out.fields,
        fields(&[
            ("setSubDeployers.dex", "string", "abc"),
            ("setSubDeployers.subDeployers", "list", "2"),
            (
                "setSubDeployers.subDeployers.0.variant",
                "string",
                "setOracle"
            ),
            ("setSubDeployers.subDeployers.0.user", "address", OPERATOR),
            ("setSubDeployers.subDeployers.0.allowed", "bool", "true"),
            (
                "setSubDeployers.subDeployers.1.variant",
                "string",
                "haltTrading"
            ),
            ("setSubDeployers.subDeployers.1.user", "address", OPERATOR),
            ("setSubDeployers.subDeployers.1.allowed", "bool", "false"),
        ])
    );
}

#[test]
fn send_asset_carries_the_message_fields() {
    let payload = vector("user_send_asset");
    let message: serde_json::Value = serde_json::from_str(&payload).unwrap();
    let message = &message["typedData"]["message"];
    let out = output(&payload);
    assert_eq!(out.kind, "userSigned");
    assert_eq!(out.action_type, "SendAsset");
    assert_eq!(out.network, message["hyperliquidChain"].as_str().unwrap());
    assert_eq!(out.variant, "");
    let names: Vec<&str> = out.fields.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "hyperliquidChain",
            "destination",
            "sourceDex",
            "destinationDex",
            "token",
            "amount",
            "fromSubAccount",
            "nonce"
        ]
    );
    for f in &out.fields {
        let signed = &message[f.name.as_str()];
        let expected = signed
            .as_str()
            .map_or_else(|| signed.to_string(), str::to_string);
        assert_eq!(f.value, expected, "field {}", f.name);
    }
    assert_eq!(out.fields[1].data_type, "address");
    assert_eq!(out.fields[7].data_type, "uint64");
    assert_eq!(out.nonce, message["nonce"].as_u64().unwrap());
}

#[test]
fn vault_and_expiry_are_carried_from_the_envelope() {
    let vault = "0x1111111111111111111111111111111111111111";
    let out = output(&l1_envelope_with(
        r#"{"type":"perpDeploy","haltTrading":{"coin":"abc:TEST","isHalted":false}}"#,
        Some(vault),
        Some(1_761_091_260_000),
    ));
    assert_eq!(out.vault_address, vault);
    assert_eq!(out.expires_after, "1761091260000");
}

#[test]
fn the_encoded_bytes_do_not_change() {
    let payload =
        l1_envelope(r#"{"type":"perpDeploy","haltTrading":{"coin":"abc:TEST","isHalted":true}}"#);
    let bytes = convert(&payload, true).intermediate_output.unwrap();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(hex, GOLDEN_HALT_TRADING);
}

#[test]
fn nothing_is_emitted_unless_asked() {
    let payload =
        l1_envelope(r#"{"type":"perpDeploy","haltTrading":{"coin":"abc:TEST","isHalted":true}}"#);
    let without = convert(&payload, false);
    let with = convert(&payload, true);
    assert!(without.intermediate_output.is_none());
    assert_eq!(
        without.payload.to_json().unwrap(),
        with.payload.to_json().unwrap()
    );
}

#[test]
fn every_l1_vector_rebuilds_to_its_signed_action() {
    let mut checked = 0;
    for v in vectors() {
        let name = v["name"].as_str().unwrap();
        if !name.starts_with("l1_") {
            continue;
        }
        let payload = v["unsignedPayload"].as_str().unwrap();
        let envelope: serde_json::Value = serde_json::from_str(payload).unwrap();
        let mut signed = envelope["action"].clone();
        let action_type = signed["type"].as_str().unwrap().to_string();
        signed.as_object_mut().unwrap().remove("type");
        let out = output(payload);
        assert_eq!(out.kind, "l1", "{name}");
        assert_eq!(out.action_type, action_type, "{name}");
        assert_eq!(rebuild(&out.fields), signed, "{name}");
        for f in &out.fields {
            let looks_like_address = f.value.len() == 42
                && f.value.starts_with("0x")
                && f.value[2..].bytes().all(|b| b.is_ascii_hexdigit());
            assert_eq!(
                f.data_type == "address",
                looks_like_address,
                "{name}: {}",
                f.name
            );
        }
        let family = match action_type.as_str() {
            "perpDeploy" | "spotDeploy" | "activateOutcomeDeployer" => Some(&signed),
            "outcomeDeploy" => Some(&signed["operation"]),
            _ => None,
        };
        match family {
            Some(ops) => {
                let keys: Vec<&String> = ops.as_object().unwrap().keys().collect();
                assert_eq!(keys, [&out.variant], "{name}");
            }
            None => assert_eq!(out.variant, "", "{name}"),
        }
        checked += 1;
    }
    assert!(checked >= 39, "L1 vector set shrank");
}

#[test]
fn a_trailing_empty_list_changes_the_output() {
    let base = r#"{"type":"perpDeploy","setOracle":{"dex":"abc","oraclePxs":[["abc:QRS","3.3"]],"markPxs":[[["abc:QRS","3.29"]]],"externalPerpPxs":[]}}"#;
    let longer = r#"{"type":"perpDeploy","setOracle":{"dex":"abc","oraclePxs":[["abc:QRS","3.3"]],"markPxs":[[["abc:QRS","3.29"]],[]],"externalPerpPxs":[]}}"#;
    let base = output(&l1_envelope(base));
    let longer = output(&l1_envelope(longer));
    assert_ne!(base.fields, longer.fields);
    let field = |out: &HyperliquidIntermediateOutput, name: &str| {
        out.fields
            .iter()
            .find(|f| f.name == name)
            .map(|f| (f.data_type.clone(), f.value.clone()))
    };
    assert_eq!(
        field(&base, "setOracle.markPxs"),
        Some(("list".into(), "1".into()))
    );
    assert_eq!(
        field(&longer, "setOracle.markPxs"),
        Some(("list".into(), "2".into()))
    );
    assert_eq!(
        field(&longer, "setOracle.markPxs.1"),
        Some(("list".into(), "0".into()))
    );
    assert_eq!(
        field(&base, "setOracle.externalPerpPxs"),
        Some(("list".into(), "0".into()))
    );
}

#[test]
fn the_signing_domain_chain_id_is_carried() {
    let payload = vector("user_send_asset");
    let mut other: serde_json::Value = serde_json::from_str(&payload).unwrap();
    other["typedData"]["domain"]["chainId"] = 42161.into();
    other["typedData"]["message"]["signatureChainId"] = "0xa4b1".into();
    let a = output(&payload);
    let b = output(&other.to_string());
    assert_eq!(a.chain_id, 421614);
    assert_eq!(b.chain_id, 42161);
    assert_eq!(a.fields.len(), b.fields.len());
    assert_ne!(borsh::to_vec(&a).unwrap(), borsh::to_vec(&b).unwrap());
}

#[test]
fn a_negative_margin_change_is_int64() {
    let out = output(&l1_envelope(
        r#"{"type":"updateIsolatedMargin","asset":3,"isBuy":true,"ntli":-1000000}"#,
    ));
    assert_eq!(
        out.fields,
        fields(&[
            ("asset", "uint64", "3"),
            ("isBuy", "bool", "true"),
            ("ntli", "int64", "-1000000"),
        ])
    );
}

fn vectors() -> Vec<serde_json::Value> {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/vectors/vectors.json"
    ))
    .unwrap();
    let file: serde_json::Value = serde_json::from_str(&raw).unwrap();
    file["vectors"].as_array().unwrap().clone()
}

fn rebuild(fields: &[HyperliquidIntermediateField]) -> serde_json::Value {
    let mut root = serde_json::Value::Object(serde_json::Map::new());
    for f in fields {
        let value = match f.data_type.as_str() {
            "string" | "address" => serde_json::Value::String(f.value.clone()),
            "uint64" => f.value.parse::<u64>().unwrap().into(),
            "int64" => f.value.parse::<i64>().unwrap().into(),
            "bool" => serde_json::Value::Bool(f.value == "true"),
            "null" => serde_json::Value::Null,
            "list" => {
                let len = f.value.parse::<usize>().unwrap();
                serde_json::Value::Array(vec![serde_json::Value::Null; len])
            }
            other => panic!("unknown data_type {other}"),
        };
        let mut node = &mut root;
        for segment in f.name.split('.') {
            node = match segment.parse::<usize>() {
                Ok(i) => {
                    if !node.is_array() {
                        *node = serde_json::Value::Array(Vec::new());
                    }
                    let items = node.as_array_mut().unwrap();
                    if items.len() <= i {
                        items.resize(i + 1, serde_json::Value::Null);
                    }
                    &mut items[i]
                }
                Err(_) => {
                    if !node.is_object() {
                        *node = serde_json::Value::Object(serde_json::Map::new());
                    }
                    node.as_object_mut()
                        .unwrap()
                        .entry(segment)
                        .or_insert(serde_json::Value::Null)
                }
            };
        }
        *node = value;
    }
    root
}

#[test]
fn every_user_signed_vector_emits_its_message_fields() {
    let mut checked = 0;
    for v in vectors() {
        let name = v["name"].as_str().unwrap();
        if !name.starts_with("user_") {
            continue;
        }
        let payload = v["unsignedPayload"].as_str().unwrap();
        let envelope: serde_json::Value = serde_json::from_str(payload).unwrap();
        let message = &envelope["typedData"]["message"];
        let out = output(payload);
        assert_eq!(out.kind, "userSigned", "{name}");
        assert_eq!(
            out.chain_id,
            envelope["typedData"]["domain"]["chainId"].as_u64().unwrap(),
            "{name}"
        );
        assert!(!out.fields.is_empty(), "{name}");
        for f in &out.fields {
            let signed = &message[f.name.as_str()];
            let expected = signed
                .as_str()
                .map_or_else(|| signed.to_string(), str::to_string);
            assert_eq!(f.value, expected, "{name}: field {}", f.name);
        }
        let signed_nonce = message
            .get("nonce")
            .or_else(|| message.get("time"))
            .and_then(serde_json::Value::as_u64)
            .unwrap();
        assert_eq!(out.nonce, signed_nonce, "{name}");
        checked += 1;
    }
    assert!(checked >= 9, "user-signed vector set shrank");
}
