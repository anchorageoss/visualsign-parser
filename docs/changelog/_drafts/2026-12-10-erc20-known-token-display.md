---
category: ethereum
label: "Clearer ERC-20 amounts for known tokens"
description: ""
tags: ["Wallet API"]
---
An ERC-20 `approve` for exactly the maximum `uint256` now reads "Unlimited
USDT" (or "Unlimited tokens" for an unknown token) in the summary, instead of a
78-digit number. The amount field keeps the exact value. Other large
allowances, such as `2^255` or the maximum `uint128`, still show the full
number. Scaled amounts drop trailing zeros, so "1.500000 USDC" is now
"1.5 USDC". The SETH token is no longer in the built-in registry, so its
amounts are raw integers and its address shows without a symbol.

Breaking for Rust consumers of `visualsign-ethereum`:
`ContractRegistry::get_token_metadata` is now `pub(crate)`. Its chain-id-less
lookup returns the first match on any chain, so its decimals and symbol are not
safe to format an amount with outside the crate.
