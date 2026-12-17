//! Integration tests of `agentd`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod deadline_triage;
mod demo_config;
mod desk_answer;
mod disclosure;
mod durability;
mod einrichtung;
mod erasure;
mod evals;
mod evidence;
mod ingest;
mod openapi_coverage;
mod oversight;
mod plane_golden_run;
mod procedure_contract;
mod pruefvermerk;
mod regulatory;
mod router_builds;
mod schritte;
mod specialist_smoke;
mod vorschlag;
