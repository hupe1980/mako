//! Replay committed commands against their historical prefix, independent of today's inputs.

use super::ScenarioStore;
use mako_engine::{
    envelope::EventEnvelope,
    error::EngineError,
    faulty::{Faulty, Operation},
    ids::TenantId,
    process::{Process as EngineProcess, RunOptions, RunOutcome},
    version::WorkflowId,
    workflow::{EventPayload, Workflow, WorkflowOutput},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{cell::RefCell, path::PathBuf};

pub const RECEIVED_AT: time::OffsetDateTime = time::macros::datetime!(2026-04-15 10:00 UTC);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    workflow_id: WorkflowId,
    participant: usize,
    command: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal: Option<String>,
    events: Vec<EventEnvelope>,
    outbox: Value,
    deadlines: Value,
    state: Value,
}

struct History {
    path: PathBuf,
    steps: Vec<Step>,
    cursor: usize,
    participants: usize,
    write: bool,
}

tokio::task_local! {
    static HISTORY: RefCell<History>;
}

pub async fn scenario(name: &str, memory: bool, test: impl Future<Output = ()>) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/histories")
        .join(format!("{name}.json"));
    let write = memory && std::env::var("MAKO_RECORD_HISTORY").as_deref() == Ok(name);
    let steps = if write {
        vec![]
    } else {
        let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        serde_json::from_slice(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    };
    let history = RefCell::new(History {
        path,
        steps,
        cursor: 0,
        participants: 0,
        write,
    });
    HISTORY
        .scope(history, async {
            test.await;
            HISTORY.with(|cell| {
                let history = cell.borrow();
                assert_eq!(
                    history.cursor,
                    history.steps.len(),
                    "{}: unconsumed steps",
                    history.path.display()
                );
                if history.write {
                    let mut bytes = serde_json::to_vec_pretty(&history.steps).unwrap();
                    bytes.push(b'\n');
                    use std::io::Write as _;
                    let mut file =
                        tempfile::NamedTempFile::new_in(history.path.parent().unwrap()).unwrap();
                    file.write_all(&bytes).unwrap();
                    file.persist(&history.path).unwrap();
                }
            });
        })
        .await;
}

/// Each participant has its own stream, even when two share a workflow.
pub struct Process<W: Workflow, S: ScenarioStore> {
    inner: EngineProcess<W, S>,
    store: S,
    participant: usize,
}

impl<W: Workflow, S: ScenarioStore> Process<W, S>
where
    W::Command: Serialize + DeserializeOwned,
    W::State: Serialize,
{
    pub fn new(store: S, tenant: TenantId, workflow: WorkflowId) -> Self {
        let participant = HISTORY.with(|cell| {
            let mut h = cell.borrow_mut();
            h.participants += 1;
            h.participants
        });
        Self {
            inner: EngineProcess::new(store.clone(), tenant, workflow),
            store,
            participant,
        }
    }

    #[must_use = "check the folded state"]
    pub async fn state(&self) -> Result<W::State, EngineError> {
        self.inner.state().await
    }

    #[must_use = "check the outcome of the command"]
    pub async fn run(
        &self,
        command: W::Command,
        opts: RunOptions<'_>,
    ) -> Result<RunOutcome, EngineError> {
        // Each live prefix is the starting point for the next failed write.
        // Retry only after reading both sides back from the actual store.
        let stream = self.inner.stream_id();
        let mut events = self.store.load(stream).await?;
        let mut messages = self.store.messages().await;
        let probe = EngineProcess::<W, _>::from_identity(
            Faulty::new(
                self.store.clone(),
                Operation::Append,
                std::num::NonZeroUsize::MIN,
            ),
            self.inner.identity(),
        );
        let failure = probe.run(command.clone(), RunOptions::system()).await;
        assert_eq!(json!(self.store.load(stream).await?), json!(events));
        assert_eq!(json!(self.store.messages().await), json!(messages));
        let result = self.inner.run(command.clone(), opts).await;
        let empty = RunOutcome::default();
        let outcome = result.as_ref().unwrap_or(&empty);
        if !outcome.events.is_empty() {
            assert!(
                matches!(failure, Err(EngineError::Store { .. })),
                "append injection missed"
            );
        }
        events.extend_from_slice(&outcome.events);
        messages.extend_from_slice(&outcome.outbox);
        let mut stored = self.store.messages().await;
        messages.sort_by_key(|m| m.message_id);
        stored.sort_by_key(|m| m.message_id);
        assert_eq!(json!(self.store.load(stream).await?), json!(events));
        assert_eq!(json!(stored), json!(messages), "partial outbox write");
        for msg in &outcome.outbox {
            assert!(
                outcome
                    .events
                    .iter()
                    .any(|e| e.event_id == msg.causation_event_id)
            );
        }
        let state = self.state().await?;
        HISTORY.with(|cell| {
            let mut h = cell.borrow_mut();
            let at = h.cursor;
            let context = format!("{} step {}", h.path.display(), at + 1);
            let mut prior = W::State::default();
            let mut sequence = 0;
            let mut stream = None;
            for step in h.steps[..at]
                .iter()
                .filter(|s| s.participant == self.participant)
            {
                for event in &step.events {
                    stream = Some(event.stream_id.clone());
                    sequence += 1;
                    prior = W::apply(prior, &decode::<W>(event, &context));
                }
            }
            if h.write {
                let (output, refusal) = decide::<W>(&prior, command.clone());
                h.steps.push(Step {
                    workflow_id: self.inner.workflow_id().clone(),
                    participant: self.participant,
                    command: json!(command),
                    refusal,
                    events: outcome.events.clone(),
                    outbox: json!(output.outbox),
                    deadlines: json!(output.deadlines),
                    state: json!(state),
                });
            }
            let step = h
                .steps
                .get(at)
                .unwrap_or_else(|| panic!("{context}: missing command"));
            assert_eq!(&step.workflow_id, self.inner.workflow_id(), "{context}");
            assert_eq!(step.participant, self.participant, "{context}");
            let saved = serde_json::from_value::<W::Command>(step.command.clone())
                .unwrap_or_else(|e| panic!("{context}: {e}"));
            // The live renderer assigns fresh wire references and timestamps.
            // Re-handle the exact historical input, keeping the scenario's command order pinned.
            assert_eq!(
                std::mem::discriminant(&command),
                std::mem::discriminant(&saved),
                "{context}: command variant"
            );
            let (output, refusal) = decide::<W>(&prior, saved);
            assert_eq!(refusal, step.refusal, "{context}: refusal");
            assert_eq!(result.is_err(), refusal.is_some(), "{context}: execution");
            assert_eq!(
                outcome.outbox.len(),
                output.outbox.len(),
                "{context}: committed outbox"
            );
            assert_eq!(
                outcome.events.len(),
                output.events.len(),
                "{context}: committed events"
            );
            assert_eq!(
                serde_json::to_string(&json!(output.outbox)).unwrap(),
                serde_json::to_string(&step.outbox).unwrap(),
                "{context}: outbox"
            );
            assert_eq!(
                json!(output.deadlines),
                step.deadlines,
                "{context}: deadlines"
            );
            assert_eq!(
                output.events.len(),
                step.events.len(),
                "{context}: event count"
            );

            for (event, stored) in output.events.iter().zip(&step.events) {
                sequence += 1;
                assert_eq!(stored.sequence_number, sequence, "{context}: sequence");
                assert_eq!(
                    &stored.workflow_id,
                    self.inner.workflow_id(),
                    "{context}: workflow"
                );
                assert_eq!(
                    stored.tenant_id,
                    self.inner.tenant_id(),
                    "{context}: tenant"
                );
                assert_eq!(
                    stream.get_or_insert_with(|| stored.stream_id.clone()),
                    &stored.stream_id,
                    "{context}: stream"
                );
                let decoded = decode::<W>(stored, &context);
                assert_eq!(event.event_type(), decoded.event_type(), "{context}");
                assert_eq!(json!(event), json!(decoded), "{context}: handle");
                prior = W::apply(prior, &decoded);
            }
            assert_eq!(json!(prior), step.state, "{context}: apply");
            h.cursor += 1;
        });
        result
    }
}

fn decide<W: Workflow>(
    state: &W::State,
    command: W::Command,
) -> (WorkflowOutput<W::Event>, Option<String>) {
    match W::handle(state, command) {
        Ok(output) => (output, None),
        Err(error) => (WorkflowOutput::events(vec![]), Some(error.to_string())),
    }
}

fn decode<W: Workflow>(event: &EventEnvelope, context: &str) -> W::Event {
    W::decode_event(
        &event.event_type,
        event.schema_version,
        event.payload.clone(),
    )
    .unwrap_or_else(|e| panic!("{context} {}: {e}", event.event_type))
}

#[test]
fn histories_match_scenarios_and_registered_drivers() {
    use std::collections::BTreeSet;
    let tests = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut names = BTreeSet::new();
    for line in include_str!("main.rs").lines() {
        let Some(module) = line
            .strip_prefix("mod e2e_")
            .and_then(|s| s.strip_suffix(';'))
        else {
            continue;
        };
        let source = std::fs::read_to_string(tests.join(format!("it/e2e_{module}.rs"))).unwrap();
        for call in source.split("store_scenario!(").skip(1) {
            let name = call.split([',', ')']).next().unwrap().trim();
            assert!(names.insert(name.to_owned()), "duplicate history {name}");
        }
    }
    let mut recorded = BTreeSet::new();
    let mut covered = BTreeSet::new();
    for file in std::fs::read_dir(tests.join("histories")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let steps: Vec<Step> = serde_json::from_slice(&std::fs::read(&path).unwrap())
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(!steps.is_empty(), "{}: empty history", path.display());
        recorded.insert(path.file_stem().unwrap().to_str().unwrap().to_owned());
        for step in steps {
            if !step.events.is_empty() || step.refusal.is_some() {
                covered.insert(step.workflow_id.name.into_string());
            }
        }
    }
    assert_eq!(names, recorded, "every scenario needs exactly one history");
    let drivers: BTreeSet<_> = makod::startup::production_modules()
        .into_iter()
        .flat_map(|module| module.drivers())
        .map(|driver| driver.name().to_owned())
        .collect();
    assert_eq!(
        drivers, covered,
        "each registered driver needs a replayed decision"
    );
}

/// Replay the fixture's typed commands through a fresh process on each store.
pub async fn exercise<W: Workflow, S: ScenarioStore>(name: &str)
where
    W::Command: Serialize + DeserializeOwned,
    W::State: Serialize,
{
    #[derive(Deserialize)]
    struct Input<C> {
        command: C,
    }
    let inputs = HISTORY.with(|cell| {
        let path = &cell.borrow().path;
        let bytes = std::fs::read(path).unwrap();
        serde_json::from_slice::<Vec<Input<W::Command>>>(&bytes)
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    });
    assert!(!inputs.is_empty());
    let process = Process::<W, S>::new(
        S::fresh().await,
        TenantId::from_tenant("stadtwerke-test"),
        WorkflowId::new(name, "FV2026-04-01"),
    );
    for input in inputs {
        let result = process.run(input.command, RunOptions::system()).await;
        // An incomplete NB order has no sendable column and must leave the store empty.
        if name == mako_gpke::konfiguration::WORKFLOW_NAME {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("Zählzeitdefinition")
            );
        } else {
            assert!(!result.unwrap().events.is_empty(), "{name}: no transition");
        }
    }
}
