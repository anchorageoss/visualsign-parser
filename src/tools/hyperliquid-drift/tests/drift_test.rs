//! Drift detection against the SDK 0.24.0 sources in `fixtures/sdk-0.24.0`, and
//! against copies of them edited in memory.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

use hyperliquid_drift::{Drift, Pins, compare, report, scan};

const NEW_PRIMARY_SIGNER: &str = r#"
NEW_THING_SIGN_TYPES = [
    {"name": "hyperliquidChain", "type": "string"},
    {"name": "thing", "type": "string"},
    {"name": "nonce", "type": "uint64"},
]


def sign_new_thing_action(wallet, action, is_mainnet):
    return sign_user_signed_action(
        wallet,
        action,
        NEW_THING_SIGN_TYPES,
        "HyperliquidTransaction:NewThing",
        is_mainnet,
    )
"#;

const NEW_PRIMARY_METHOD: &str = r#"
    def new_thing(self, thing: str) -> Any:
        timestamp = get_timestamp_ms()
        action = {"thing": thing, "nonce": timestamp, "type": "newThing"}
        signature = sign_new_thing_action(self.wallet, action, self.base_url == MAINNET_API_URL)
        return self._post_action(action, signature, timestamp)
"#;

const NEW_L1_METHOD: &str = r#"
    def set_display_name(self, name: str) -> Any:
        timestamp = get_timestamp_ms()
        action = {"type": "setDisplayName", "displayName": name}
        signature = sign_l1_action(
            self.wallet, action, self.vault_address, timestamp, self.expires_after, self.base_url == MAINNET_API_URL
        )
        return self._post_action(action, signature, timestamp)
"#;

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sdk-0.24.0")
        .join(name);
    std::fs::read_to_string(path).unwrap()
}

fn signing() -> String {
    fixture("signing.py")
}

fn exchange() -> String {
    fixture("exchange.py")
}

/// Replace exactly one occurrence, so an edit that stops matching fails loudly.
fn edit(src: &str, from: &str, to: &str) -> String {
    assert_eq!(src.matches(from).count(), 1, "expected one {from:?}");
    src.replacen(from, to, 1)
}

fn drift(signing: &str, exchange: &str) -> Drift {
    compare(&Pins::from_crate(), &scan(signing, exchange).unwrap())
}

fn names(items: &[&str]) -> std::collections::BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn sdk_0_24_0_matches_the_pins() {
    let up = scan(&signing(), &exchange()).unwrap();
    let pins = Pins::from_crate();
    let d = compare(&pins, &up);
    assert!(d.is_empty(), "{}", report(&pins, &up, &d, "0.24.0"));
    assert_eq!(up.sign_type_lists.len(), 10);
    assert_eq!(up.primary_types.len(), 12);
    assert_eq!(up.l1_types.len(), 21);
    assert!(
        up.l1_types.contains("order"),
        "order comes from a signing.py helper"
    );
    assert_eq!(
        up.user_signed_types["withdraw3"],
        "HyperliquidTransaction:Withdraw"
    );
    assert_eq!(
        up.user_signed_types["multiSig"],
        "HyperliquidTransaction:SendMultiSig"
    );
    let text = report(&pins, &up, &d, "0.24.0");
    assert!(text.contains("**No drift.**"), "{text}");
}

#[test]
fn added_field_is_drift() {
    let s = edit(
        &signing(),
        "    {\"name\": \"toPerp\", \"type\": \"bool\"},\n",
        "    {\"name\": \"toPerp\", \"type\": \"bool\"},\n    {\"name\": \"subAccount\", \"type\": \"string\"},\n",
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.changed_fields.len(), 1);
    assert_eq!(
        d.changed_fields[0].what,
        "HyperliquidTransaction:UsdClassTransfer"
    );
    assert_eq!(d.changed_fields[0].upstream.len(), 5);
}

#[test]
fn changed_field_type_is_drift() {
    let s = edit(
        &signing(),
        "{\"name\": \"wei\", \"type\": \"uint64\"}",
        "{\"name\": \"wei\", \"type\": \"uint256\"}",
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.changed_fields.len(), 1);
    assert_eq!(
        d.changed_fields[0].what,
        "HyperliquidTransaction:TokenDelegate"
    );
}

#[test]
fn inline_field_list_change_is_drift() {
    // ApproveAgent's fields are written inline in sign_agent, not as a named list.
    let s = edit(
        &signing(),
        "{\"name\": \"agentName\", \"type\": \"string\"},",
        "{\"name\": \"agentLabel\", \"type\": \"string\"},",
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.changed_fields.len(), 1);
    assert_eq!(
        d.changed_fields[0].what,
        "HyperliquidTransaction:ApproveAgent"
    );
}

#[test]
fn reordered_fields_are_drift() {
    let s = edit(
        &signing(),
        "WITHDRAW_SIGN_TYPES = [\n    {\"name\": \"hyperliquidChain\", \"type\": \"string\"},\n    {\"name\": \"destination\", \"type\": \"string\"},\n    {\"name\": \"amount\", \"type\": \"string\"},",
        "WITHDRAW_SIGN_TYPES = [\n    {\"name\": \"hyperliquidChain\", \"type\": \"string\"},\n    {\"name\": \"amount\", \"type\": \"string\"},\n    {\"name\": \"destination\", \"type\": \"string\"},",
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.changed_fields.len(), 1);
    assert_eq!(d.changed_fields[0].what, "HyperliquidTransaction:Withdraw");
}

#[test]
fn renamed_primary_type_is_drift() {
    let s = edit(
        &signing(),
        "\"HyperliquidTransaction:UsdSend\"",
        "\"HyperliquidTransaction:UsdSendV2\"",
    );
    let d = drift(&s, &exchange());
    assert_eq!(
        d.new_primary_types,
        names(&["HyperliquidTransaction:UsdSendV2"])
    );
    assert_eq!(
        d.removed_primary_types,
        names(&["HyperliquidTransaction:UsdSend"])
    );
}

#[test]
fn new_primary_type_is_drift() {
    let s = format!("{}{NEW_PRIMARY_SIGNER}", signing());
    let e = format!("{}{NEW_PRIMARY_METHOD}", exchange());
    let d = drift(&s, &e);
    assert_eq!(
        d.new_primary_types,
        names(&["HyperliquidTransaction:NewThing"])
    );
    assert!(d.new_l1_types.is_empty());
    let pins = Pins::from_crate();
    let up = scan(&s, &e).unwrap();
    let text = report(&pins, &up, &d, "9.9.9");
    assert!(text.contains("**Drift detected.**"), "{text}");
    assert!(text.contains("`HyperliquidTransaction:NewThing`: `hyperliquidChain: string`, `thing: string`, `nonce: uint64`"), "{text}");
}

#[test]
fn new_l1_action_is_drift() {
    let e = format!("{}{NEW_L1_METHOD}", exchange());
    let d = drift(&signing(), &e);
    assert_eq!(d.new_l1_types, names(&["setDisplayName"]));
    assert!(d.removed_l1_types.is_empty());
}

#[test]
fn removed_l1_action_is_drift() {
    let e = edit(
        &exchange(),
        "action = {\"type\": \"noop\"}",
        "action = {\"type\": \"nop\"}",
    );
    let d = drift(&signing(), &e);
    assert_eq!(d.new_l1_types, names(&["nop"]));
    assert_eq!(d.removed_l1_types, names(&["noop"]));
    let pins = Pins::from_crate();
    let text = report(&pins, &scan(&signing(), &e).unwrap(), &d, "x");
    assert!(
        text.contains("- `noop` (the parser still accepts it)"),
        "{text}"
    );
}

#[test]
fn changed_request_type_is_drift() {
    let e = edit(
        &exchange(),
        "\"type\": \"withdraw3\"",
        "\"type\": \"withdraw4\"",
    );
    let d = drift(&signing(), &e);
    assert_eq!(d.changed_request_types.len(), 1);
    assert_eq!(d.changed_request_types[0].upstream, "withdraw4");
}

#[test]
fn changed_agent_struct_is_drift() {
    let s = edit(
        &signing(),
        "{\"name\": \"connectionId\", \"type\": \"bytes32\"},",
        "{\"name\": \"connectionId\", \"type\": \"bytes32\"},\n                {\"name\": \"version\", \"type\": \"uint8\"},",
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.changed_structs.len(), 1);
    assert_eq!(d.changed_structs[0].what, "Agent");
}

#[test]
fn unused_sign_type_list_is_drift() {
    let s = format!(
        "{}\nSPARE_SIGN_TYPES = [\n    {{\"name\": \"x\", \"type\": \"string\"}},\n]\n",
        signing()
    );
    let d = drift(&s, &exchange());
    assert_eq!(d.unused_lists, names(&["SPARE_SIGN_TYPES"]));
}

#[test]
fn unrecognised_sources_are_errors() {
    let garbage = "this is not the SDK\n";
    assert!(scan(garbage, &exchange()).is_err());
    assert!(scan(&signing(), garbage).is_err());
    assert!(scan("", "").is_err());
    // Swapped files.
    assert!(scan(&exchange(), &signing()).is_err());
}

#[test]
fn format_changes_are_errors() {
    let errors = [
        // A sign-type list built some other way.
        (
            edit(
                &signing(),
                "USD_SEND_SIGN_TYPES = [",
                "USD_SEND_SIGN_TYPES = list([",
            ),
            exchange(),
            "USD_SEND_SIGN_TYPES",
        ),
        // A field entry in a shape the scanner does not read.
        (
            edit(
                &signing(),
                "{\"name\": \"token\", \"type\": \"string\"},\n    {\"name\": \"amount\", \"type\": \"string\"},\n    {\"name\": \"time\"",
                "dict(name=\"token\", type=\"string\"),\n    {\"name\": \"amount\", \"type\": \"string\"},\n    {\"name\": \"time\"",
            ),
            exchange(),
            "unexpected text",
        ),
        // A signer exchange.py calls that signing.py does not define.
        (
            signing(),
            edit(
                &exchange(),
                "sign_token_delegate_action(self.wallet",
                "sign_token_delegate_action_v2(self.wallet",
            ),
            "sign_token_delegate_action_v2",
        ),
        // A primaryType that is not a literal.
        (
            edit(
                &signing(),
                "\"HyperliquidTransaction:SpotSend\",",
                "SPOT_SEND_PRIMARY_TYPE,",
            ),
            exchange(),
            "primaryType",
        ),
    ];
    for (s, e, needle) in errors {
        let err = scan(&s, &e).unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
}

fn tmp(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hyperliquid-drift");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn run(signing: &str, exchange: &str, tag: &str) -> (Option<i32>, String) {
    let s = tmp(&format!("{tag}-signing.py"));
    let e = tmp(&format!("{tag}-exchange.py"));
    let r = tmp(&format!("{tag}-report.md"));
    std::fs::write(&s, signing).unwrap();
    std::fs::write(&e, exchange).unwrap();
    let _ = std::fs::remove_file(&r);
    let out = Command::new(env!("CARGO_BIN_EXE_hyperliquid-drift"))
        .arg("--signing")
        .arg(&s)
        .arg("--exchange")
        .arg(&e)
        .args(["--upstream", tag])
        .arg("--report")
        .arg(&r)
        .output()
        .unwrap();
    let written = std::fs::read_to_string(&r).unwrap_or_default();
    if out.status.success() || out.status.code() == Some(3) {
        assert_eq!(String::from_utf8(out.stdout).unwrap(), written);
    }
    (out.status.code(), written)
}

#[test]
fn exit_codes() {
    let (code, text) = run(&signing(), &exchange(), "same");
    assert_eq!(code, Some(0));
    assert!(text.contains("**same**"), "{text}");

    let (code, text) = run(
        &signing(),
        &format!("{}{NEW_L1_METHOD}", exchange()),
        "drift",
    );
    assert_eq!(code, Some(3));
    assert!(text.contains("`setDisplayName`"), "{text}");

    let (code, text) = run("garbage", "garbage", "error");
    assert_eq!(code, Some(1));
    assert!(text.is_empty());
}
