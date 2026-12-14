//! `mako-gabi-gas` — GaBi Gas process engine for the German gas market
//! (Gasbilanzierung Gas).
//!
//! # Implemented processes
//!
//! | Process | PIDs | Messages |
//! |---|---|---|
//! | Kapazitätsrechnung (capacity billing) | 31010 | INVOIC |
//! | Aggreg. MMM-Rechnung Gas (NB → MGV) | 31007, 31008 | INVOIC |
//! | Allokationsliste Gas (Abonnement, Ablehnung, list) | 17110, 19110, 13013 | ORDERS / ORDRSP / MSCONS |
//! | Allokation (NB/MGV/BKV, receive-and-record) | 70001–70023 | ALOCAT (DVGW) |
//! | Nominierung (Transportkunde ↔ NB/MGV, both ends) | 70030–70039 | NOMINT / NOMRES (DVGW) |
//! | Mehr-/Mindermengenmeldung (NB → MGV, both ends) | 70095, 70096 | SSQNOT (DVGW) |
//!
//! # Note on PID 31011
//!
//! PID 31011 (Rechnung sonstige Leistung / AWH Sperrprozesse Gas, VNB → LFN/LFA)
//! belongs to the **GeLi Gas** domain (BK7-24-01-009) and is implemented in
//! `mako-geli-gas` (`geli-gas-sperrprozesse-invoic` workflow). It is NOT a GaBi
//! Gas (balancing/capacity) process; the direction NB → LF (not NB → BKV)
//! confirms the GeLi Gas context.
//!
//! # Two-crate architecture for GaBi Gas
//!
//! | Crate | Responsibility |
//! |---|---|
//! | `dvgw-edi` | EDIFACT parsing — ALOCAT, NOMINT, NOMRES, SSQNOT (parse at transport boundary in `makod`) |
//! | `mako-gabi-gas` | Process engine — Workflow state machines, PID routing, deadline handling |
//!
//! # Domain background
//!
//! **GaBi Gas** (*Gasbilanzierung Gas*) is the German regulatory framework for
//! gas balancing, set by Bundesnetzagentur (BNetzA) Festlegung. The current
//! version, **GaBi Gas 2.1**, is BNetzA order **BK7-24-01-008**.
//!
//! The framework governs the exchange of gas quantity data between balance
//! responsible parties (BKV), network operators (FNB/VNB), and market area
//! managers (MGV) via standardised EDIFACT messages.
//!
//! # Market roles
//!
//! | Role | Abbrev. | Description |
//! |------|---------|-------------|
//! | Fernleitungsnetzbetreiber | FNB | Gas transmission system operator |
//! | Verteilnetzbetreiber | VNB | Gas distribution system operator |
//! | Bilanzkreisverantwortlicher | BKV | Balance responsible party |
//! | Marktgebietsverantwortlicher | MGV | Market area manager |
//! | Großhändler / Produzent | GH | Gas wholesaler / producer |
//!
//! # Regulatory references
//!
//! - **§20 Abs. 3 EnWG** — the Festlegungskompetenz for gas network
//!   access and balancing
//! - **BNetzA BK7-24-01-008** — GaBi Gas 2.1 ruling (current)
//! - Note: BK7-06-067 is the original **GeLi Gas** ruling, not GaBi Gas
//! - **DVGW G 685** — technical rules for gas metering and allocation

#![forbid(unsafe_code)]
#![warn(clippy::pedantic, clippy::must_use_candidate)]
#![expect(
    clippy::module_name_repetitions,
    reason = "a pedantic style lint this crate does not adopt"
)]
#![expect(
    clippy::doc_markdown,
    reason = "German MaKo terms and BDEW acronyms produce many false positives"
)]
#![expect(
    clippy::too_many_lines,
    reason = "process handle() functions are necessarily verbose"
)]

/// Core GaBi Gas domain types — [`GasDay`], [`GasQuantity`], [`GasBeschaffenheit`],
/// [`Bilanzkreis`], [`NominationQuantity`], [`GasImbalanceSaldo`], etc.
pub mod domain;

/// GaBi Gas portfolio balancing — [`GasMarketRole`], [`GasPortfolioBalance`],
/// [`PortfolioPosition`]. BKV portfolio aggregation across Bilanzkreise.
pub mod portfolio;

/// GaBi Gas INVOIC billing workflow — PIDs 31010, 31007, 31008.
pub mod invoic;

/// GaBi Gas Nomination workflow — NOMINT/NOMRES (Transportkunde ↔ NB/MGV, PIDs 70030–70039).
pub mod nomination;

/// GaBi Gas Allocation workflow — ALOCAT receive-and-record (PIDs 70001–70023).
pub mod allocation;

/// GaBi Gas MMM Allokationsliste Gas — Mehr-/Mindermengen data delivery (MSCONS 13013).
pub mod mmma;

/// GaBi Gas Mehr-/Mindermengenmeldung — SSQNOT receive-and-record (PIDs 70095/70096).
pub mod mehr_mindermengen;

// ── Domain re-exports ─────────────────────────────────────────────────────────

pub use domain::{
    AllokationsSerie, Bilanzkreis, DeliveryPoint, DeliveryPointDirection, GasBeschaffenheit,
    GasBeschaffenheitValidationError, GasDay, GasImbalanceSaldo, GasQualityClass, GasQualityFlag,
    GasQuantity, ImbalanceDirection as GasImbalanceDirection, NominationQuantity,
};
pub use portfolio::{ConservationViolation, GasMarketRole, GasPortfolioBalance, PortfolioPosition};

pub use allocation::{
    ALLOCATION_PIDS, AllocationCommand, AllocationData, AllocationEvent, AllocationState,
    AllocationType, AllocationVersion, FINAL_ALOCAT_DEADLINE_LABEL, GaBiGasAllocationWorkflow,
    WORKFLOW_NAME as ALLOCATION_WORKFLOW_NAME,
};
pub use invoic::{
    GABI_GAS_INVOIC_PIDS, GaBiGasInvoic, GaBiGasInvoicWorkflow,
    SETTLEMENT_WINDOW_LABEL as INVOIC_SETTLEMENT_WINDOW_LABEL,
    WORKFLOW_NAME as INVOIC_WORKFLOW_NAME,
};
pub use mehr_mindermengen::{
    GaBiGasMehrMindermengenWorkflow, MEHR_MINDERMENGEN_PIDS, MehrMindermengenCommand,
    MehrMindermengenData, MehrMindermengenEvent, MehrMindermengenState, MmmVerfahren,
    WORKFLOW_NAME as MEHR_MINDERMENGEN_WORKFLOW_NAME,
};
pub use mmma::{
    GaBiGasMmmaWorkflow, MMMA_MSCONS_PIDS, MmmaCommand, MmmaEvent, MmmaState,
    ORDERS_ANFRAGE_PID as MMMA_ORDERS_ANFRAGE_PID,
    ORDRSP_ABLEHNUNG_PID as MMMA_ORDRSP_ABLEHNUNG_PID, WORKFLOW_NAME as MMMA_WORKFLOW_NAME,
};
pub use nomination::{
    ForwardedOriginal, GaBiGasNominationWorkflow, NOMINATION_PIDS, NOMINT_PIDS,
    NOMRES_DEADLINE_LABEL, NOMRES_PIDS, NominationCommand, NominationCounterparty, NominationData,
    NominationEvent, NominationMenge, NominationPosition, NominationRichtung, NominationState,
    NomresAcceptance, WORKFLOW_NAME as NOMINATION_WORKFLOW_NAME, nomint_payload, nomres_payload,
    single_direction_energy,
};

// ── EngineModule ──────────────────────────────────────────────────────────────

/// Engine module for the GaBi Gas process family.
///
/// Registers all GaBi Gas `Prüfidentifikator` values into the
/// [`mako_engine::pid_router::PidRouter`] at engine startup:
///
/// **INVOIC billing (BDEW / edi-energy):**
/// - PID 31010 → `"gabi-gas-invoic"` ([`GaBiGasInvoicWorkflow`], Kapazitätsrechnung, NB → KN)
/// - PID 31007 → `"gabi-gas-invoic"` (Aggreg. MMM-Rechnung Gas, NB → MGV; Gas-only)
/// - PID 31008 → `"gabi-gas-invoic"` (Aggreg. MMM-selbst ausgest. Rechnung Gas, NB → MGV; Gas-only)
///
/// **MMM Allokationsliste Gas:**
/// - PID 17110 → `"gabi-gas-mmma"` (Anforderung Allokationsliste, LF → NB; the GNB's receiver)
/// - PID 13013 → `"gabi-gas-mmma"` (Marktlokationsscharfe Allokationsliste Gas, NB → LF; Gas-only)
///
/// **DVGW gas transport (Prüfidentifikatoren from `SG1 RFF+Z13`):**
/// - PIDs 70001–70023 → `"gabi-gas-allocation"` (ALOCAT)
/// - PIDs 70030–70039 → `"gabi-gas-nomination"` (NOMINT / NOMRES)
/// - PIDs 70095–70096 → `"gabi-gas-mehr-mindermengen"` (SSQNOT)
///
/// The DVGW formats this crate does **not** cover — SCHEDL, IMBNOT, TRANOT,
/// DELORD/DELRES, CHACAP, NUEVOR, SLPASP and TSIMSG — have no workflow and no
/// Prüfidentifikator here. `dvgw-edi` cannot parse them, so a workflow for one
/// would be unreachable and its registration would overstate what the router
/// handles.
///
/// Note: PID 31011 (Rechnung sonstige Leistung / AWH Sperrprozesse Gas) is
/// handled by `mako-geli-gas` (`geli-gas-sperrprozesse-invoic`), not here.
pub struct GaBiGasModule;

impl mako_engine::builder::EngineModule for GaBiGasModule {
    fn name(&self) -> &'static str {
        "mako-gabi-gas"
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        use mako_engine::driver::WorkflowDriver;
        // Each workflow by type, under its module's own name constant.
        vec![
            WorkflowDriver::of::<invoic::GaBiGasInvoicWorkflow>(invoic::WORKFLOW_NAME),
            WorkflowDriver::of::<nomination::GaBiGasNominationWorkflow>(nomination::WORKFLOW_NAME),
            WorkflowDriver::of::<allocation::GaBiGasAllocationWorkflow>(allocation::WORKFLOW_NAME),
            WorkflowDriver::of::<mmma::GaBiGasMmmaWorkflow>(mmma::WORKFLOW_NAME),
            WorkflowDriver::of::<mehr_mindermengen::GaBiGasMehrMindermengenWorkflow>(
                mehr_mindermengen::WORKFLOW_NAME,
            ),
        ]
    }

    /// A Gasnetzbetreiber or FNB/MGV-side deployment registers the whole
    /// family. A Transportkunde receives NOMRES. A deployment that is only a Lieferant receives one GaBi Gas
    /// message, the marktlokationsscharfe Allokationsliste Gas MSCONS 13013
    /// (Anwendungsübersicht der Prüfidentifikatoren 4.0, lfd. Nr. 12060,
    /// NB an LF), and registers that alone.
    fn register_pids_with_roles(
        &self,
        router: &mut mako_engine::pid_router::PidRouter,
        roles: &mako_engine::marktrolle::DeploymentRoles,
    ) {
        use mako_engine::marktrolle::Marktrolle;
        if [Marktrolle::Nb, Marktrolle::Uenb]
            .into_iter()
            .any(|r| roles.contains(r))
        {
            self.register_pids(router);
            return;
        }
        GasParticipantReplies {
            supplier: roles.contains(Marktrolle::Lf),
            transportkunde: roles.contains(Marktrolle::Tk),
        }
        .register_pids(router);
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        // INVOIC billing PIDs — independent of dvgw-edi.
        for &pid in invoic::GABI_GAS_INVOIC_PIDS {
            router.register(pid, "gabi-gas-invoic");
        }

        // No REMADV registration: every GaBi Gas INVOIC arrives *at* this
        // platform, so the REMADV answering it is one this platform sends. The
        // inbound direction does not exist for the roles modelled here — see
        // the module docs on `invoic`.

        // NOMINT / NOMRES Prüfidentifikatoren (DVGW, 70030–70039).
        for &pid in nomination::NOMINATION_PIDS {
            router.register(pid, "gabi-gas-nomination");
        }

        // ALOCAT Prüfidentifikatoren (DVGW, 70001–70023).
        for &pid in allocation::ALLOCATION_PIDS {
            router.register(pid, "gabi-gas-allocation");
        }

        // SSQNOT Prüfidentifikatoren (DVGW, 70095/70096) — NB → MGV.
        for &pid in mehr_mindermengen::MEHR_MINDERMENGEN_PIDS {
            router.register(pid, mehr_mindermengen::WORKFLOW_NAME);
        }

        // MMM Allokationsliste Gas — MSCONS 13013 (NB → LF, Gas-only).
        //
        // MGV (Marktgebietsverantwortlicher) and the Gas MMM process are
        // Gas-domain only, so 13013 belongs here and not to `mako-gpke`.
        for &pid in mmma::MMMA_MSCONS_PIDS {
            router.register(pid, "gabi-gas-mmma");
        }
        // ORDERS 17110 — the LF's Anforderung reaches the GNB (ORDERS AHB 1.1b
        // Kap. 4.2, „LF an NB"). The LF's own copy of the answer, ORDRSP 19110,
        // resumes its `gpke-allokationsliste` request.
        router.register(mmma::ORDERS_ANFRAGE_PID.as_u32(), mmma::WORKFLOW_NAME);
    }
}

/// Gas receiver roles declared for a deployment without a Gasnetzbetreiber.
pub struct GasParticipantReplies {
    /// Receives the Gas Allokationsliste for a Lieferant.
    pub supplier: bool,
    /// Receives NOMRES for a Transportkunde.
    pub transportkunde: bool,
}

impl mako_engine::builder::EngineModule for GasParticipantReplies {
    fn name(&self) -> &'static str {
        GaBiGasModule.name()
    }

    fn drivers(&self) -> Vec<mako_engine::driver::WorkflowDriver> {
        GaBiGasModule.drivers()
    }

    fn register_pids(&self, router: &mut mako_engine::pid_router::PidRouter) {
        if self.transportkunde {
            for &pid in nomination::NOMRES_PIDS {
                router.register(pid, nomination::WORKFLOW_NAME);
            }
        }
        if self.supplier {
            for &pid in mmma::MMMA_MSCONS_PIDS {
                router.register(pid, mmma::WORKFLOW_NAME);
            }
        }
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;
    use mako_engine::builder::EngineModule as _;
    use mako_engine::marktrolle::DeploymentRoles;
    use mako_engine::pid_router::PidRouter;

    fn routed(roles: &DeploymentRoles) -> Vec<u32> {
        let mut router = PidRouter::new();
        GaBiGasModule.register_pids_with_roles(&mut router, roles);
        let mut v: Vec<u32> = router.registered_pids().collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn the_transportkunde_receives_the_five_nomres_columns() {
        use mako_engine::marktrolle::Marktrolle::{Bkv, Lf, Tk};
        assert_eq!(
            routed(&DeploymentRoles::from_roles([Tk])),
            [70035, 70036, 70037, 70038, 70039]
        );
        assert_eq!(
            routed(&DeploymentRoles::from_roles([Tk, Lf])),
            [13013, 70035, 70036, 70037, 70038, 70039]
        );
        assert!(routed(&DeploymentRoles::from_roles([Bkv])).is_empty());
    }

    /// A Lieferant Gas receives the MMMA list and nothing else of GaBi Gas.
    #[test]
    fn a_lieferant_registers_only_the_allokationsliste() {
        assert_eq!(routed(&DeploymentRoles::lf()), vec![13_013]);
        let nb = routed(&DeploymentRoles::nb());
        assert!(nb.contains(&13_013) && nb.contains(&31_010), "{nb:?}");
        assert!(
            nb.contains(&17_110),
            "the GNB receives the Anforderung: {nb:?}"
        );
        assert!(routed(&DeploymentRoles::msb()).is_empty());
    }
}
