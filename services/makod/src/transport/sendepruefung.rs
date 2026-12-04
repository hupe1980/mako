//! The pre-send AHB gate: a rendered Übertragungsdatei is parsed back and held
//! to its release profile before it leaves — over AS4 or in-process loopback.
//!
//! ORDERS AHB 1.1b, ch. 4.13, p. 91 gates Z46 on the sender role and recipient
//! sector. Each known fact belongs to the MP-ID in its own NAD segment.

use crate::party_registry::MpIdRegistry;

/// Why a rendered message may not be sent.
#[derive(Debug)]
pub enum Sperre {
    /// It does not parse.
    Parse(String),
    /// Its validation could not run.
    Validierung(String),
    /// It violates its AHB profile: the refusals.
    Profil(Vec<String>),
}

/// Check the rendered bytes on the sending day using the market parties in NAD+MS and NAD+MR.
///
/// # Errors
///
/// The [`Sperre`] that keeps it from being sent.
pub async fn pruefe(
    platform: &edi_energy::Platform,
    bytes: &[u8],
    registry: &MpIdRegistry,
    directory: Option<(&crate::edifact_api::EdifactApiState, time::OffsetDateTime)>,
    tag: time::Date,
) -> Result<(), Sperre> {
    use edi_energy::EdiEnergyMessage as _;
    let mut parsed = platform
        .parse(bytes)
        .map_err(|e| Sperre::Parse(e.to_string()))?;
    if let Some((state, at)) = directory {
        state.bind_partner_facts(&mut parsed, at).await;
    } else {
        parsed.set_partner_context(registry.partner_context(&parsed));
    }
    let report = parsed
        .validate_on_date(tag)
        .map_err(|e| Sperre::Validierung(e.to_string()))?;
    if report.is_sendable() {
        Ok(())
    } else {
        Err(Sperre::Profil(
            report.sending_refusals().map(|e| e.to_string()).collect(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edi_energy::profile::SkeletonParties;
    use edi_energy::{MessageType, ReleaseRegistry};

    const SENDER: &str = "9900001000002";
    const MSB: &str = "9900001000003";

    fn party(mp_id: &str, role: &str, primary: bool) -> crate::config::PartyConfig {
        crate::config::PartyConfig {
            mp_id: mp_id.into(),
            roles: vec![role.into()],
            primary,
            agency: None,
            as4: None,
        }
    }

    fn registry(role: &str) -> MpIdRegistry {
        MpIdRegistry::from_config(&[party(SENDER, role, true)]).unwrap()
    }

    fn metering_price_sheet(release: &str) -> String {
        include_str!("../../../../crates/edi-energy/tests/fixtures/pricat/valid/pid_27002_2_0e.edi")
            .replace(":UN:2.0e'", &format!(":UN:{release}'"))
            .replace("9900357000004", SENDER)
            .replace("BGM+Z77", "BGM+Z32")
            .replace("9991000000044-01", "4-02-0-015")
    }

    #[tokio::test]
    async fn a_metering_price_sheet_uses_the_addressed_recipient_and_selected_catalogue() {
        for (edition, day) in [
            ("2.0e", time::macros::date!(2026 - 04 - 01)),
            ("2.1", time::macros::date!(2026 - 10 - 01)),
        ] {
            let wire = metering_price_sheet(edition);
            let platform = edi_energy::Platform::with_all_profiles();
            assert!(
                pruefe(&platform, wire.as_bytes(), &registry("LF"), None, day)
                    .await
                    .is_ok()
            );
            let refusal = pruefe(&platform, wire.as_bytes(), &registry("NB"), None, day).await;
            assert!(
                matches!(refusal, Err(Sperre::Profil(issues)) if issues.iter().any(|issue| issue.contains("PRICAT [45]")))
            );
            let restricted = edi_energy::Platform::new(
                ReleaseRegistry::new(platform.registry().all_profiles().to_vec())
                    .with_code_lists(edi_energy::profile::CodeListRegistry::new([])),
            );
            assert!(
                pruefe(&restricted, wire.as_bytes(), &registry("NB"), None, day)
                    .await
                    .is_ok()
            );
        }
    }

    #[test]
    fn a_gas_msb_role_does_not_establish_capacity_for_a_metering_article() {
        use edi_energy::EdiEnergyMessage;
        let parties = MpIdRegistry::from_config(&[
            party("4012345000023", "GMSB", true),
            party(SENDER, "LF", false),
        ])
        .unwrap();
        for edition in ["2.0e", "2.1"] {
            let wire = metering_price_sheet(edition).replace("4-02-0-015", "4-02-0-001");
            let msg = edi_energy::parse(wire.as_bytes()).unwrap();
            let facts = parties.partner_context(&msg);
            assert_eq!(facts.sender.role.as_deref(), Some("MSB"));
            assert_eq!(facts.receiver.role.as_deref(), Some("LF"));
            assert!(facts.sender_msb_capacity.is_none());
            let report = msg
                .validate_on_date_with_partners(time::Date::MAX, &facts)
                .unwrap();
            assert!(report.is_sendable());
            assert!(
                report
                    .infos()
                    .iter()
                    .any(|issue| issue.context_get("missing_context") == Some("45"))
            );
        }
    }

    /// A 17004 from `SENDER` with `SG29 IMD` Grund `Z46`, rendered from the
    /// ORDERS 1.4c skeleton.
    fn anfrage_17004_z46() -> Vec<u8> {
        let profile = ReleaseRegistry::global()
            .profiles_for(MessageType::Orders)
            .find(|p| p.release().as_str() == "1.4c")
            .expect("ORDERS 1.4c is shipped");
        let af = profile.anwendungsfall(17004).expect("17004 is a column");
        let wire = String::from_utf8(
            profile
                .skeleton_interchange(
                    af,
                    &SkeletonParties {
                        sender: SENDER.to_owned(),
                        receiver: MSB.to_owned(),
                    },
                )
                .expect("skeleton"),
        )
        .unwrap();
        let lin = wire.find("LIN+").expect("SG29 LIN");
        let at = lin + wire[lin..].find("IMD++").expect("SG29 IMD") + 5;
        format!("{}Z46{}", &wire[..at], &wire[at + 3..]).into_bytes()
    }

    /// `Z46` is the code a LF or NB sends (ORDERS AHB 1.1b Kap. 4.13, S. 91:
    /// `X [45] ∧ [492]`, `[45]` „Wenn MP-ID in SG2 NAD+MS mit Rolle MSB nicht
    /// vorhanden"): from a MSB deployment it is refused before sending, from a
    /// LF deployment it passes.
    #[tokio::test]
    async fn a_17004_with_z46_is_refused_from_a_msb_deployment_only() {
        let platform = edi_energy::Platform::with_all_profiles();
        let tag = time::macros::date!(2026 - 11 - 13);
        let bytes = anfrage_17004_z46();
        match pruefe(&platform, &bytes, &registry("MSB"), None, tag).await {
            Err(Sperre::Profil(refusals)) => assert!(!refusals.is_empty()),
            other => panic!("a MSB's Z46 must be refused: {other:?}"),
        }
        pruefe(&platform, &bytes, &registry("LF"), None, tag)
            .await
            .unwrap_or_else(|e| panic!("a LF's Z46 is sendable: {e:?}"));
    }

    /// The registry speaks for its own MP-IDs only — each of them one AHB
    /// role, since a two-role MP-ID refuses the boot.
    #[test]
    fn only_an_own_mp_id_has_a_role() {
        let reg = registry("GMSB");
        assert_eq!(reg.ahb_rolle(SENDER), Some("MSB"));
        assert_eq!(reg.ahb_rolle(MSB), None);
        assert!(
            MpIdRegistry::from_config(&[crate::config::PartyConfig {
                mp_id: SENDER.to_owned(),
                roles: vec!["NB".to_owned(), "MSB".to_owned()],
                primary: true,
                agency: None,
                as4: None,
            }])
            .is_err()
        );
    }

    /// Inbound, the sender's role is not known to the receiving deployment, so
    /// the same 17004 leaves `[45]` undecided and is not refused for it.
    #[test]
    fn an_inbound_z46_from_a_sender_of_unknown_role_stays_undecided() {
        let msg = edi_energy::parse(&anfrage_17004_z46()).expect("parses");
        let report = crate::adapters::ahb_pruefung(&msg).expect("ORDERS has a profile");
        assert!(
            report.sending_refusals().next().is_none(),
            "{:?}",
            report.sending_refusals().collect::<Vec<_>>()
        );
    }
    #[test]
    fn ambiguous_nad_leaves_only_that_partys_facts_unknown() {
        let wire = String::from_utf8(anfrage_17004_z46()).unwrap();
        let nad = wire.split('\'').find(|s| s.starts_with("NAD+MS+")).unwrap();
        let ambiguous = wire.replacen(nad, &format!("{nad}'{nad}"), 1);
        let message = edi_energy::parse(ambiguous.as_bytes()).unwrap();
        let parties =
            MpIdRegistry::from_config(&[party(SENDER, "LF", true), party(MSB, "MSB", false)])
                .unwrap();
        let facts = parties.partner_context(&message);
        assert_eq!(facts.sender, Default::default());
        assert_eq!(facts.receiver.role.as_deref(), Some("MSB"));
        assert_eq!(
            facts.receiver.sector,
            Some(edi_energy::profile::Sparte::Strom)
        );
    }

    async fn receipt_state(parties: MpIdRegistry) -> crate::edifact_api::EdifactApiState {
        use mako_engine::{ids::TenantId, store_slatedb::SlateDbStore};
        use std::sync::Arc;
        let store = SlateDbStore::open_in_memory().await.unwrap();
        let directory = Arc::new(store.as_partner_store());
        let tenant = TenantId::from_tenant("operator");
        crate::edifact_api::EdifactApiState {
            platform: Arc::new(edi_energy::Platform::with_all_profiles()),
            pid_router: mako_engine::pid_router::PidRouter::new(),
            mp_id_registry: Arc::new(parties),
            cedar: Arc::new(crate::cedar_authz::CedarAuthorizer::unauthenticated().unwrap()),
            max_body_bytes: 1024 * 1024,
            partner_store: Some(directory),
            tenant_id: tenant,
            dl_sink: Arc::new(store.as_dead_letter_sink(tenant)),
            dispatcher: None,
            contrl_ack: None,
        }
    }

    #[tokio::test]
    async fn the_pricat_adapter_keeps_the_receivers_line_refusal_and_an_ambiguous_role_stays_unknown()
     {
        use edi_energy::EdiEnergyMessage;
        use mako_engine::version::FormatVersion;
        use mako_wim::preisliste::PreislisteCommand;

        let state = receipt_state(registry("NB")).await;
        for (edition, format, at) in [
            (
                "2.0e",
                "FV2025-10-01",
                time::macros::datetime!(2026-04-01 09:00 UTC),
            ),
            (
                "2.1",
                "FV2026-10-01",
                time::macros::datetime!(2026-10-01 09:00 UTC),
            ),
        ] {
            let wire = metering_price_sheet(edition);
            let fv = FormatVersion::parse(format).unwrap();
            let mut msg = state.platform.parse(wire.as_bytes()).unwrap();
            state.bind_partner_facts(&mut msg, at).await;
            let PreislisteCommand::ReceivePricat {
                validation_passed,
                validation_errors,
                ..
            } = crate::adapters::wim_preisliste_registry()
                .dispatch(&msg, &fv)
                .unwrap()
            else {
                panic!("expected receipt command")
            };
            assert!(!validation_passed);
            assert!(validation_errors.iter().any(|e| e.contains("PRICAT [45]")));

            let nad = format!("NAD+MR+{SENDER}::293'");
            let ambiguous = wire
                .replace(&nad, &format!("{nad}{nad}"))
                .replace("UNT+12", "UNT+13");
            let mut msg = state.platform.parse(ambiguous.as_bytes()).unwrap();
            state.bind_partner_facts(&mut msg, at).await;
            assert!(
                msg.partner_context()
                    .and_then(|p| p.receiver.role.as_ref())
                    .is_none()
            );
            let report = crate::adapters::ahb_pruefung(&msg).unwrap();
            assert!(
                report
                    .infos()
                    .iter()
                    .any(|i| i.context_get("missing_context") == Some("45"))
            );
        }
    }

    #[tokio::test]
    async fn pricat_receipt_uses_the_receiving_platforms_article_list() {
        use mako_engine::version::FormatVersion;
        use mako_wim::preisliste::PreislisteCommand;

        let mut state = receipt_state(registry("NB")).await;
        state.platform = std::sync::Arc::new(edi_energy::Platform::new(
            ReleaseRegistry::new(state.platform.registry().all_profiles().to_vec())
                .with_code_lists(edi_energy::profile::CodeListRegistry::new([])),
        ));
        let wire = metering_price_sheet("2.1");
        let interchange = state
            .platform
            .parse_interchange_full(wire.as_bytes())
            .unwrap();
        let mut msg = interchange.messages.into_iter().next().unwrap().message;
        state
            .bind_partner_facts(&mut msg, time::macros::datetime!(2026-10-01 09:00 UTC))
            .await;
        let command = crate::adapters::wim_preisliste_registry()
            .dispatch(&msg, &FormatVersion::parse("FV2026-10-01").unwrap())
            .unwrap();
        assert!(matches!(
            command,
            PreislisteCommand::ReceivePricat {
                validation_passed: true,
                ..
            }
        ));
        let report = crate::adapters::ahb_pruefung(&msg).unwrap();
        assert!(
            report
                .infos()
                .iter()
                .any(|issue| issue.context_get("missing_code_list") == Some("45"))
        );
    }

    #[tokio::test]
    async fn stored_sender_facts_reach_the_workflow_only_for_the_receiving_tenant_and_date() {
        use edi_energy::EdiEnergyMessage;
        use edi_energy::profile::Sparte;
        use mako_engine::{
            ids::TenantId,
            marktrolle::Marktrolle,
            partner::{PartnerRecord, PartnerStore},
        };

        let parties = MpIdRegistry::from_config(&[crate::config::PartyConfig {
            mp_id: MSB.into(),
            roles: vec!["MSB".into()],
            primary: true,
            agency: None,
            as4: None,
        }])
        .unwrap();
        let state = receipt_state(parties).await;
        let tenant = state.tenant_id;
        let directory = state.partner_store.as_ref().unwrap();
        let day = time::macros::datetime!(2026-11-12 23:30 UTC);
        let mut record = PartnerRecord::minimal(SENDER, "https://sender.example/as4");
        record.roles = vec![Marktrolle::Msb];
        record.sector = Some(mako_engine::types::Sparte::Gas);
        record.updated_at = day;
        record.valid_from = Some(day + time::Duration::minutes(1));
        directory
            .upsert(TenantId::from_tenant("other"), &record)
            .await
            .unwrap();
        let mut msg = state.platform.parse(&anfrage_17004_z46()).unwrap();
        state.bind_partner_facts(&mut msg, day).await;
        assert_eq!(
            msg.reference_date(),
            Some(time::macros::date!(2026 - 11 - 13))
        );
        let facts = msg.partner_context().unwrap();
        assert_eq!(facts.sender, Default::default());
        assert_eq!(facts.receiver.sector, Some(Sparte::Strom));
        assert!(
            crate::adapters::ahb_pruefung(&msg)
                .unwrap()
                .iter_issues()
                .any(|i| i
                    .context_get("missing_context")
                    .is_some_and(|ids| ids.contains("45")))
        );
        directory.upsert(tenant, &record).await.unwrap();
        state.bind_partner_facts(&mut msg, day).await;
        assert_eq!(msg.partner_context().unwrap().sender, Default::default());
        state
            .bind_partner_facts(&mut msg, record.valid_from.unwrap())
            .await;
        assert_eq!(
            msg.partner_context().unwrap().sender.sector,
            Some(Sparte::Gas)
        );
        assert!(
            crate::adapters::ahb_pruefung(&msg)
                .unwrap()
                .sending_refusals()
                .any(|i| i.message.contains("Z46"))
        );
        assert!(matches!(
            pruefe(
                &state.platform,
                &anfrage_17004_z46(),
                &state.mp_id_registry,
                Some((&state, record.valid_from.unwrap())),
                time::macros::date!(2026 - 11 - 13)
            )
            .await,
            Err(Sperre::Profil(_))
        ));
    }
}
