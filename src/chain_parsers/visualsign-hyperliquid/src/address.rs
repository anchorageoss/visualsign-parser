//! Addresses that Hyperliquid signs as text.
//!
//! Hyperliquid signs several addresses as strings rather than as EIP-712 `address`:
//! `destination` in Withdraw, UsdSend, SpotSend and SendAsset is declared `string` in
//! hyperliquid-python-sdk `utils/signing.py` (`WITHDRAW_SIGN_TYPES`,
//! `USD_SEND_SIGN_TYPES`, `SPOT_TRANSFER_SIGN_TYPES`, `SEND_ASSET_SIGN_TYPES`), and every
//! address inside an L1 action is a msgpack `str`. What is hashed is the string's
//! bytes, so the declared type must stay `string`: pinning it to `address` would change
//! the type hash and refuse every real payload.
//!
//! [`HexAddress`] checks that such a string is an address and keeps it verbatim, so the
//! displayed text is exactly the signed text and re-encoding reproduces the signed
//! bytes. The same check applies to values declared EIP-712 `address`.

use std::fmt;

use alloy_primitives::Address;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A `0x` + 40-hex-digit address, kept as the exact string that was signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HexAddress {
    signed: String,
    address: Address,
}

impl HexAddress {
    /// Parse `0x` followed by exactly 40 hex digits.
    ///
    /// Anything else is refused: a missing or uppercase `0X` prefix, a wrong length,
    /// non-hex characters and surrounding whitespace. A mixed-case string must carry a
    /// valid EIP-55 checksum, so a mistyped checksummed address is not accepted as
    /// a different address.
    pub fn parse(s: &str) -> Result<Self, String> {
        let hex = s
            .strip_prefix("0x")
            .ok_or_else(|| format!("address {s:?} must start with 0x"))?;
        if hex.len() != 40 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "address {s:?} must be 0x followed by exactly 40 hex digits"
            ));
        }
        let has_lower = hex.bytes().any(|b| b.is_ascii_lowercase());
        let has_upper = hex.bytes().any(|b| b.is_ascii_uppercase());
        let address = if has_lower && has_upper {
            Address::parse_checksummed(s, None)
                .map_err(|e| format!("address {s:?} has an invalid EIP-55 checksum: {e}"))?
        } else {
            s.parse::<Address>()
                .map_err(|e| format!("address {s:?} is not valid: {e}"))?
        };
        Ok(Self {
            signed: s.to_string(),
            address,
        })
    }

    /// The exact string that was signed.
    pub fn as_str(&self) -> &str {
        &self.signed
    }

    /// The decoded 20-byte address.
    pub fn address(&self) -> Address {
        self.address
    }

    pub fn is_zero(&self) -> bool {
        self.address.is_zero()
    }
}

impl fmt::Display for HexAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.signed)
    }
}

pub(crate) const SERDE_NAME: &str = "HexAddress";

/// Serialises as the signed string, so msgpack re-encoding matches the hashed bytes.
impl Serialize for HexAddress {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_newtype_struct(SERDE_NAME, self.signed.as_str())
    }
}

impl<'de> Deserialize<'de> for HexAddress {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).map_err(D::Error::custom)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const LOWER: &str = "0x5e9ee1089755c3435139848e47e6635505d5a13a";

    #[test]
    fn lowercase_address_is_kept_verbatim() {
        let a = HexAddress::parse(LOWER).unwrap();
        assert_eq!(a.as_str(), LOWER);
        assert_eq!(a.to_string(), LOWER);
        assert_eq!(a.address().to_string().to_lowercase(), LOWER);
        assert!(!a.is_zero());
    }

    #[test]
    fn checksummed_and_uppercase_addresses_are_accepted() {
        let sum = HexAddress::parse(LOWER)
            .unwrap()
            .address()
            .to_checksum(None);
        assert_eq!(HexAddress::parse(&sum).unwrap().as_str(), sum);
        let upper = format!("0x{}", LOWER[2..].to_ascii_uppercase());
        assert_eq!(HexAddress::parse(&upper).unwrap().as_str(), upper);
    }

    #[test]
    fn malformed_addresses_are_refused() {
        let bad_checksum = {
            let sum = HexAddress::parse(LOWER)
                .unwrap()
                .address()
                .to_checksum(None);
            // Flip the case of the first letter so the checksum no longer holds but
            // the string stays mixed-case.
            let pos = sum[2..]
                .find(|c: char| c.is_ascii_alphabetic())
                .map(|i| i + 2)
                .unwrap();
            let mut chars: Vec<char> = sum.chars().collect();
            chars[pos] = if chars[pos].is_ascii_uppercase() {
                chars[pos].to_ascii_lowercase()
            } else {
                chars[pos].to_ascii_uppercase()
            };
            chars.into_iter().collect::<String>()
        };
        let cases = [
            (LOWER[2..].to_string(), "must start with 0x"),
            (format!("0X{}", &LOWER[2..]), "must start with 0x"),
            (format!(" {LOWER}"), "must start with 0x"),
            (format!("{LOWER} "), "exactly 40 hex digits"),
            (format!("{LOWER}\n"), "exactly 40 hex digits"),
            (LOWER[..41].to_string(), "exactly 40 hex digits"),
            (format!("{LOWER}0"), "exactly 40 hex digits"),
            (format!("0x{}g", &LOWER[2..41]), "exactly 40 hex digits"),
            ("0x".to_string(), "exactly 40 hex digits"),
            (String::new(), "must start with 0x"),
            (bad_checksum, "invalid EIP-55 checksum"),
        ];
        for (input, needle) in cases {
            let err = HexAddress::parse(&input).expect_err(&input);
            assert!(err.contains(needle), "{input:?}: {err}");
        }
    }

    #[test]
    fn serde_round_trips_the_signed_string() {
        let a: HexAddress = serde_json::from_str(&format!("\"{LOWER}\"")).unwrap();
        assert_eq!(serde_json::to_string(&a).unwrap(), format!("\"{LOWER}\""));
        let packed = rmp_serde::to_vec(&a).unwrap();
        assert_eq!(packed[0], 0xd9, "msgpack str8, not bin");
        assert_eq!(&packed[2..], LOWER.as_bytes());
        assert!(serde_json::from_str::<HexAddress>("\"0x1234\"").is_err());
    }
}
