//! Read-only module audit data and the cached admin-facing catalog report.

use serde::Serialize;

use super::CombatCatalog;

/// Result of the exhaustive original-module resolution audit.
#[derive(Clone, Debug, Default)]
pub struct ModuleAudit {
    pub garage_modes: Vec<u32>,
    pub blocks: usize,
    pub weapons: usize,
    pub movement: usize,
    pub failures: Vec<String>,
}

/// One module's resolution result in one garage mode.
#[derive(Clone, Debug, Serialize)]
pub struct ModuleGarageAudit {
    pub garage_mode: u32,
    pub name: String,
    pub parsed: bool,
    pub mass: f32,
    pub max_hp: u16,
    pub attack: bool,
    pub movement: bool,
    pub reasons: Vec<String>,
}

/// Read-only per-module view of the exhaustive resolution audit.
#[derive(Clone, Debug, Serialize)]
pub struct ModuleAuditEntry {
    pub type_id: u32,
    pub quality: u32,
    pub mass: f32,
    pub max_hp: u16,
    pub attack: bool,
    pub movement: bool,
    pub parsed: bool,
    pub failed_garages: usize,
    pub garages: Vec<ModuleGarageAudit>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleGarageSummary {
    pub garage_mode: u32,
    pub name: String,
    pub parsed: usize,
    pub failed: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleAuditFailure {
    pub type_id: u32,
    pub garage_mode: u32,
    pub name: String,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleAuditReport {
    pub total: usize,
    pub parsed: usize,
    pub failed: usize,
    pub attack: usize,
    pub movement: usize,
    pub garages: Vec<ModuleGarageSummary>,
    pub items: Vec<ModuleAuditEntry>,
    pub failures: Vec<ModuleAuditFailure>,
}

/// Load and audit the checked-in recovered combat catalog once for the admin API.
pub fn recovered_module_audit() -> Result<&'static ModuleAuditReport, &'static str> {
    static REPORT: std::sync::OnceLock<Result<ModuleAuditReport, &'static str>> =
        std::sync::OnceLock::new();
    REPORT
        .get_or_init(|| {
            let catalog = CombatCatalog::from_recovered_contract(include_bytes!("../defaults/combat-runtime-catalog-20261031.json"))
            .map_err(|_| "recovered combat catalog is invalid")?;
            Ok(catalog.module_audit_report())
        })
        .as_ref()
        .map_err(|failure| *failure)
}
