//! Closeout T4-B4: an algod account response that does not carry `min-balance`
//! must NOT read as "nothing locked". Every Algorand account locks at least
//! 0.1 ALGO (live algod reports amount 0 / min-balance 100000 even for an
//! address that has never existed). Reading a missing field as 0 made a
//! heartbeat notice for such an account ask for the bare 0.001 ALGO fee, an
//! amount the chain refuses to leave in a new account (below minimum balance).

use super::*;

const ADDR: &str = "SYNTHNODEWALLETADDRESS";

/// What the live algod endpoint returns for an address that has never existed
/// (measured read-only on 2026-12-05): total amount 0, locked minimum 100000.
const LIVE_UNFUNDED: &str = r#"{"address":"X","amount":0,"min-balance":100000,"round":1}"#;

/// The same account from an endpoint that omits the optional field.
const NO_MIN_BALANCE_FIELD: &str = r#"{"address":"X","amount":0,"round":1}"#;

#[test]
fn a_missing_min_balance_field_reads_as_the_protocol_floor_not_zero() {
    assert_eq!(
        parse_account_balance(NO_MIN_BALANCE_FIELD),
        Some((0, ALGORAND_ACCOUNT_MIN_BALANCE_MICROALGOS)),
    );
    assert_eq!(ALGORAND_ACCOUNT_MIN_BALANCE_MICROALGOS, 100_000);
}

#[test]
fn a_reported_min_balance_is_never_overridden_by_the_floor() {
    let body = r#"{"address":"X","amount":900000,"min-balance":300000,"round":1}"#;
    assert_eq!(parse_account_balance(body), Some((900_000, 300_000)));
    assert_eq!(parse_account_balance(LIVE_UNFUNDED), Some((0, 100_000)));
}

#[test]
fn an_unfunded_account_is_asked_for_its_minimum_balance_plus_the_fee_either_way() {
    for body in [LIVE_UNFUNDED, NO_MIN_BALANCE_FIELD] {
        let (amount, min_balance) = parse_account_balance(body).unwrap();
        let notice = heartbeat_shortfall_message(amount, min_balance, ADDR)
            .expect("an unfunded wallet cannot pay a heartbeat");
        assert!(
            notice.contains(&format!("send 0.101000 ALGO to {ADDR}")),
            "{body}: {notice}"
        );
        let suffix = rule_park_heartbeat_suffix(amount, min_balance, ADDR).unwrap();
        assert!(
            suffix.contains(&format!("send 0.101000 ALGO to {ADDR}")),
            "{body}: {suffix}"
        );
    }
}
