//! Reads the schema an SDK release signs out of its `hyperliquid/utils/signing.py` and
//! `hyperliquid/exchange.py`.
//!
//! This is text scanning, not a Python parser. It is deliberately strict: anything it
//! does not recognise (a sign-type list that is not a list literal, a call with an
//! unexpected shape, an action type it cannot classify, or finding nothing at all) is
//! an error, so a change in how the SDK is written fails the check instead of reporting
//! "no drift".

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

/// An EIP-712 field list: `(name, type)` in order.
pub type Fields = Vec<(String, String)>;

/// What one SDK release signs.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Upstream {
    /// Every module-level `*_TYPES` list in signing.py, by Python name.
    pub sign_type_lists: BTreeMap<String, Fields>,
    /// `primaryType` -> fields, for every `sign_user_signed_action` call with a literal
    /// primaryType.
    pub primary_types: BTreeMap<String, Fields>,
    /// The request `type` of each user-signed action exchange.py builds -> its primaryType.
    pub user_signed_types: BTreeMap<String, String>,
    /// The `type` of every L1 action exchange.py builds and signs with `sign_l1_action`.
    pub l1_types: BTreeSet<String>,
    /// The L1 `Agent` struct.
    pub agent: Fields,
    /// The `EIP712Domain` struct.
    pub domain: Fields,
    /// `*_TYPES` lists no `sign_user_signed_action` call uses directly.
    pub unused_lists: BTreeSet<String>,
}

const USER_SIGNED_CALL: &str = "sign_user_signed_action";
const L1_SIGNER: &str = "sign_l1_action";

static FIELD_ENTRY: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r#"\{\s*"name"\s*:\s*"([A-Za-z_][A-Za-z0-9_]*)"\s*,\s*"type"\s*:\s*"([A-Za-z0-9_\[\]]+)"\s*,?\s*\}"#,
    )
});
static TYPES_ASSIGN: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"(?m)^([A-Z][A-Z0-9_]*_TYPES)[ \t]*="));
static DEF: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"(?m)^[ \t]*def ([A-Za-z_][A-Za-z0-9_]*)\("));
static ACTION_TYPE: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r#""type"\s*:\s*"([A-Za-z_][A-Za-z0-9_]*)""#));
static SIGN_CALL: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"\b(sign_[A-Za-z0-9_]+)\("));
static IDENT: LazyLock<Result<Regex, regex::Error>> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$"));

fn re(r: &'static LazyLock<Result<Regex, regex::Error>>) -> Result<&'static Regex, String> {
    r.as_ref().map_err(|e| format!("internal regex error: {e}"))
}

/// Scan both files. `signing` is `hyperliquid/utils/signing.py`, `exchange` is
/// `hyperliquid/exchange.py`, from the same release.
pub fn scan(signing: &str, exchange: &str) -> Result<Upstream, String> {
    let mut up = Upstream {
        sign_type_lists: sign_type_lists(signing)?,
        ..Upstream::default()
    };
    up.agent = struct_fields(signing, "Agent")?;
    up.domain = struct_fields(signing, "EIP712Domain")?;

    // signing.py: which function signs which primaryType, and with which fields.
    let mut signers: BTreeMap<String, String> = BTreeMap::new();
    let mut used_lists = BTreeSet::new();
    for (name, body) in functions(signing)? {
        for call in calls(body, USER_SIGNED_CALL)? {
            let args = split_args(call)?;
            let [_, _, types, primary, _] = args.as_slice() else {
                return Err(format!(
                    "signing.py: {name}: {USER_SIGNED_CALL} takes {} arguments, expected 5",
                    args.len()
                ));
            };
            let Some(primary) = string_literal(primary) else {
                if is_ident(types)? && is_ident(primary)? && !is_list_name(types) {
                    // A wrapper passing its own parameters through
                    // (sign_multi_sig_user_signed_action_payload); its callers are scanned.
                    continue;
                }
                return Err(format!(
                    "signing.py: {name}: primaryType is neither a string literal nor a parameter: {primary}"
                ));
            };
            let fields = if types.starts_with('[') {
                parse_field_list(types)
                    .map_err(|e| format!("signing.py: {name}: inline sign types: {e}"))?
            } else if is_ident(types)? {
                used_lists.insert(types.to_string());
                up.sign_type_lists
                    .get(*types)
                    .cloned()
                    .ok_or_else(|| format!("signing.py: {name}: unknown sign-type list {types}"))?
            } else {
                return Err(format!(
                    "signing.py: {name}: sign types are neither a list nor a name: {types}"
                ));
            };
            if let Some(prev) = up.primary_types.get(primary)
                && *prev != fields
            {
                return Err(format!(
                    "signing.py: {primary} is signed with two different field lists"
                ));
            }
            up.primary_types.insert(primary.to_string(), fields);
            signers.insert(name.to_string(), primary.to_string());
        }
    }
    if signers.is_empty() {
        return Err(format!(
            "signing.py: no {USER_SIGNED_CALL} call with a literal primaryType found"
        ));
    }
    up.unused_lists = up
        .sign_type_lists
        .keys()
        .filter(|k| !used_lists.contains(*k))
        .cloned()
        .collect();

    // signing.py helpers that build an action (order_wires_to_order_action).
    let mut helpers: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (name, body) in functions(signing)? {
        let types = action_types(body)?;
        if !types.is_empty() {
            helpers.insert(name, types);
        }
    }

    // exchange.py: every method that builds an action, classified by how it signs it.
    for (name, body) in functions(exchange)? {
        let mut types = action_types(body)?;
        for (helper, helper_types) in &helpers {
            if body.contains(&format!("{helper}(")) {
                types.extend(helper_types.iter().cloned());
            }
        }
        if types.is_empty() {
            continue;
        }
        let mut l1 = false;
        let mut user = BTreeSet::new();
        for cap in re(&SIGN_CALL)?.captures_iter(body) {
            let signer = &cap[1];
            if signer == L1_SIGNER {
                l1 = true;
            } else if let Some(primary) = signers.get(signer) {
                user.insert(primary.clone());
            } else {
                return Err(format!(
                    "exchange.py: {name}: calls {signer}, which signing.py does not define as a signer"
                ));
            }
        }
        let list = types.iter().cloned().collect::<Vec<_>>().join(", ");
        match (l1, user.len()) {
            (true, 0) => up.l1_types.extend(types),
            (false, 1) if types.len() == 1 => {
                for (t, p) in types.into_iter().zip(user) {
                    up.user_signed_types.insert(t, p);
                }
            }
            (false, 0) => {
                return Err(format!(
                    "exchange.py: {name}: builds action type(s) {list} but signs with no known signer"
                ));
            }
            _ => {
                return Err(format!(
                    "exchange.py: {name}: cannot tell how action type(s) {list} are signed"
                ));
            }
        }
    }
    if up.l1_types.is_empty() {
        return Err("exchange.py: no L1 action types found".into());
    }
    if up.user_signed_types.is_empty() {
        return Err("exchange.py: no user-signed action types found".into());
    }
    Ok(up)
}

/// Every module-level `NAME_TYPES = [ ... ]` list.
fn sign_type_lists(src: &str) -> Result<BTreeMap<String, Fields>, String> {
    let mut out = BTreeMap::new();
    for cap in re(&TYPES_ASSIGN)?.captures_iter(src) {
        let (Some(name), Some(whole)) = (cap.get(1), cap.get(0)) else {
            continue;
        };
        let rest = &src[whole.end()..];
        let open = whole.end() + (rest.len() - rest.trim_start().len());
        if src.as_bytes().get(open) != Some(&b'[') {
            return Err(format!(
                "signing.py: {} is not assigned a list literal",
                name.as_str()
            ));
        }
        let close = matching_close(src, open)?;
        let fields = parse_field_list(&src[open..=close])
            .map_err(|e| format!("signing.py: {}: {e}", name.as_str()))?;
        if out.insert(name.as_str().to_string(), fields).is_some() {
            return Err(format!("signing.py: {} is assigned twice", name.as_str()));
        }
    }
    if out.is_empty() {
        return Err("signing.py: no *_TYPES sign-type lists found".into());
    }
    Ok(out)
}

/// The field list of `"<name>": [ ... ]`, which must be the same everywhere it appears.
fn struct_fields(src: &str, name: &str) -> Result<Fields, String> {
    let pattern = Regex::new(&format!(r#""{}"\s*:\s*\["#, regex::escape(name)))
        .map_err(|e| format!("internal regex error: {e}"))?;
    let mut found: Option<Fields> = None;
    for m in pattern.find_iter(src) {
        let open = m.end() - 1;
        let close = matching_close(src, open)?;
        let fields =
            parse_field_list(&src[open..=close]).map_err(|e| format!("signing.py: {name}: {e}"))?;
        match &found {
            Some(prev) if *prev != fields => {
                return Err(format!(
                    "signing.py: {name} is defined twice with different fields"
                ));
            }
            _ => found = Some(fields),
        }
    }
    found.ok_or_else(|| format!("signing.py: no \"{name}\" type definition found"))
}

/// Parse `[{"name": "a", "type": "string"}, ...]`; anything else in the list is an error.
pub fn parse_field_list(lit: &str) -> Result<Fields, String> {
    let inner = lit
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .ok_or_else(|| format!("not a list literal: {lit}"))?;
    let mut fields = Vec::new();
    let mut last = 0;
    for cap in re(&FIELD_ENTRY)?.captures_iter(inner) {
        let (Some(whole), Some(n), Some(t)) = (cap.get(0), cap.get(1), cap.get(2)) else {
            continue;
        };
        check_separator(&inner[last..whole.start()])?;
        fields.push((n.as_str().to_string(), t.as_str().to_string()));
        last = whole.end();
    }
    check_separator(&inner[last..])?;
    if fields.is_empty() {
        return Err("empty field list".into());
    }
    Ok(fields)
}

fn check_separator(between: &str) -> Result<(), String> {
    if between.chars().all(|c| c.is_whitespace() || c == ',') {
        Ok(())
    } else {
        Err(format!(
            "unexpected text in field list: {:?}",
            between.trim()
        ))
    }
}

/// `"type": "<name>"` values in `body`, ignoring EIP-712 field entries.
fn action_types(body: &str) -> Result<BTreeSet<String>, String> {
    let stripped = re(&FIELD_ENTRY)?.replace_all(body, "");
    Ok(re(&ACTION_TYPE)?
        .captures_iter(&stripped)
        .map(|c| c[1].to_string())
        .collect())
}

/// Split the file at every `def`: each function's text runs to the next `def`.
fn functions(src: &str) -> Result<Vec<(&str, &str)>, String> {
    let defs: Vec<_> = re(&DEF)?
        .captures_iter(src)
        .filter_map(|c| Some((c.get(0)?.start(), c.get(1)?.as_str())))
        .collect();
    let mut out = Vec::with_capacity(defs.len());
    for (i, (start, name)) in defs.iter().enumerate() {
        let end = defs.get(i + 1).map_or(src.len(), |(s, _)| *s);
        out.push((*name, &src[*start..end]));
    }
    if out.is_empty() {
        return Err("no function definitions found".into());
    }
    Ok(out)
}

/// The argument text (inside the parentheses) of every call to `callee` in `body`.
fn calls<'a>(body: &'a str, callee: &str) -> Result<Vec<&'a str>, String> {
    let needle = format!("{callee}(");
    let mut out = Vec::new();
    for (pos, _) in body.match_indices(&needle) {
        let prev = body[..pos].chars().next_back();
        if prev.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        if body[..pos].ends_with("def ") {
            continue;
        }
        let open = pos + callee.len();
        let close = matching_close(body, open)?;
        out.push(&body[open + 1..close]);
    }
    Ok(out)
}

/// Split call arguments at top-level commas, dropping a trailing empty one.
fn split_args(args: &str) -> Result<Vec<&str>, String> {
    let bytes = args.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i)?,
            b'#' => i = skip_comment(bytes, i),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                out.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let last = args[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    Ok(out)
}

/// Index of the bracket closing the one at `open`.
fn matching_close(src: &str, open: usize) -> Result<usize, String> {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = skip_string(bytes, i)?,
            b'#' => i = skip_comment(bytes, i),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("unbalanced brackets at byte {i}"))?;
                if depth == 0 {
                    return Ok(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Err(format!("unclosed bracket at byte {open}"))
}

/// Index of the quote closing the string that starts at `i`.
fn skip_string(bytes: &[u8], i: usize) -> Result<usize, String> {
    let quote = bytes[i];
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 1,
            b if b == quote => return Ok(j),
            b'\n' => break,
            _ => {}
        }
        j += 1;
    }
    Err(format!("unterminated string at byte {i}"))
}

/// Index of the newline ending the comment that starts at `i` (or the last byte).
fn skip_comment(bytes: &[u8], i: usize) -> usize {
    bytes[i..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len().saturating_sub(1), |p| i + p)
}

fn string_literal(arg: &str) -> Option<&str> {
    arg.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .filter(|s| !s.contains('"'))
}

fn is_ident(arg: &str) -> Result<bool, String> {
    Ok(re(&IDENT)?.is_match(arg))
}

fn is_list_name(arg: &str) -> bool {
    arg.ends_with("_TYPES")
}
