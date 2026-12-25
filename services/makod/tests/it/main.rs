//! Integration tests of `makod`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

use mako_engine::{
    event_store::{AtomicAppend, InMemoryEventStore},
    outbox::{OutboxMessage, OutboxStore},
    store_slatedb::SlateDbStore,
};

trait ScenarioStore: AtomicAppend + Clone {
    async fn messages(&self) -> Vec<OutboxMessage>;
    async fn fresh() -> Self;
}

impl ScenarioStore for InMemoryEventStore {
    async fn messages(&self) -> Vec<OutboxMessage> {
        self.outbox_messages().await
    }

    async fn fresh() -> Self {
        Self::new()
    }
}

impl ScenarioStore for SlateDbStore {
    async fn messages(&self) -> Vec<OutboxMessage> {
        let count = self.len().await.unwrap();
        let entries = self
            .pending(
                count + 1,
                time::OffsetDateTime::from_unix_timestamp(18_000_000_000).unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(entries.len(), count, "outbox index and counter disagree");
        entries
    }

    async fn fresh() -> Self {
        Self::open_in_memory().await.expect("open scenario store")
    }
}

// Separate test names keep both backends independently selectable in nextest.
macro_rules! store_scenario {
    ($scenario:ident, $workflow:ty, $name:expr $(,)?) => {
        store_scenario!($scenario);
        async fn $scenario<S: crate::ScenarioStore>() {
            crate::replay::exercise::<$workflow, S>($name).await;
        }
    };
    ($scenario:ident) => {
        mod $scenario {
            #[tokio::test]
            async fn memory() {
                crate::replay::scenario(
                    stringify!($scenario),
                    true,
                    super::$scenario::<crate::InMemoryEventStore>(),
                )
                .await;
            }

            #[tokio::test]
            async fn slatedb() {
                crate::replay::scenario(
                    stringify!($scenario),
                    false,
                    super::$scenario::<crate::SlateDbStore>(),
                )
                .await;
            }
        }
    };
}

mod adapter_pid_source;
mod adapter_sts_codes;
mod admin_error_shape;
mod anmeldung_stammdaten_extraction;
mod as4_security;
mod bo4e_version_guard;
mod check_mode;
mod concurrent_spawn;
mod contrl_per_message;
mod deadline_labels;
mod demo_config;
mod door_findings;
mod door_refusal_answers;
mod e2e_ahb_conformance;
mod e2e_ahb_rule_coverage_guard;
mod e2e_anfrage_bestellung;
mod e2e_anmeldung_after_rejection;
mod e2e_anmeldung_answer_routing;
mod e2e_aperak_conformance;
mod e2e_contrl_syntaxfehler;
mod e2e_dispatch_coverage_guard;
mod e2e_driver_histories;
mod e2e_dvgw_gas_transport;
mod e2e_emob_modellwechsel;
mod e2e_esa_werteanfrage_reqote;
mod e2e_esa_wertebestellung;
mod e2e_gas_anfrage_antworten;
mod e2e_gas_stammdatenaenderung;
mod e2e_gas_stammdatenanfrage;
mod e2e_geli_geschaeftsdatenanfrage;
mod e2e_gnb_antwort_gas;
mod e2e_gnb_lf_combined_gas;
mod e2e_gpke_ankuendigung_zuordnung_lf;
mod e2e_gpke_anmeldung_conformance;
mod e2e_gpke_antwort_conformance;
mod e2e_gpke_gda_marktd;
mod e2e_gpke_geschaeftsdatenanfrage;
mod e2e_gpke_lf_abmeldung;
mod e2e_gpke_nb_lieferende;
mod e2e_gpke_neuanlage;
mod e2e_healthy_deadlines;
mod e2e_iftsta_status_routing;
mod e2e_ingest_respawn_after_terminal;
mod e2e_lieferantenwechsel;
mod e2e_lieferbeginn;
mod e2e_lieferbeginn_gas;
mod e2e_lieferende;
mod e2e_lieferende_gas;
mod e2e_loopback;
mod e2e_mabis;
mod e2e_mabis_dispatch;
mod e2e_mabis_listen;
mod e2e_mabis_zuordnungsermaechtigung;
mod e2e_msb_receivers;
mod e2e_mscons_values_reach_the_erp;
mod e2e_nb_lf_combined_strom;
mod e2e_netznutzungsabrechnung;
mod e2e_occupancy_verdicts;
mod e2e_outbox_render_contract;
mod e2e_outbox_type_coverage_guard;
mod e2e_preisanfrage_quotes_routing;
mod e2e_redispatch_eiv;
mod e2e_sperrung;
mod e2e_sperrung_storno_ordchg_routing;
mod e2e_sperrung_storno_routing;
mod e2e_supplier_change_respawn;
mod e2e_unrouted_receivers;
mod e2e_wim_geraeteubernahme;
mod e2e_wim_geraetewechsel;
mod e2e_wim_remadv_routing;
mod e2e_wim_steuerungsauftrag;
mod edifact_dispatch_failure;
mod engine_modules;
mod erp_response_dispatch;
mod ess_fahrplan;
mod geli_gas_datenabruf_frist;
mod health_probes;
mod healthy_deadline_interleavings;
mod inbound_receipt_instant;
mod ingest_antwortfristen;
mod local_writer;
mod malo_cache_key;
mod malo_sync;
mod mcp_round_trips;
mod meldepflicht_coverage;
mod mscons_conformance;
mod occupancy_verdicts;
mod openapi_coverage;
mod orders_columns;
mod outbound_conformance;
mod paket_assignment;
mod pid_reference_guard;
mod process_coverage;
mod projection_prefix_guard;
mod published_claims;
mod published_counts;
mod readme_snippets;
mod redispatch_xml_pipeline;
mod replay;
mod seed_payloads;
mod shadow;
mod sparte_routing;
mod stammdaten_fixture;
mod startup_smoke;
mod support;
mod webdienste_auth;
mod webdienste_signature;
mod workflow_driver_registry;
mod workflow_names;
