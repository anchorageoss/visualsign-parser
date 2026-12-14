//! EVM chain definitions and utilities
//!
//! This module provides chain ID constants and name lookups for EVM-compatible chains.
//!
//! Chain ID source: <https://github.com/DefiLlama/chainlist/tree/main/constants/additionalChainRegistry>
//! For additional chains, consult the DefiLlama chainlist repository.

/// Macro to define network constants and generate lookup functions from a single source.
///
/// Each entry: (chain_module, network_const, chain_id, display_name, fee_paying_asset_symbol)
/// Generates:
/// - `id::{chain_module}::{network_const}` constants
/// - `get_network_name()` - chain_id -> display name
/// - `get_fee_paying_asset_symbol()` - chain_id -> fee-paying asset ticker (e.g., "ETH", "POL")
/// - `chain_id_to_network_id()` - chain_id -> canonical ID (e.g., "ETHEREUM_MAINNET")
/// - `network_id_to_chain_id()` - canonical ID -> chain_id
macro_rules! define_networks {
    (
        $(
            $chain:ident {
                $( $network:ident = $id:expr => $display:expr, $symbol:expr ),* $(,)?
            }
        ),* $(,)?
    ) => {
        /// Chain ID constants grouped by network family
        ///
        /// Use these constants instead of magic numbers throughout the codebase.
        /// Example: `id::ethereum::MAINNET` instead of `1u64`
        pub mod id {
            $(
                pub mod $chain {
                    $( pub const $network: u64 = $id; )*
                }
            )*
        }

        /// Returns a human-readable network name from chain ID.
        ///
        /// Only includes networks defined in the `id` module.
        pub fn get_network_name(chain_id: Option<u64>) -> String {
            match chain_id {
                $($(
                    Some(id::$chain::$network) => $display.to_string(),
                )*)*
                Some(chain_id) => format!("Unknown Network (Chain ID: {chain_id})"),
                None => "Unknown Network".to_string(),
            }
        }

        /// Returns the fee-paying asset symbol for a given chain ID, if known.
        ///
        /// For known networks, returns the configured symbol (e.g., "ETH", "POL", "BNB").
        /// For unknown chains, returns `None`.
        pub fn get_fee_paying_asset_symbol(chain_id: u64) -> Option<&'static str> {
            match chain_id {
                $($(
                    id::$chain::$network => Some($symbol),
                )*)*
                _ => None,
            }
        }

        /// Converts a chain ID to its canonical network identifier string.
        ///
        /// Returns the standardized network identifier (e.g., "ETHEREUM_MAINNET") for known chains,
        /// or `None` for unknown chain IDs.
        pub fn chain_id_to_network_id(chain_id: u64) -> Option<&'static str> {
            match chain_id {
                $($(
                    id::$chain::$network => Some(concat!(stringify!($chain), "_", stringify!($network)).to_uppercase().leak()),
                )*)*
                _ => None,
            }
        }

        /// Converts a canonical network identifier string to its chain ID.
        ///
        /// This is the inverse of `chain_id_to_network_id`. Case-insensitive.
        pub fn network_id_to_chain_id(network_id: &str) -> Option<u64> {
            // Compare case-insensitively
            let input = network_id.to_uppercase();
            $($(
                if input == concat!(stringify!($chain), "_", stringify!($network)).to_uppercase() {
                    return Some(id::$chain::$network);
                }
            )*)*
            None
        }
    };
}

// Define all supported networks
// Format: chain { NETWORK = chain_id => "Display Name", "FeePayingAssetSymbol" }
define_networks! {
    // L1 Chains
    ethereum {
        MAINNET = 1 => "Ethereum Mainnet", "ETH",
        SEPOLIA = 11155111 => "Ethereum Sepolia", "ETH",
        GOERLI = 5 => "Ethereum Goerli (deprecated)", "ETH",
        HOLESKY = 17000 => "Ethereum Holesky", "ETH",
        HOODI = 560048 => "Ethereum Hoodi", "ETH",
    },
    bsc {
        MAINNET = 56 => "BNB Smart Chain Mainnet", "BNB",
        TESTNET = 97 => "BNB Smart Chain Testnet", "BNB",
    },
    polygon {
        MAINNET = 137 => "Polygon Mainnet", "POL",
        AMOY = 80002 => "Polygon Amoy", "POL",
    },
    avalanche {
        MAINNET = 43114 => "Avalanche C-Chain", "AVAX",
        FUJI = 43113 => "Avalanche Fuji Testnet", "AVAX",
    },
    fantom {
        MAINNET = 250 => "Fantom Opera", "FTM",
    },
    gnosis {
        MAINNET = 100 => "Gnosis Chain", "XDAI",
    },
    celo {
        MAINNET = 42220 => "Celo Mainnet", "CELO",
        ALFAJORES = 44787 => "Celo Alfajores Testnet", "CELO",
    },

    // L2 Chains - Optimistic Rollups
    optimism {
        MAINNET = 10 => "OP Mainnet", "ETH",
        SEPOLIA = 11155420 => "OP Sepolia", "ETH",
    },
    arbitrum {
        MAINNET = 42161 => "Arbitrum One", "ETH",
        SEPOLIA = 421614 => "Arbitrum Sepolia", "ETH",
    },
    base {
        MAINNET = 8453 => "Base", "ETH",
        SEPOLIA = 84532 => "Base Sepolia", "ETH",
    },
    blast {
        MAINNET = 81457 => "Blast", "ETH",
    },
    mantle {
        MAINNET = 5000 => "Mantle", "MNT",
    },
    worldchain {
        MAINNET = 480 => "World Chain", "ETH",
    },

    // L2 Chains - ZK Rollups
    zksync {
        MAINNET = 324 => "zkSync Era", "ETH",
        SEPOLIA = 300 => "zkSync Sepolia", "ETH",
    },
    linea {
        MAINNET = 59144 => "Linea", "ETH",
    },
    scroll {
        MAINNET = 534352 => "Scroll", "ETH",
    },

    // App-Specific Chains
    zora {
        MAINNET = 7777777 => "Zora", "ETH",
    },
    unichain {
        MAINNET = 130 => "Unichain", "ETH",
    },

    // L2 Chains - ETH as the fee-paying asset
    shape {
        MAINNET = 360 => "Shape", "ETH",
    },
    morph {
        MAINNET = 2818 => "Morph", "ETH",
    },
    megaeth {
        MAINNET = 4326 => "MegaETH", "ETH",
        SEPOLIA = 6343 => "MegaETH Sepolia", "ETH",
    },
    robinhood {
        MAINNET = 4663 => "Robinhood Chain", "ETH",
    },
    ink {
        MAINNET = 57073 => "Ink", "ETH",
        SEPOLIA = 763373 => "Ink Sepolia", "ETH",
    },
    bob {
        MAINNET = 60808 => "BOB", "ETH",
        SEPOLIA = 808813 => "BOB Sepolia", "ETH",
    },
    doma {
        MAINNET = 97477 => "Doma", "ETH",
    },
    gensyn {
        MAINNET = 685689 => "Gensyn", "ETH",
        SEPOLIA = 685685 => "Gensyn Sepolia", "ETH",
    },

    // EVM chains with their own fee-paying asset
    xdc {
        MAINNET = 50 => "XDC Network", "XDC",
    },
    monad {
        MAINNET = 143 => "Monad", "MON",
        TESTNET = 10143 => "Monad Testnet", "MON",
    },
    camp {
        MAINNET = 484 => "Camp", "CAMP",
    },
    stable {
        MAINNET = 988 => "Stable", "USDT0",
    },
    hyperevm {
        // HyperEVM's docs use 999 for mainnet; ethereum-lists lists 999 as Wanchain Testnet.
        // A Wanchain Testnet transaction would therefore show HyperEVM as its network.
        MAINNET = 999 => "HyperEVM", "HYPE",
        TESTNET = 998 => "HyperEVM Testnet", "HYPE",
    },
    sei {
        MAINNET = 1329 => "Sei", "SEI",
        TESTNET = 1328 => "Sei Testnet", "SEI",
    },
    vana {
        MAINNET = 1480 => "Vana", "VANA",
        MOKSHA = 14800 => "Vana Moksha Testnet", "VANA",
    },
    pharos {
        MAINNET = 1672 => "Pharos", "PROS",
        TESTNET = 688689 => "Pharos Testnet", "PROS",
    },
    citrea {
        MAINNET = 4114 => "Citrea", "cBTC",
        TESTNET = 5115 => "Citrea Testnet", "cBTC",
    },
    arc {
        MAINNET = 5042 => "Arc", "USDC",
    },
    plasma {
        MAINNET = 9745 => "Plasma", "XPL",
    },
    mezo {
        MAINNET = 31612 => "Mezo", "BTC",
    },
    adi {
        MAINNET = 36900 => "ADI Chain", "ADI",
    },
    etherlink {
        MAINNET = 42793 => "Etherlink", "XTZ",
    },
    plume {
        MAINNET = 98866 => "Plume", "PLUME",
    },
}

/// Parses a network identifier from either a chain ID (as string) or network name.
///
/// Accepts:
/// - Numeric chain ID as string: "1", "137", "42161"
/// - Canonical network name: "ETHEREUM_MAINNET", "POLYGON_MAINNET" (case-insensitive)
///
/// Returns the canonical network identifier string, or `None` if not recognized.
///
/// # Examples
/// ```
/// use visualsign_ethereum::networks::parse_network;
///
/// // By chain ID
/// assert_eq!(parse_network("1"), Some("ETHEREUM_MAINNET".to_string()));
/// assert_eq!(parse_network("137"), Some("POLYGON_MAINNET".to_string()));
///
/// // By name (case-insensitive)
/// assert_eq!(parse_network("ethereum_mainnet"), Some("ETHEREUM_MAINNET".to_string()));
/// ```
pub fn parse_network(input: &str) -> Option<String> {
    // First, try parsing as a chain ID
    if let Ok(chain_id) = input.parse::<u64>() {
        return chain_id_to_network_id(chain_id).map(|s| s.to_string());
    }

    // Otherwise, validate as a known network name (case-insensitive)
    if network_id_to_chain_id(input).is_some() {
        // Return the canonical form from chain_id_to_network_id for consistency
        let chain_id = network_id_to_chain_id(input)?;
        chain_id_to_network_id(chain_id).map(|s| s.to_string())
    } else {
        None
    }
}

/// Extracts chain_id from ChainMetadata
///
/// Returns the chain_id from metadata, or None if metadata is not provided or invalid.
/// The CLI can apply its own defaults (e.g., Ethereum Mainnet), while the gRPC path
/// can fallback to the transaction's chain_id.
///
/// # Arguments
/// * `chain_metadata` - Optional ChainMetadata from VisualSignOptions
///
/// # Returns
/// Some(chain_id) if valid metadata is provided, None otherwise
///
/// # Examples
/// ```ignore
/// use visualsign_ethereum::networks::extract_chain_id_from_metadata;
/// use generated::parser::{ChainMetadata, EthereumMetadata, chain_metadata};
///
/// let metadata = ChainMetadata {
///     metadata: Some(chain_metadata::Metadata::Ethereum(EthereumMetadata {
///         network_id: Some("POLYGON_MAINNET".to_string()),
///         abi_mappings: Default::default(),
///     })),
/// };
///
/// let chain_id = extract_chain_id_from_metadata(Some(&metadata));
/// assert_eq!(chain_id, Some(137));
/// ```
pub fn extract_chain_id_from_metadata(
    chain_metadata: Option<&generated::parser::ChainMetadata>,
) -> Option<u64> {
    use generated::parser::chain_metadata;

    let metadata = chain_metadata?;
    let inner_metadata = metadata.metadata.as_ref()?;

    // Deliberately not an exhaustive match: this crate reads Ethereum metadata
    // and has no business naming the other chains' variants. Any non-Ethereum
    // metadata carries no Ethereum chain id by definition.
    let chain_metadata::Metadata::Ethereum(eth_metadata) = inner_metadata else {
        return None;
    };
    let network_id = eth_metadata.network_id.as_ref()?;
    network_id_to_chain_id(network_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every network, for parametrized testing: (chain_id, network_id, display_name, fee_paying_asset_symbol)
    const ALL_NETWORKS: &[(u64, &str, &str, &str)] = &[
        (
            id::ethereum::MAINNET,
            "ETHEREUM_MAINNET",
            "Ethereum Mainnet",
            "ETH",
        ),
        (
            id::ethereum::SEPOLIA,
            "ETHEREUM_SEPOLIA",
            "Ethereum Sepolia",
            "ETH",
        ),
        (
            id::ethereum::GOERLI,
            "ETHEREUM_GOERLI",
            "Ethereum Goerli (deprecated)",
            "ETH",
        ),
        (
            id::ethereum::HOLESKY,
            "ETHEREUM_HOLESKY",
            "Ethereum Holesky",
            "ETH",
        ),
        (
            id::bsc::MAINNET,
            "BSC_MAINNET",
            "BNB Smart Chain Mainnet",
            "BNB",
        ),
        (
            id::bsc::TESTNET,
            "BSC_TESTNET",
            "BNB Smart Chain Testnet",
            "BNB",
        ),
        (
            id::polygon::MAINNET,
            "POLYGON_MAINNET",
            "Polygon Mainnet",
            "POL",
        ),
        (id::polygon::AMOY, "POLYGON_AMOY", "Polygon Amoy", "POL"),
        (
            id::avalanche::MAINNET,
            "AVALANCHE_MAINNET",
            "Avalanche C-Chain",
            "AVAX",
        ),
        (
            id::avalanche::FUJI,
            "AVALANCHE_FUJI",
            "Avalanche Fuji Testnet",
            "AVAX",
        ),
        (id::fantom::MAINNET, "FANTOM_MAINNET", "Fantom Opera", "FTM"),
        (
            id::gnosis::MAINNET,
            "GNOSIS_MAINNET",
            "Gnosis Chain",
            "XDAI",
        ),
        (id::celo::MAINNET, "CELO_MAINNET", "Celo Mainnet", "CELO"),
        (
            id::celo::ALFAJORES,
            "CELO_ALFAJORES",
            "Celo Alfajores Testnet",
            "CELO",
        ),
        (
            id::optimism::MAINNET,
            "OPTIMISM_MAINNET",
            "OP Mainnet",
            "ETH",
        ),
        (
            id::optimism::SEPOLIA,
            "OPTIMISM_SEPOLIA",
            "OP Sepolia",
            "ETH",
        ),
        (
            id::arbitrum::MAINNET,
            "ARBITRUM_MAINNET",
            "Arbitrum One",
            "ETH",
        ),
        (
            id::arbitrum::SEPOLIA,
            "ARBITRUM_SEPOLIA",
            "Arbitrum Sepolia",
            "ETH",
        ),
        (id::base::MAINNET, "BASE_MAINNET", "Base", "ETH"),
        (id::base::SEPOLIA, "BASE_SEPOLIA", "Base Sepolia", "ETH"),
        (id::blast::MAINNET, "BLAST_MAINNET", "Blast", "ETH"),
        (id::mantle::MAINNET, "MANTLE_MAINNET", "Mantle", "MNT"),
        (
            id::worldchain::MAINNET,
            "WORLDCHAIN_MAINNET",
            "World Chain",
            "ETH",
        ),
        (id::zksync::MAINNET, "ZKSYNC_MAINNET", "zkSync Era", "ETH"),
        (id::linea::MAINNET, "LINEA_MAINNET", "Linea", "ETH"),
        (id::scroll::MAINNET, "SCROLL_MAINNET", "Scroll", "ETH"),
        (id::zora::MAINNET, "ZORA_MAINNET", "Zora", "ETH"),
        (id::unichain::MAINNET, "UNICHAIN_MAINNET", "Unichain", "ETH"),
        (
            id::ethereum::HOODI,
            "ETHEREUM_HOODI",
            "Ethereum Hoodi",
            "ETH",
        ),
        (
            id::zksync::SEPOLIA,
            "ZKSYNC_SEPOLIA",
            "zkSync Sepolia",
            "ETH",
        ),
        (id::shape::MAINNET, "SHAPE_MAINNET", "Shape", "ETH"),
        (id::morph::MAINNET, "MORPH_MAINNET", "Morph", "ETH"),
        (id::megaeth::MAINNET, "MEGAETH_MAINNET", "MegaETH", "ETH"),
        (
            id::megaeth::SEPOLIA,
            "MEGAETH_SEPOLIA",
            "MegaETH Sepolia",
            "ETH",
        ),
        (
            id::robinhood::MAINNET,
            "ROBINHOOD_MAINNET",
            "Robinhood Chain",
            "ETH",
        ),
        (id::ink::MAINNET, "INK_MAINNET", "Ink", "ETH"),
        (id::ink::SEPOLIA, "INK_SEPOLIA", "Ink Sepolia", "ETH"),
        (id::bob::MAINNET, "BOB_MAINNET", "BOB", "ETH"),
        (id::bob::SEPOLIA, "BOB_SEPOLIA", "BOB Sepolia", "ETH"),
        (id::doma::MAINNET, "DOMA_MAINNET", "Doma", "ETH"),
        (id::gensyn::MAINNET, "GENSYN_MAINNET", "Gensyn", "ETH"),
        (
            id::gensyn::SEPOLIA,
            "GENSYN_SEPOLIA",
            "Gensyn Sepolia",
            "ETH",
        ),
        (id::xdc::MAINNET, "XDC_MAINNET", "XDC Network", "XDC"),
        (id::monad::MAINNET, "MONAD_MAINNET", "Monad", "MON"),
        (id::monad::TESTNET, "MONAD_TESTNET", "Monad Testnet", "MON"),
        (id::camp::MAINNET, "CAMP_MAINNET", "Camp", "CAMP"),
        (id::stable::MAINNET, "STABLE_MAINNET", "Stable", "USDT0"),
        (
            id::hyperevm::MAINNET,
            "HYPEREVM_MAINNET",
            "HyperEVM",
            "HYPE",
        ),
        (
            id::hyperevm::TESTNET,
            "HYPEREVM_TESTNET",
            "HyperEVM Testnet",
            "HYPE",
        ),
        (id::sei::MAINNET, "SEI_MAINNET", "Sei", "SEI"),
        (id::sei::TESTNET, "SEI_TESTNET", "Sei Testnet", "SEI"),
        (id::vana::MAINNET, "VANA_MAINNET", "Vana", "VANA"),
        (
            id::vana::MOKSHA,
            "VANA_MOKSHA",
            "Vana Moksha Testnet",
            "VANA",
        ),
        (id::pharos::MAINNET, "PHAROS_MAINNET", "Pharos", "PROS"),
        (
            id::pharos::TESTNET,
            "PHAROS_TESTNET",
            "Pharos Testnet",
            "PROS",
        ),
        (id::citrea::MAINNET, "CITREA_MAINNET", "Citrea", "cBTC"),
        (
            id::citrea::TESTNET,
            "CITREA_TESTNET",
            "Citrea Testnet",
            "cBTC",
        ),
        (id::arc::MAINNET, "ARC_MAINNET", "Arc", "USDC"),
        (id::plasma::MAINNET, "PLASMA_MAINNET", "Plasma", "XPL"),
        (id::mezo::MAINNET, "MEZO_MAINNET", "Mezo", "BTC"),
        (id::adi::MAINNET, "ADI_MAINNET", "ADI Chain", "ADI"),
        (
            id::etherlink::MAINNET,
            "ETHERLINK_MAINNET",
            "Etherlink",
            "XTZ",
        ),
        (id::plume::MAINNET, "PLUME_MAINNET", "Plume", "PLUME"),
    ];

    #[test]
    fn test_all_networks_get_network_name() {
        for &(chain_id, _, display_name, _) in ALL_NETWORKS {
            assert_eq!(get_network_name(Some(chain_id)), display_name);
        }
    }

    #[test]
    fn test_all_networks_get_fee_paying_asset_symbol() {
        for &(chain_id, _, _, symbol) in ALL_NETWORKS {
            assert_eq!(get_fee_paying_asset_symbol(chain_id), Some(symbol));
        }
    }

    #[test]
    fn test_get_fee_paying_asset_symbol_unknown_returns_none() {
        assert_eq!(get_fee_paying_asset_symbol(999999999), None);
        assert_eq!(get_fee_paying_asset_symbol(0), None);
    }

    #[test]
    fn test_all_networks_chain_id_to_network_id() {
        for &(chain_id, network_id, _, _) in ALL_NETWORKS {
            assert_eq!(chain_id_to_network_id(chain_id), Some(network_id));
        }
    }

    #[test]
    fn test_all_networks_network_id_to_chain_id() {
        for &(chain_id, network_id, _, _) in ALL_NETWORKS {
            assert_eq!(network_id_to_chain_id(network_id), Some(chain_id));
        }
    }

    #[test]
    fn test_all_networks_parse_network_by_chain_id() {
        for &(chain_id, network_id, _, _) in ALL_NETWORKS {
            assert_eq!(
                parse_network(&chain_id.to_string()),
                Some(network_id.to_string())
            );
        }
    }

    #[test]
    fn test_all_networks_parse_network_by_name() {
        for &(_, network_id, _, _) in ALL_NETWORKS {
            assert_eq!(parse_network(network_id), Some(network_id.to_string()));
        }
    }

    #[test]
    fn test_all_networks_roundtrip() {
        for &(chain_id, network_id, _, _) in ALL_NETWORKS {
            assert_eq!(chain_id_to_network_id(chain_id), Some(network_id));
            assert_eq!(network_id_to_chain_id(network_id), Some(chain_id));
            assert_eq!(
                parse_network(&chain_id.to_string()),
                Some(network_id.to_string())
            );
        }
    }

    #[test]
    fn test_network_id_case_insensitive() {
        // Test case insensitivity for representative networks
        assert_eq!(
            network_id_to_chain_id("ethereum_mainnet"),
            Some(id::ethereum::MAINNET)
        );
        assert_eq!(
            network_id_to_chain_id("Ethereum_Mainnet"),
            Some(id::ethereum::MAINNET)
        );
        assert_eq!(
            network_id_to_chain_id("POLYGON_mainnet"),
            Some(id::polygon::MAINNET)
        );
        assert_eq!(
            parse_network("arbitrum_mainnet"),
            Some("ARBITRUM_MAINNET".to_string())
        );
        assert_eq!(
            parse_network("Base_Mainnet"),
            Some("BASE_MAINNET".to_string())
        );
    }

    #[test]
    fn test_get_network_name_none() {
        assert_eq!(get_network_name(None), "Unknown Network");
    }

    #[test]
    fn test_get_network_name_unknown_chain_id() {
        let result = get_network_name(Some(999999999));
        assert!(result.contains("Unknown Network"));
        assert!(result.contains("999999999"));
    }

    #[test]
    fn test_chain_id_to_network_id_unknown() {
        assert_eq!(chain_id_to_network_id(999999999), None);
        assert_eq!(chain_id_to_network_id(0), None);
        assert_eq!(chain_id_to_network_id(u64::MAX), None);
    }

    #[test]
    fn test_network_id_to_chain_id_unknown() {
        assert_eq!(network_id_to_chain_id("UNKNOWN_NETWORK"), None);
        assert_eq!(network_id_to_chain_id(""), None);
        assert_eq!(network_id_to_chain_id("ETHEREUM_TESTNET"), None);
        assert_eq!(network_id_to_chain_id("POLYGON_SEPOLIA"), None);
    }

    #[test]
    fn test_parse_network_invalid_chain_id() {
        assert_eq!(parse_network("999999999"), None);
        assert_eq!(parse_network("0"), None);
    }

    #[test]
    fn test_parse_network_invalid_name() {
        assert_eq!(parse_network("UNKNOWN_NETWORK"), None);
        assert_eq!(parse_network("ETHEREUM_TESTNET"), None);
        assert_eq!(parse_network(""), None);
    }

    #[test]
    fn test_parse_network_non_numeric() {
        assert_eq!(parse_network("not_a_number"), None);
        assert_eq!(parse_network("chain-1"), None);
        assert_eq!(parse_network("0x1"), None);
    }

    #[test]
    fn test_constants_are_unique() {
        let mut seen_ids = std::collections::BTreeSet::new();
        for &(chain_id, _, _, _) in ALL_NETWORKS {
            assert!(seen_ids.insert(chain_id));
        }

        let mut seen_names = std::collections::BTreeSet::new();
        for &(_, network_id, _, _) in ALL_NETWORKS {
            assert!(seen_names.insert(network_id));
        }

        let mut seen_displays = std::collections::BTreeSet::new();
        for &(_, _, display, _) in ALL_NETWORKS {
            assert!(seen_displays.insert(display));
        }
    }

    #[test]
    fn test_network_id_format_consistency() {
        for &(_, network_id, _, _) in ALL_NETWORKS {
            assert!(network_id.contains('_'));
            let parts: Vec<&str> = network_id.split('_').collect();
            assert_eq!(parts.len(), 2);
            let (chain_part, network_part) = (parts[0], parts[1]);
            assert!(
                chain_part
                    .chars()
                    .all(|c| c.is_uppercase() || c.is_numeric())
            );
            assert!(
                network_part
                    .chars()
                    .all(|c| c.is_uppercase() || c.is_numeric())
            );
        }
    }
}
