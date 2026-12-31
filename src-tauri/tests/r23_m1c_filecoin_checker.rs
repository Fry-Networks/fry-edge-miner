//! M1c RED->GREEN regression tests for `filecoin_checker`:
//! - Multi-instance deploy dir, compose project, container name, and volume namespacing
//! - Graceful non-crashing handling of retired Checker/Filecoin Station upstream DNS NXDOMAIN
//!   and expired-domain errors (`station-wallet-screening.fly.dev`, `filstation.app`,
//!   `api.filspark.com`, `checker.network`).

use fem_core::integrations::filecoin_checker::{
    classify_checker_logs, compose_project_name_for, container_name_for, is_retired_upstream_error,
    render_compose_for, resolve_local_deploy_dir_for, UPSTREAM_RETIRED_DOMAINS,
};
use fem_core::integrations::HealthStatus;
use std::path::PathBuf;

#[test]
fn multi_instance_compose_project_and_container_names_are_distinct() {
    assert_eq!(compose_project_name_for(None), "filecoin_checker");
    assert_eq!(container_name_for(None), "filecoin_checker_node");

    let p1 = compose_project_name_for(Some("inst-1"));
    let p2 = compose_project_name_for(Some("inst-2"));
    assert_ne!(p1, p2);
    assert_ne!(p1, "filecoin_checker");
    assert!(p1.contains("inst-1"));
    assert!(p2.contains("inst-2"));

    let c1 = container_name_for(Some("inst-1"));
    let c2 = container_name_for(Some("inst-2"));
    assert_ne!(c1, c2);
    assert_ne!(c1, "filecoin_checker_node");
    assert!(c1.contains("inst-1"));
    assert!(c2.contains("inst-2"));
}

#[test]
fn multi_instance_rendered_compose_has_zero_collisions_and_bounded_restart() {
    let single = render_compose_for(None);
    assert!(single.contains("container_name: filecoin_checker_node"));
    assert!(single.contains("com.docker.compose.project: filecoin_checker"));
    assert!(
        single.contains("restart: on-failure:3"),
        "retired upstream compose must use bounded restart policy instead of infinite crash-loop"
    );

    let y1 = render_compose_for(Some("inst-1"));
    let y2 = render_compose_for(Some("inst-2"));
    assert_ne!(y1, y2);
    assert!(y1.contains(&format!(
        "container_name: {}",
        container_name_for(Some("inst-1"))
    )));
    assert!(y2.contains(&format!(
        "container_name: {}",
        container_name_for(Some("inst-2"))
    )));
    assert!(y1.contains(&format!(
        "com.docker.compose.project: {}",
        compose_project_name_for(Some("inst-1"))
    )));
    assert!(y2.contains(&format!(
        "com.docker.compose.project: {}",
        compose_project_name_for(Some("inst-2"))
    )));
    assert!(y1.contains("checker_local_inst-1:"));
    assert!(y2.contains("checker_local_inst-2:"));
    assert!(!y1.contains("checker_local:"));
    assert!(!y2.contains("checker_local:"));
}

#[test]
fn multi_instance_deploy_dir_uses_partners_base_dir() {
    let d_multi = resolve_local_deploy_dir_for(None, true)
        .expect("multi-instance deploy dir must not require OS data_local_dir");
    assert!(d_multi.ends_with("filecoin_checker"));

    let custom_local = PathBuf::from("/tmp/fem-test-local-data");
    let d_single = resolve_local_deploy_dir_for(Some(custom_local), false)
        .expect("single-instance deploy dir should resolve");
    assert!(d_single.ends_with("filecoin_checker"));
}

#[test]
fn retired_domains_and_nxdomain_logs_classify_gracefully_without_crashing() {
    for domain in [
        "checker.network",
        "filstation.app",
        "api.filspark.com",
        "station-wallet-screening.fly.dev",
    ] {
        assert!(
            UPSTREAM_RETIRED_DOMAINS.contains(&domain),
            "missing retired domain {domain}"
        );
    }

    let cases = [
        "Failed to validate FIL_WALLET_ADDRESS: getaddrinfo ENOTFOUND station-wallet-screening.fly.dev",
        "Error: getaddrinfo ENOTFOUND api.filspark.com",
        "fetch failed: NXDOMAIN filstation.app",
        "Domain registration has expired. checker.network",
    ];
    for sample in cases {
        assert!(
            is_retired_upstream_error(sample),
            "expected retired upstream classification for: {sample}"
        );
        match classify_checker_logs(sample) {
            HealthStatus::Unhealthy(msg) => {
                let lower = msg.to_lowercase();
                assert!(
                    lower.contains("retired")
                        || lower.contains("decommissioned")
                        || lower.contains("nxdomain"),
                    "message must explain retired/NXDOMAIN upstream cleanly: {msg}"
                );
            }
            other => panic!("expected HealthStatus::Unhealthy for '{sample}', got {other:?}"),
        }
    }

    assert_eq!(
        classify_checker_logs("activity:info jobs-completed=4"),
        HealthStatus::Healthy
    );
    assert_eq!(
        classify_checker_logs("booting checker worker..."),
        HealthStatus::Starting
    );
    assert!(matches!(
        classify_checker_logs("FATAL panic in worker loop"),
        HealthStatus::Unhealthy(_)
    ));
}
