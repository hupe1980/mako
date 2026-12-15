//! In-memory [`ProcessProjectionRepository`] for tests.

use std::{collections::HashMap, sync::Mutex};

use time::Date;
use uuid::Uuid;

use crate::obs::{
    domain::{DeadlineRisk, KpiReport, ObsQuery, ProcessProjection, ProcessState},
    error::ObsError,
    repository::ProcessProjectionRepository,
};

/// Thread-safe in-memory projection store.
#[derive(Debug, Default)]
pub struct InMemoryProcessProjectionRepository {
    projections: Mutex<HashMap<Uuid, ProcessProjection>>,
}

impl InMemoryProcessProjectionRepository {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl ProcessProjectionRepository for InMemoryProcessProjectionRepository {
    async fn upsert(&self, p: &ProcessProjection) -> Result<(), ObsError> {
        let mut guard = self.projections.lock().unwrap();
        guard.insert(p.process_id, p.clone());
        Ok(())
    }

    async fn query(&self, q: &ObsQuery) -> Result<Vec<ProcessProjection>, ObsError> {
        q.validate()?;
        let guard = self.projections.lock().unwrap();
        let mut results: Vec<ProcessProjection> = guard
            .values()
            .filter(|p| {
                q.state.is_none_or(|s| p.state == s)
                    && q.pid.is_none_or(|pid| p.pid == pid)
                    && q.answer_context.is_none_or(|c| p.answer_context == c)
                    && q.document.as_ref().is_none_or(|d| {
                        p.market_reference.as_ref().is_some_and(|r| {
                            &r.document == d
                                && q.transaction
                                    .as_ref()
                                    .is_none_or(|t| r.transaction.as_ref() == Some(t))
                        })
                    })
                    && q.partner_mp_id
                        .as_deref()
                        .is_none_or(|g| p.partner_mp_id.as_deref() == Some(g))
                    && q.mdm_role
                        .as_deref()
                        .is_none_or(|r| p.mdm_role.as_deref() == Some(r))
                    && q.since.is_none_or(|s| p.started_at >= s)
                    && q.tenant.as_deref().is_none_or(|t| p.tenant == t)
                    && q.family.as_deref().is_none_or(|f| p.family == f)
            })
            .cloned()
            .collect();

        results.sort_by_key(|r| (std::cmp::Reverse(r.last_event_at), r.process_id));
        results.truncate(q.limit as usize);
        Ok(results)
    }

    async fn get(
        &self,
        process_id: Uuid,
        tenant: &str,
    ) -> Result<Option<ProcessProjection>, ObsError> {
        let guard = self.projections.lock().unwrap();
        // Filtered here too: a double that ignores the tenant reports every
        // tenant-scoping test green whatever the production impl does.
        Ok(guard
            .get(&process_id)
            .filter(|p| p.tenant == tenant)
            .cloned())
    }

    async fn kpi_report(
        &self,
        pid: u32,
        from: Date,
        to: Date,
        _tenant: &str,
    ) -> Result<KpiReport, ObsError> {
        let guard = self.projections.lock().unwrap();
        let relevant: Vec<_> = guard
            .values()
            .filter(|p| p.pid == pid && p.started_at.date() >= from && p.started_at.date() <= to)
            .collect();

        if relevant.is_empty() {
            return Err(ObsError::NoKpiData {
                pid,
                from: from.to_string(),
                to: to.to_string(),
            });
        }

        let count = |state: ProcessState| -> u64 {
            relevant.iter().filter(|p| p.state == state).count() as u64
        };
        let total = relevant.len() as u64;
        let with_frist = relevant.iter().filter(|p| p.deadline_at.is_some()).count() as u64;
        let now = time::OffsetDateTime::now_utc();
        let breached = relevant
            .iter()
            .filter(|p| {
                // The business window, never the APERAK clock: measured against
                // when the process closed, or against now while it is open.
                let measured_at = if p.state.is_terminal() {
                    p.last_event_at
                } else {
                    now
                };
                p.deadline_at.is_some_and(|d| d < measured_at)
            })
            .count() as u64;

        Ok(KpiReport {
            pid,
            period_from: from,
            period_to: to,
            total_initiated: total,
            total_completed: count(ProcessState::Completed),
            total_rejected: count(ProcessState::Rejected),
            total_failed: count(ProcessState::Failed),
            total_cancelled: count(ProcessState::Cancelled),
            total_antwortfrist_abgelaufen: count(ProcessState::AntwortfristAbgelaufen),
            total_frist_breached: breached,
            total_with_frist: with_frist,
            frist_compliance_rate: (with_frist > 0)
                .then(|| 1.0 - (breached as f64 / with_frist as f64)),
            avg_cycle_time_hours: None,
            p95_cycle_time_hours: None,
            eingriff: {
                use mako_engine::envelope::Eingriffsklasse as K;
                let ended = |k: K| -> u64 {
                    guard
                        .values()
                        .filter(|p| {
                            p.pid == pid
                                && p.state.is_terminal()
                                && p.last_event_at.date() >= from
                                && p.last_event_at.date() <= to
                                && p.eingriff == Some(k)
                        })
                        .count() as u64
                };
                crate::obs::domain::EingriffReport::from_counts(
                    ended(K::System),
                    ended(K::Freigabe),
                    ended(K::FreigabeGeaendert),
                    ended(K::Person),
                )
            },
        })
    }

    async fn overdue_processes(
        &self,
        now: time::OffsetDateTime,
        _tenant: &str,
    ) -> Result<Vec<ProcessProjection>, ObsError> {
        let guard = self.projections.lock().unwrap();
        Ok(guard
            .values()
            .filter(|p| {
                !p.state.is_terminal()
                    && p.deadline_risk == DeadlineRisk::Red
                    && p.deadline_at.is_some_and(|d| d < now)
            })
            .cloned()
            .collect())
    }

    async fn open_processes(
        &self,
        _tenant: &str,
        pids: &[u32],
        malos: &[String],
        after: Option<&crate::obs::repository::OpenCursor>,
        limit: i64,
    ) -> Result<Vec<ProcessProjection>, ObsError> {
        let key =
            |frist: Option<time::OffsetDateTime>, id: uuid::Uuid| (frist.is_none(), frist, id);
        let guard = self.projections.lock().unwrap();
        let mut open: Vec<ProcessProjection> = guard
            .values()
            .filter(|p| !p.state.is_terminal())
            .filter(|p| pids.is_empty() || pids.contains(&p.pid))
            .filter(|p| malos.is_empty() || p.malo_id.as_ref().is_some_and(|m| malos.contains(m)))
            .filter(|p| {
                after.is_none_or(|c| key(p.deadline_at, p.process_id) > key(c.frist, c.process_id))
            })
            .cloned()
            .collect();
        open.sort_by_key(|p| key(p.deadline_at, p.process_id));
        open.truncate(usize::try_from(limit).unwrap_or(0));
        Ok(open)
    }

    async fn count_open_processes(
        &self,
        _tenant: &str,
        pids: &[u32],
        malos: &[String],
        von: time::OffsetDateTime,
        bis: time::OffsetDateTime,
    ) -> Result<crate::obs::repository::OpenCount, ObsError> {
        let guard = self.projections.lock().unwrap();
        let open: Vec<&ProcessProjection> = guard
            .values()
            .filter(|p| !p.state.is_terminal())
            .filter(|p| pids.is_empty() || pids.contains(&p.pid))
            .filter(|p| malos.is_empty() || p.malo_id.as_ref().is_some_and(|m| malos.contains(m)))
            .collect();
        let due: Vec<time::OffsetDateTime> = open
            .iter()
            .filter_map(|p| p.deadline_at)
            .filter(|d| *d >= von && *d < bis)
            .collect();
        Ok(crate::obs::repository::OpenCount {
            offen: i64::try_from(open.len()).unwrap_or(i64::MAX),
            faellig: i64::try_from(due.len()).unwrap_or(i64::MAX),
            frueheste: due.into_iter().min(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs::domain::{DeadlineRisk, ProcessState};
    use time::OffsetDateTime;

    #[tokio::test]
    async fn upsert_and_get() {
        let repo = InMemoryProcessProjectionRepository::new();
        let process_id = Uuid::new_v4();
        let proj = ProcessProjection {
            process_id,
            pid: 55001,
            family: "gpke".into(),
            workflow_name: "gpke-lf-anmeldung".into(),
            state: ProcessState::Initiated,
            malo_id: Some("DE00001".into()),
            partner_mp_id: Some("9900000000001".into()),
            mdm_role: Some("LF".into()),
            answer_context: crate::obs::domain::AnswerContext::Unresolved,
            market_reference: None,
            eingriff: None,
            deadline_at: None,
            deadline_source: None,
            deadline_risk: DeadlineRisk::Unknown,
            started_at: OffsetDateTime::now_utc(),
            last_event_at: OffsetDateTime::now_utc(),
            erc_code: None,
            answered_at: None,
            antwort_code: None,
            antwort_codeliste: None,
            initiator_is_affiliate: false,
            tenant: "9900357000004".into(),
        };
        repo.upsert(&proj).await.unwrap();
        let found = repo.get(process_id, "9900357000004").await.unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().pid, 55001);

        // The id alone is not entitlement: a process ID is a UUID any caller
        // can hold, so the tenant is a predicate on the read.
        assert!(
            repo.get(process_id, "9900000000001")
                .await
                .unwrap()
                .is_none(),
            "a projection is readable only by the tenant that owns it"
        );
    }

    #[tokio::test]
    async fn query_by_state() {
        let repo = InMemoryProcessProjectionRepository::new();
        for _ in 0..3 {
            let proj = ProcessProjection {
                process_id: Uuid::new_v4(),
                pid: 55001,
                family: "gpke".into(),
                workflow_name: "gpke-lf-anmeldung".into(),
                state: ProcessState::Completed,
                malo_id: None,
                partner_mp_id: None,
                answer_context: crate::obs::domain::AnswerContext::Unresolved,
                market_reference: None,
                eingriff: None,
                mdm_role: None,
                deadline_at: None,
                deadline_source: None,
                deadline_risk: DeadlineRisk::Unknown,
                started_at: OffsetDateTime::now_utc(),
                last_event_at: OffsetDateTime::now_utc(),
                erc_code: None,
                answered_at: None,
                antwort_code: None,
                antwort_codeliste: None,
                initiator_is_affiliate: false,
                tenant: "9900357000004".into(),
            };
            repo.upsert(&proj).await.unwrap();
        }
        let results = repo
            .query(&ObsQuery {
                state: Some(ProcessState::Completed),
                limit: 100,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(results.len(), 3);
    }
}
