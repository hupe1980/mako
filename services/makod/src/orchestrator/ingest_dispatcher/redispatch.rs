//! Redispatch market documents on the EDIFACT transport.

use super::*;
use mako_redispatch::aktivierung::{
    AktivierungCommand, AktivierungWorkflow, MarketDocument, WORKFLOW_NAME, document_key,
};

fn skipped(reason: &'static str) -> IngestOutcome {
    IngestOutcome::Skipped {
        workflow_name: WORKFLOW_NAME,
        reason,
    }
}

pub(super) const INVALID_ASSESSMENT: &str = "invalid_redispatch_assessment";

/// IFTSTA AHB 2.1 ch. 8, pp. 65–70 assigns the tree by sender and status subject.
/// EBD 4.3 ch. 16, pp. 787–790 assigns the decision to its agreement cluster.
fn assessment_matches(pid: u32, segment: &edifact::OwnedSegment) -> bool {
    use mako_pruefung::mabis::codes;
    let expected = match (pid, segment.component_str(0, 0)) {
        (21037, Some("Z27" | "Z28")) => codes::EBD_AUSFALLARBEIT,
        (21037, Some("Z29")) => codes::EBD_GEGENVORSCHLAG,
        (21038, Some("Z27")) => codes::EBD_BTR_AUSFALLARBEIT,
        (21038, Some("Z29" | "Z30")) => codes::EBD_BTR_GEGENVORSCHLAG,
        _ => return false,
    };
    let agrees = match segment.component_str(1, 0) {
        Some("Z30") => true,
        Some("Z32") => false,
        _ => return false,
    };
    segment.component_str(2, 1) == Some(expected)
        && segment
            .component_str(2, 0)
            .and_then(|code| codes::lookup(expected, code))
            .and_then(|decision| decision.ist_zustimmung())
            == Some(agrees)
}

/// Each SG15 status identifies its MSCONS by ACW. ACE identifies a counterproposal.
/// IFTSTA AHB 2.1 ch. 8, pp. 65–70, notes `[523]` and `[524]`.
fn assessed_documents(msg: &AnyMessage, pid: u32) -> Result<Vec<&str>, &'static str> {
    if msg
        .segments()
        .iter()
        .any(|s| s.tag == "STS" && !assessment_matches(pid, s))
    {
        return Err(INVALID_ASSESSMENT);
    }

    let mut originals = Vec::new();
    for consignment in msg.segments().split(|s| s.tag == "CNI").skip(1) {
        let mut assessed = None;
        for status in consignment.split(|s| s.tag == "STS").skip(1) {
            let mut refs = status
                .iter()
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("ACW"));
            let document = refs
                .next()
                .and_then(|s| s.component_str(0, 1))
                .ok_or("no_correlation_key")?;
            // Each SG14 concerns one MSCONS ([525]), even with several status groups.
            if document.trim().is_empty()
                || refs.next().is_some()
                || assessed.is_some_and(|v| v != document)
            {
                return Err("no_correlation_key");
            }
            assessed = Some(document);
        }
        originals.push(assessed.ok_or("no_correlation_key")?);
    }
    (!originals.is_empty())
        .then_some(originals)
        .ok_or("no_correlation_key")
}

/// Candidate originals per reference. Every group must resolve to one common exchange.
fn originals(
    msg: &AnyMessage,
    pid: u32,
    sender: &str,
    receiver: &str,
) -> Result<Vec<[String; 2]>, &'static str> {
    match pid {
        21037 | 21038 => Ok(assessed_documents(msg, pid)?
            .into_iter()
            .map(|number| {
                [
                    document_key(13022, receiver, sender, number),
                    document_key(13022, sender, receiver, number),
                ]
            })
            .collect()),
        13022 => {
            // MSCONS AHB 3.2 ch. 8.5.1, p. 111, [556]/[558]: the other party's order or previous series.
            let mut agi = msg
                .segments()
                .iter()
                .take_while(|s| !matches!(s.tag.as_ref(), "NAD" | "UNS" | "UNT"))
                .filter(|s| s.tag == "RFF" && s.component_str(0, 0) == Some("AGI"));
            let Some(first) = agi.next() else {
                return Ok(Vec::new());
            };
            let number = first
                .component_str(0, 1)
                .filter(|v| !v.trim().is_empty())
                .ok_or("no_correlation_key")?;
            if agi.next().is_some() {
                return Err("ambiguous_market_reference");
            }
            Ok(vec![[
                document_key(17209, receiver, sender, number),
                document_key(13022, receiver, sender, number),
            ]])
        }
        _ => Ok(Vec::new()),
    }
}

impl EdifactIngestDispatcher {
    pub(super) async fn dispatch_redispatch(
        &self,
        msg: &AnyMessage,
        pid: u32,
        inbound: Inbound<'_>,
    ) -> Result<IngestOutcome, EngineError> {
        if !matches!(pid, 13021 | 13022 | 17209 | 21037 | 21038) {
            return Ok(skipped("pid_not_in_dispatch_table"));
        }
        let Some((sender, receiver)) = adapters::message_parties(msg) else {
            return Ok(skipped("no_correlation_key"));
        };
        let Some(number) = adapters::document_number(msg) else {
            return Ok(skipped("no_correlation_key"));
        };
        let own = document_key(pid, sender, receiver, number);
        let original_keys = match originals(msg, pid, sender, receiver) {
            Ok(keys) => keys,
            Err(reason) => return Ok(skipped(reason)),
        };
        let release = msg
            .detect_release()
            .map_err(|e| EngineError::Deserialization(e.to_string()))?;
        let cmd = AktivierungCommand::ReceiveMarketDocument(MarketDocument {
            pid,
            sender: sender.into(),
            receiver: receiver.into(),
            number: number.into(),
            message_ref: msg.message_ref().into(),
            digest: adapters::message_content_digest(release.as_str(), msg.segments())?,
        });
        // A BGM cannot move between exchanges when two responses arrive concurrently.
        let _claim = self.key_locks.acquire(&format!("document/{own}")).await;
        if original_keys.is_empty() {
            return self
                .spawn_or_resume_guarded::<AktivierungWorkflow>(
                    inbound,
                    &own,
                    WORKFLOW_NAME,
                    cmd,
                    &detect_format_version(msg),
                    &[],
                    occupied_by_own_reference,
                )
                .await;
        }
        let registry = self.store.as_process_registry();
        let mut selected = None;
        for keys in original_keys {
            let mut matching = None;
            for key in keys {
                let identities = registry.lookup_correlated(self.tenant_id, &key).await?;
                match response_identity(identities, WORKFLOW_NAME) {
                    Ok(identity) if matching.is_none() => {
                        matching = Some((identity.process_id, key))
                    }
                    Ok(_) => return Ok(skipped("ambiguous_market_reference")),
                    Err(IngestOutcome::Skipped {
                        reason: "process_not_found",
                        ..
                    }) => {}
                    Err(outcome) => return Ok(outcome),
                }
            }
            let Some(found) = matching else {
                return Ok(skipped("process_not_found"));
            };
            if selected.as_ref().is_some_and(|(id, _)| id != &found.0) {
                return Ok(skipped("ambiguous_market_reference"));
            }
            selected = Some(found);
        }
        let (selected_id, key) =
            selected.expect("each nonempty reference group selected its original");
        if registry
            .lookup_correlated(self.tenant_id, &own)
            .await?
            .iter()
            .any(|id| id.workflow_id.name.as_ref() == WORKFLOW_NAME && id.process_id != selected_id)
        {
            return Ok(skipped("ambiguous_market_reference"));
        }
        let keys = [own.as_str()];
        self.resume_by_key_indexing::<AktivierungWorkflow>(
            inbound,
            &key,
            WORKFLOW_NAME,
            cmd,
            &[],
            &keys,
        )
        .await
    }
}
