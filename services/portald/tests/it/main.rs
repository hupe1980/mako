//! Integration tests of `portald`, linked as one test binary: one module per
//! file in this directory. A crate links its dependency graph once per test
//! binary, so a file per binary multiplies link time and disk by the file count.

mod authorization_guard;
mod demo_config;
mod nachrechnen_page;
mod openapi_coverage;
mod own_supply;
mod upstream_failure;
