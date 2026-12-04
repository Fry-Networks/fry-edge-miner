//! Discord Bug #7 (Jesco39967): automatic Nodely algod fallback when default
//! `mainnet-api.algonode.cloud` fails DNS/connect or returns HTTP 503.

use super::fryvpn_c4_support::*;
use super::*;
use std::net::TcpListener;

#[test]
fn fryvpn_configures_nodely_mainnet_fallback_alongside_algonode() {
    let urls = algod_candidate_urls(ALGOD_SERVER, "443", Some(ALGOD_FALLBACK_SERVER));
    assert_eq!(urls.len(), 2);
    assert_eq!(urls[0].1, "https://mainnet-api.algonode.cloud:443");
    assert_eq!(urls[1].1, "https://mainnet-api.4160.nodely.dev:443");

    // Explicit custom LocalNet without fallback stays single-endpoint.
    let custom = algod_candidate_urls("http://127.0.0.1:4001", "443", None);
    assert_eq!(custom.len(), 1);
    assert_eq!(custom[0].1, "http://127.0.0.1:4001");
}

#[test]
fn balance_and_registration_fall_back_when_primary_algod_is_unreachable() {
    run_scenario(module_path!(), "primary_unreachable_fallback_succeeds");
}

#[test]
fn balance_falls_back_when_primary_algod_returns_503_html() {
    run_scenario(module_path!(), "primary_503_fallback_succeeds");
}

#[test]
#[ignore = "scenario entry point: the tests above run it in a child process"]
fn child() {
    let Ok(scenario) = std::env::var(SCENARIO_VAR) else {
        return;
    };
    match scenario.as_str() {
        "primary_unreachable_fallback_succeeds" => primary_unreachable_fallback_succeeds(),
        "primary_503_fallback_succeeds" => primary_503_fallback_succeeds(),
        other => panic!("unknown scenario {other}"),
    }
    println!("{DONE} {scenario}");
}

fn closed_loopback_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

fn primary_unreachable_fallback_succeeds() {
    let s = Scene::new(
        World::new(500_000, RegistryBox::Present),
        Endpoint::PortInline,
        None,
    );
    let fallback_url = s.algod.url();
    let dead_primary = closed_loopback_url();
    std::env::set_var("FRYNODE_ALGOD_SERVER", &dead_primary);
    std::env::set_var("FRYNODE_ALGOD_FALLBACK_SERVER", &fallback_url);

    let bal = s.block_on(FryVpnIntegration::read_wallet_balance(ADDR));
    assert_eq!(
        bal,
        Ok((500_000, MIN_BALANCE)),
        "when primary algod fails connect/DNS, balance lookup must succeed via fallback"
    );
    assert_eq!(
        FryVpnIntegration::algod_server_for_frynode(),
        fallback_url,
        "after fallback succeeds, frynode must be steered to the working fallback server"
    );

    let reg = s.block_on(FryVpnIntegration::read_registration(
        ADDR,
        ALGOD_READ_BUDGET,
    ));
    assert_eq!(
        reg,
        Registration::Registered,
        "registry box lookup must also succeed via fallback when primary is unreachable"
    );
    assert!(s.reads(&account_path()) >= 1);
    assert!(s.reads(&box_path()) >= 1);
}

fn primary_503_fallback_succeeds() {
    let s = Scene::new(
        World::new(750_000, RegistryBox::Absent),
        Endpoint::PortInline,
        None,
    );
    let fallback_url = s.algod.url();
    let broken_primary = Decoy::serve("127.0.0.1:0", |_| {
        Reply::Http(
            503,
            "text/html",
            "<html><body>503 Service Unavailable</body></html>".to_string(),
        )
    })
    .expect("broken primary decoy");

    std::env::set_var("FRYNODE_ALGOD_SERVER", broken_primary.url());
    std::env::set_var("FRYNODE_ALGOD_FALLBACK_SERVER", &fallback_url);

    let bal = s.block_on(FryVpnIntegration::read_wallet_balance(ADDR));
    assert_eq!(
        bal,
        Ok((750_000, MIN_BALANCE)),
        "when primary algod answers HTTP 503 HTML, balance lookup must fall back cleanly"
    );
    assert_eq!(broken_primary.requests_to(&account_path()).len(), 1);
    assert_eq!(s.reads(&account_path()), 1);
}
