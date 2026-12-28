//! Isolated integration test: a request to a sandboxed plugin must not define
//! the sandbox's host functions again.
//!
//! The host functions are the same for every request, so the host defines them
//! once, at load. Defining them takes at least one allocation per function, and
//! nothing a caller can read tells the two apart, so this test counts
//! allocations.
//!
//! Its own test binary because `allocation-counter` installs a counting
//! `#[global_allocator]`, which is process-wide.

#![cfg(feature = "plugin-sandbox")]

use autumn_web::plugin_sandbox::{
    CapabilityGrants, CapabilityQuotas, DeclaredRoute, ResourceLimits, SandboxCapability,
    SandboxFailure, SandboxHost, SandboxManifest, SandboxRequest,
};

/// The smallest guest that loads. It reads nothing and never answers, so the
/// count holds the host's own work and nothing the guest asked for.
const SILENT: &str = r#"(module (memory (export "memory") 1) (func (export "_start")))"#;

/// Above what one request needs, and below that plus the host functions.
const MAX_ALLOCATIONS: u64 = 100;

#[test]
fn a_request_does_not_define_the_host_functions_again() {
    let wasm = wat::parse_str(SILENT).expect("the fixture is valid WAT");
    let manifest = SandboxManifest {
        name: "autumn-plugin-hello".to_owned(),
        version: "0.1.0".to_owned(),
        wire_version: 1,
        prefix: "/hello".to_owned(),
        capabilities: vec![SandboxCapability::HttpRequest],
        sha256: "0".repeat(64),
        routes: vec![DeclaredRoute {
            method: "GET".to_owned(),
            path: "/hello/greet".to_owned(),
        }],
        limits: ResourceLimits::default(),
        grants: CapabilityGrants::default(),
        quotas: CapabilityQuotas::default(),
    };
    let host = SandboxHost::from_module(manifest, &wasm).expect("loads");
    let request = SandboxRequest {
        method: "GET".to_owned(),
        route: "/hello/greet".to_owned(),
        path: "/hello/greet".to_owned(),
        query: String::new(),
        path_params: vec![],
        headers: vec![("accept".to_owned(), "text/plain".to_owned())],
        body: vec![],
    };

    // The first run sets up what every later run reuses.
    drop(host.run(&request));

    let run = allocation_counter::measure(|| {
        let outcome = host.run(&request);
        assert_eq!(outcome.result, Err(SandboxFailure::NoAnswer));
    });

    assert!(
        run.count_total <= MAX_ALLOCATIONS,
        "one request made {} allocations, over {MAX_ALLOCATIONS}",
        run.count_total,
    );
}
