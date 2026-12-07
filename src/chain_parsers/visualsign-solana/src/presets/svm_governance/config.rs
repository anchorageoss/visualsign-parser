use super::SVM_GOVERNANCE;
use crate::core::governance;
use crate::core::{SolanaIntegrationConfig, SolanaIntegrationConfigData};

pub struct SvmGovernanceConfig;

impl SolanaIntegrationConfig for SvmGovernanceConfig {
    fn new() -> Self {
        Self
    }

    fn data(&self) -> &SolanaIntegrationConfigData {
        static DATA: std::sync::OnceLock<SolanaIntegrationConfigData> = std::sync::OnceLock::new();
        DATA.get_or_init(|| governance::config_data(std::slice::from_ref(&SVM_GOVERNANCE)))
    }
}
