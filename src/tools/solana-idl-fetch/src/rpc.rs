//! JSON-RPC layer. Everything testable lives in the other modules; this
//! one only moves bytes to an RPC endpoint, behind the [`Rpc`] trait so
//! tests (and record modes) need no network.

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use std::time::Duration;

use crate::json::{self, Json};

/// One getAccountInfo reply, base64-decoded.
#[derive(Clone, Debug)]
pub struct AccountInfo {
    /// Account data, or `None` when the account does not exist.
    pub data: Option<Vec<u8>>,
    /// Owning program (base58), or `None` when the account does not exist.
    pub owner: Option<String>,
    /// Slot the reply was served at (`result.context.slot`).
    pub slot: u64,
}

/// getAccountInfo over JSON-RPC. `data_slice` mirrors the RPC `dataSlice`
/// parameter as `(offset, length)` and limits the returned bytes (base64
/// encoding still applies).
pub trait Rpc {
    fn get_account_info(
        &self,
        address: &str,
        data_slice: Option<(u64, u64)>,
    ) -> Result<AccountInfo>;
}

/// `url` with everything that may carry a credential removed: userinfo
/// (`user:pass@`), query (`?api-key=...`) and fragment. Keeps
/// `scheme://host[:port]/path`, so errors still say which endpoint failed.
/// Use it wherever an RPC URL could reach an error, log line or stderr.
pub fn redact_url(url: &str) -> String {
    // Query and fragment: everything from the first '?' or '#'.
    let without_query = url.split(['?', '#']).next().unwrap_or_default();
    let (scheme, rest) = match without_query.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, without_query),
    };
    // Userinfo: everything up to the last '@' of the authority (the part
    // before the first '/').
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_userinfo, host)| host);
    match scheme {
        Some(scheme) => format!("{scheme}://{host}{path}"),
        None => format!("{host}{path}"),
    }
}

/// Blocking HTTPS JSON-RPC client with a 60-second timeout, like the
/// Python script's `urllib.request.urlopen(req, timeout=60)`.
pub struct HttpRpc {
    url: String,
    /// `url` through [`redact_url`]: the only form that may appear in
    /// errors. `url` itself is only ever handed to the HTTP client.
    redacted_url: String,
    client: reqwest::blocking::Client,
}

impl HttpRpc {
    pub fn new(url: &str) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .context("failed to build the RPC client")?;
        Ok(Self {
            url: url.to_string(),
            redacted_url: redact_url(url),
            client,
        })
    }
}

impl Rpc for HttpRpc {
    fn get_account_info(
        &self,
        address: &str,
        data_slice: Option<(u64, u64)>,
    ) -> Result<AccountInfo> {
        let mut account = vec![
            ("encoding", Json::str("base64")),
            ("commitment", Json::str("finalized")),
        ];
        if let Some((offset, length)) = data_slice {
            account.push((
                "dataSlice",
                Json::object(vec![
                    (
                        "offset",
                        Json::Int(i64::try_from(offset).context("offset too large")?),
                    ),
                    (
                        "length",
                        Json::Int(i64::try_from(length).context("length too large")?),
                    ),
                ]),
            ));
        }
        let request = Json::object(vec![
            ("jsonrpc", Json::str("2.0")),
            ("id", Json::Int(1)),
            ("method", Json::str("getAccountInfo")),
            (
                "params",
                Json::Array(vec![Json::str(address), Json::object(account)]),
            ),
        ]);
        let reply_text = self
            .client
            .post(&self.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(json::canonical(&request))
            .send()
            // reqwest errors carry the full request URL (query and userinfo
            // included) in their Display; strip it and name the redacted
            // URL in the context instead.
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("RPC request to {} failed", self.redacted_url))?
            .text()
            .map_err(reqwest::Error::without_url)
            .with_context(|| format!("failed to read the RPC reply from {}", self.redacted_url))?;
        parse_account_info_reply(&reply_text)
    }
}

/// Decode a getAccountInfo reply: `(data, owner, context.slot)`. `data` and
/// `owner` are `None` when the account does not exist.
fn parse_account_info_reply(reply_text: &str) -> Result<AccountInfo> {
    let reply = json::parse(reply_text).map_err(anyhow::Error::msg)?;
    if let Some(error) = reply.get("error") {
        bail!("RPC error: {}", json::canonical(error));
    }
    let result = reply
        .get("result")
        .ok_or_else(|| anyhow!("RPC reply has no 'result': {}", json::canonical(&reply)))?;
    let slot = result
        .get("context")
        .and_then(|context| context.get("slot"))
        .and_then(Json::as_u64)
        .ok_or_else(|| anyhow!("RPC reply has no integer 'context.slot'"))?;
    let value = result.get("value");
    if value.is_none() || value.is_some_and(Json::is_null) {
        return Ok(AccountInfo {
            data: None,
            owner: None,
            slot,
        });
    }
    let owner = value
        .and_then(|value| value.get("owner"))
        .and_then(Json::as_str)
        .ok_or_else(|| anyhow!("RPC reply has no string 'owner'"))?
        .to_string();
    let encoded = value
        .and_then(|value| value.get("data"))
        .and_then(|data| data.at(0))
        .and_then(Json::as_str)
        .ok_or_else(|| anyhow!("RPC reply has no base64 'data[0]'"))?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .context("RPC reply data is not valid base64")?;
    Ok(AccountInfo {
        data: Some(data),
        owner: Some(owner),
        slot,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn account_found_reply_decodes() {
        let payload = b"hello account";
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let reply = format!(
            "{{\"jsonrpc\":\"2.0\",\"result\":{{\"context\":{{\"slot\":123}},\"value\":{{\"data\":[\"{encoded}\",\"base64\"],\"owner\":\"BPFLoaderUpgradeab1e11111111111111111111111\",\"executable\":true}}}}}}"
        );
        let info = parse_account_info_reply(&reply).unwrap();
        assert_eq!(info.slot, 123);
        assert_eq!(info.data, Some(payload.to_vec()));
        assert_eq!(
            info.owner,
            Some("BPFLoaderUpgradeab1e11111111111111111111111".to_string())
        );
    }

    #[test]
    fn missing_account_reply_decodes_to_none_data() {
        let reply = "{\"jsonrpc\":\"2.0\",\"result\":{\"context\":{\"slot\":9},\"value\":null}}";
        let info = parse_account_info_reply(reply).unwrap();
        assert_eq!(info.slot, 9);
        assert_eq!(info.data, None);
        assert_eq!(info.owner, None);
    }

    #[test]
    fn rpc_error_reply_is_an_error() {
        let reply = "{\"jsonrpc\":\"2.0\",\"error\":{\"code\":-32000,\"message\":\"not found\"}}";
        let err = parse_account_info_reply(reply).unwrap_err().to_string();
        assert!(err.contains("RPC error:"), "{err}");
    }

    #[test]
    fn redact_url_drops_a_query_key() {
        assert_eq!(
            redact_url("https://mainnet.helius-rpc.com/?api-key=SECRET"),
            "https://mainnet.helius-rpc.com/"
        );
        assert_eq!(
            redact_url("https://rpc.example.com:8899/v1/path?api-key=SECRET&x=1#frag"),
            "https://rpc.example.com:8899/v1/path"
        );
        assert_eq!(
            redact_url("https://rpc.example.com#SECRET"),
            "https://rpc.example.com"
        );
    }

    #[test]
    fn redact_url_drops_userinfo() {
        assert_eq!(
            redact_url("https://user:SECRET@rpc.example.com:8899/path"),
            "https://rpc.example.com:8899/path"
        );
        assert_eq!(
            redact_url("https://SECRET@rpc.example.com"),
            "https://rpc.example.com"
        );
        // An '@' in the path is not userinfo; one in the query is dropped
        // with the query.
        assert_eq!(
            redact_url("https://user:SECRET@rpc.example.com/a@b?k=SECRET@x"),
            "https://rpc.example.com/a@b"
        );
    }

    #[test]
    fn redact_url_keeps_a_plain_url_unchanged() {
        for url in [
            "https://api.mainnet-beta.solana.com",
            "https://api.mainnet-beta.solana.com/",
            "http://127.0.0.1:8899",
            "https://rpc.example.com:8899/v1/path",
        ] {
            assert_eq!(redact_url(url), url);
        }
    }

    #[test]
    fn failed_request_error_chain_does_not_leak_the_url_secrets() {
        // Port 1 on loopback refuses the connection, so this fails fast
        // without network. The whole anyhow chain (`{err:#}`, which is how
        // `cli::main` prints errors) must not carry the query or userinfo.
        for url in [
            "http://127.0.0.1:1/?api-key=QUERYSECRET",
            "http://user:USERSECRET@127.0.0.1:1/path#FRAGSECRET",
        ] {
            let rpc = HttpRpc::new(url).unwrap();
            let err = rpc
                .get_account_info("11111111111111111111111111111111", None)
                .unwrap_err();
            for rendered in [format!("{err:#}"), format!("{err:?}")] {
                for secret in ["QUERYSECRET", "USERSECRET", "FRAGSECRET", "api-key"] {
                    assert!(!rendered.contains(secret), "{secret} leaked: {rendered}");
                }
                assert!(rendered.contains("127.0.0.1:1"), "{rendered}");
            }
        }
    }

    #[test]
    fn malformed_replies_are_errors() {
        for reply in [
            "",
            "{}",
            "{\"result\":{}}",
            "{\"result\":{\"context\":{},\"value\":{}}}",
        ] {
            assert!(
                parse_account_info_reply(reply).is_err(),
                "should have rejected {reply}"
            );
        }
    }
}
