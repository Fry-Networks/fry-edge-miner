//! R23 RED->GREEN integration & unit tests for native FEM multi-instance support:
//! - Single-instance 100% backwards compatibility (paths, keychain service, container names, ports, JSON)
//! - Instance ID validation & CLI/env precedence (`--instance` > `FEM_INSTANCE_ID`)
//! - Isolated per-instance directories (`instances/<id>/{config,data,logs,run,home}`) & advisory lock
//! - Isolated OS keychain namespace (`com.frynetworks.fem.<id>`)
//! - Deterministic unique synthetic hardware/device identity + LAA unicast MAC (`02:...`)
//! - Non-overlapping deterministic port allocations & partner sidecar isolation parity (all 10 partners)
//! - Source-IP bound `ApiClient` + mock `ZEUS00` `hardware_exe_api` (`POST /installations`, `POST /leases`, `GET /installations/ip/{ip}/status`)
//! - Simultaneous 2-instance `fem-daemon` HTTP `/health` & `/api/instance` verification

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use fem_core::api::client::ApiClient;
use fem_core::api::types::{InstallationHeartbeat, LeaseAction, MultiInstanceHeartbeat};
use fem_core::instance::{
    container_name_for, effective_hostname_for, generate_laa_mac, keychain_service_name,
    parse_instance_id_from_args_and_env, sidecar_env_for, validate_instance_id,
    validate_unicast_mac, wg_interface_for, InstanceLock, InstanceNetwork, InstancePaths,
    InstancePorts, InstanceRuntime, SyntheticIdentity, DEFAULT_KEYCHAIN_SERVICE,
};

#[cfg(feature = "daemon")]
use fem_core::daemon::{
    build_router, init_daemon_app_with_instance, shutdown_daemon, DaemonConfig,
    DaemonInstanceOptions,
};

#[test]
fn r23_single_instance_backwards_compatibility_is_preserved() {
    assert_eq!(
        parse_instance_id_from_args_and_env(&[], None).unwrap(),
        None,
        "unset CLI and env must stay in single-instance mode"
    );
    assert_eq!(
        parse_instance_id_from_args_and_env(&["--bind".into(), "127.0.0.1:9191".into()], Some(""))
            .unwrap(),
        None
    );

    assert_eq!(keychain_service_name(None), DEFAULT_KEYCHAIN_SERVICE);
    assert_eq!(keychain_service_name(None), "com.frynetworks.fem");
    assert_eq!(container_name_for("fem-pawns", None), "fem-pawns");
    assert_eq!(container_name_for("diiisco-node", None), "diiisco-node");
    assert_eq!(
        container_name_for("sentinel_dvpnx_node", None),
        "sentinel_dvpnx_node"
    );
    assert_eq!(wg_interface_for(None), "wg0");

    let ports = InstancePorts::for_instance(None);
    assert_eq!(ports.daemon_http_port, 9191);
    assert_eq!(ports.frynode_api_port, 8088);
    assert_eq!(ports.frynode_wg_port, 51820);
    assert_eq!(ports.diiisco_port, 8181);
    assert_eq!(ports.storj_dashboard_port, 14002);
    assert_eq!(ports.sentinel_api_port, 37729);
    assert_eq!(ports.sentinel_wg_port, 51820);

    // Single-instance MultiInstanceHeartbeat JSON must NOT emit multi-instance fields.
    let base_hb = InstallationHeartbeat {
        miner_key: "FEM-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_string(),
        install_id: "00112233445566778899aabbccddeeff".to_string(),
        miner_code: Some("FEM".to_string()),
        software_version_installed: Some("0.4.48".to_string()),
        poc_version_installed: Some("1.0.0".to_string()),
        hostname: Some("legacy-host".to_string()),
        os: Some("linux".to_string()),
        is_installed: Some(true),
        device_name: None,
    };
    let hb = MultiInstanceHeartbeat::from_heartbeat(&base_hb, None);
    let v = serde_json::to_value(&hb).unwrap();
    let obj = v.as_object().unwrap();
    for field in [
        "instance_id",
        "machine_id",
        "hardware_uuid",
        "mac_address",
        "serial_number",
        "telemetry_id",
        "bind_ip",
    ] {
        assert!(
            !obj.contains_key(field),
            "single-instance heartbeat must not serialize optional field {field}"
        );
    }
}

#[test]
fn r23_instance_id_validation_and_cli_env_precedence() {
    for good in ["inst-1", "node_02", "a", "rig01-alpha", "prod_99"] {
        assert_eq!(validate_instance_id(good), Ok(good.to_string()));
    }
    for bad in [
        "",
        "   ",
        "../escape",
        "a/b",
        "a\\b",
        "has space",
        "-leading-dash",
        "_leading_underscore",
        "UPPER",
        "default",
        "shared",
        "global",
        "this-instance-id-is-way-too-long-over-thirty-two-chars",
    ] {
        assert!(
            validate_instance_id(bad).is_err(),
            "invalid instance id {bad:?} must be rejected"
        );
    }

    // CLI overrides env var.
    let cli = vec!["--instance".to_string(), "node-2".to_string()];
    assert_eq!(
        parse_instance_id_from_args_and_env(&cli, Some("node-1")).unwrap(),
        Some("node-2".to_string())
    );
    let cli_eq = vec!["--instance=node-3".to_string()];
    assert_eq!(
        parse_instance_id_from_args_and_env(&cli_eq, Some("node-1")).unwrap(),
        Some("node-3".to_string())
    );
    assert_eq!(
        parse_instance_id_from_args_and_env(&[], Some("node-1")).unwrap(),
        Some("node-1".to_string())
    );
}

#[test]
fn r23_isolated_paths_keychain_and_synthetic_identity_have_zero_collisions() {
    let tmp = tempfile::tempdir().unwrap();
    let p1 = InstancePaths::for_instance(tmp.path(), "inst-1");
    let p2 = InstancePaths::for_instance(tmp.path(), "inst-2");

    assert_ne!(p1.root_dir, p2.root_dir);
    assert_ne!(p1.config_dir, p2.config_dir);
    assert_ne!(p1.data_dir, p2.data_dir);
    assert_ne!(p1.log_dir, p2.log_dir);
    assert_ne!(p1.run_dir, p2.run_dir);
    assert_ne!(p1.home_dir, p2.home_dir);
    assert!(p1.root_dir.ends_with(Path::new("instances").join("inst-1")));
    assert!(p2.root_dir.ends_with(Path::new("instances").join("inst-2")));

    assert_eq!(
        keychain_service_name(Some("inst-1")),
        "com.frynetworks.fem.inst-1"
    );
    assert_eq!(
        keychain_service_name(Some("inst-2")),
        "com.frynetworks.fem.inst-2"
    );
    assert_ne!(
        keychain_service_name(Some("inst-1")),
        keychain_service_name(Some("inst-2"))
    );

    // Load or create persisted identities for inst-1 and inst-2.
    let id1 = SyntheticIdentity::load_or_create(&p1.config_dir, "inst-1", None, None, None)
        .expect("inst-1 identity");
    let id2 = SyntheticIdentity::load_or_create(&p2.config_dir, "inst-2", None, None, None)
        .expect("inst-2 identity");

    // Zero collisions across every hardware/device identifier.
    assert_ne!(id1.machine_id, id2.machine_id);
    assert_ne!(id1.hardware_uuid, id2.hardware_uuid);
    assert_ne!(id1.hostname, id2.hostname);
    assert_ne!(id1.serial_number, id2.serial_number);
    assert_ne!(id1.telemetry_id, id2.telemetry_id);
    assert_ne!(id1.mac_address, id2.mac_address);
    assert_ne!(id1.keychain_service, id2.keychain_service);

    // Format invariants: 32-hex machine_id, UUID v4, LAA unicast MAC `02:...`
    assert_eq!(id1.machine_id.len(), 32);
    assert!(id1.machine_id.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(id1.hardware_uuid.len(), 36);
    assert!(id1.mac_address.starts_with("02:"));
    assert!(id2.mac_address.starts_with("02:"));
    assert!(validate_unicast_mac(&id1.mac_address).is_ok());
    assert!(validate_unicast_mac(&id2.mac_address).is_ok());

    // Reloading inst-1 returns the EXACT persisted synthetic identity.
    let id1_reload =
        SyntheticIdentity::load_or_create(&p1.config_dir, "inst-1", None, None, None).unwrap();
    assert_eq!(id1, id1_reload);

    // Reject multicast / broadcast / zero MACs.
    assert!(validate_unicast_mac("01:00:5e:00:00:01").is_err());
    assert!(validate_unicast_mac("ff:ff:ff:ff:ff:ff").is_err());
    assert!(validate_unicast_mac("00:00:00:00:00:00").is_err());
    assert!(validate_unicast_mac("not-a-mac").is_err());
    assert_eq!(
        validate_unicast_mac("02-AA-BB-CC-DD-EE").unwrap(),
        "02:aa:bb:cc:dd:ee"
    );

    // Deterministic LAA MAC generator always sets LAA bit and clears multicast bit.
    for seed in [b"seed-a".as_slice(), b"seed-b", b"seed-c", b"seed-d"] {
        let mac = generate_laa_mac(seed);
        assert!(mac.starts_with("02:"), "expected 02: prefix, got {mac}");
        assert!(validate_unicast_mac(&mac).is_ok());
    }
}

#[test]
fn r23_advisory_lock_allows_distinct_instances_and_blocks_duplicate_same_instance() {
    let tmp = tempfile::tempdir().unwrap();
    let p1 = InstancePaths::for_instance(tmp.path(), "inst-1");
    let p2 = InstancePaths::for_instance(tmp.path(), "inst-2");

    let lock1 = InstanceLock::acquire(&p1.run_dir, "inst-1").expect("inst-1 lock");
    let lock2 = InstanceLock::acquire(&p2.run_dir, "inst-2").expect("inst-2 lock must coexist");

    // Second attempt for inst-1 while lock1 is held MUST fail.
    let dup = InstanceLock::acquire(&p1.run_dir, "inst-1");
    assert!(
        dup.is_err(),
        "duplicate launch of the same instance id must be refused"
    );

    drop(lock1);
    // After release, re-acquiring inst-1 succeeds cleanly.
    let _reacquired = InstanceLock::acquire(&p1.run_dir, "inst-1").expect("re-acquire after drop");
    drop(lock2);
}

#[test]
fn r23_ports_and_all_partner_sidecar_namespaces_are_disjoint() {
    let tmp = tempfile::tempdir().unwrap();
    let r1 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-1",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 50, 101))),
            bind_interface: Some("mv-inst1".to_string()),
            external_ip: Some("198.51.100.101".to_string()),
            mac_address: Some("02:46:45:4d:00:01".to_string()),
            docker_network: Some("fem_macvlan".to_string()),
        },
        None,
    )
    .unwrap();

    let r2 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-2",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(192, 168, 50, 102))),
            bind_interface: Some("mv-inst2".to_string()),
            external_ip: Some("198.51.100.102".to_string()),
            mac_address: Some("02:46:45:4d:00:02".to_string()),
            docker_network: Some("fem_macvlan".to_string()),
        },
        None,
    )
    .unwrap();

    // Every allocated port differs between inst-1 and inst-2.
    assert_ne!(r1.ports.daemon_http_port, r2.ports.daemon_http_port);
    assert_ne!(r1.ports.frynode_api_port, r2.ports.frynode_api_port);
    assert_ne!(r1.ports.frynode_wg_port, r2.ports.frynode_wg_port);
    assert_ne!(r1.ports.diiisco_port, r2.ports.diiisco_port);
    assert_ne!(r1.ports.storj_dashboard_port, r2.ports.storj_dashboard_port);
    assert_ne!(r1.ports.sentinel_api_port, r2.ports.sentinel_api_port);
    assert_ne!(r1.ports.sentinel_wg_port, r2.ports.sentinel_wg_port);

    // WG interface names fit Linux IFNAMSIZ (<= 15 chars) and are distinct.
    let wg1 = wg_interface_for(Some(&r1.id));
    let wg2 = wg_interface_for(Some(&r2.id));
    assert!(wg1.len() <= 15 && wg2.len() <= 15);
    assert_ne!(wg1, wg2);

    // Container names are distinct.
    for base in ["fem-pawns", "diiisco-node", "sentinel_dvpnx_node"] {
        assert_ne!(
            container_name_for(base, Some(&r1.id)),
            container_name_for(base, Some(&r2.id))
        );
    }

    // Synthetic hostname overrides host COMPUTERNAME/HOSTNAME.
    assert_eq!(
        effective_hostname_for(Some(&r1)),
        Some(r1.identity.hostname.clone())
    );
    assert_ne!(
        effective_hostname_for(Some(&r1)),
        effective_hostname_for(Some(&r2))
    );

    // Every bundled partner gets isolated HOME/XDG/TITAN/BIND_IP/MAC/KEYCHAIN env vars.
    let partners = [
        "fryvpn",
        "mysterium",
        "storj",
        "titan",
        "iagon",
        "space_acres",
        "aem",
        "diiisco",
        "pawns",
        "sentinel",
    ];
    for partner in partners {
        let e1: std::collections::HashMap<_, _> =
            sidecar_env_for(&r1, partner).into_iter().collect();
        let e2: std::collections::HashMap<_, _> =
            sidecar_env_for(&r2, partner).into_iter().collect();
        assert_eq!(
            e1.get("FEM_INSTANCE_ID").map(String::as_str),
            Some("inst-1")
        );
        assert_eq!(
            e2.get("FEM_INSTANCE_ID").map(String::as_str),
            Some("inst-2")
        );
        assert_ne!(e1.get("FEM_BIND_IP"), e2.get("FEM_BIND_IP"));
        assert_ne!(e1.get("FEM_MAC_ADDRESS"), e2.get("FEM_MAC_ADDRESS"));
        assert_ne!(
            e1.get("FEM_KEYCHAIN_SERVICE"),
            e2.get("FEM_KEYCHAIN_SERVICE")
        );
        assert_ne!(e1.get("HOME"), e2.get("HOME"));
        assert_ne!(e1.get("XDG_CONFIG_HOME"), e2.get("XDG_CONFIG_HOME"));
        assert_ne!(e1.get("XDG_DATA_HOME"), e2.get("XDG_DATA_HOME"));
        if partner == "titan" {
            assert_ne!(
                e1.get("TITAN_EDGE_STORAGE_PATH"),
                e2.get("TITAN_EDGE_STORAGE_PATH")
            );
        }
        if partner == "fryvpn" {
            assert_ne!(e1.get("WG_INTERFACE"), e2.get("WG_INTERFACE"));
            assert_ne!(e1.get("PUBLIC_IP"), e2.get("PUBLIC_IP"));
        }
    }
}

#[cfg(feature = "daemon")]
#[tokio::test]
async fn r23_source_bound_api_clients_and_mock_zeus00_ip_status_parity() {
    use axum::extract::{ConnectInfo, Path as AxumPath, State};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MockZeusState {
        installations: Mutex<Vec<serde_json::Value>>,
        leases: Mutex<Vec<(String, String, String)>>, // (miner_key, install_id, external_ip)
        observed_peer_ips: Mutex<HashSet<String>>,
    }

    let state = Arc::new(MockZeusState::default());
    let app = Router::new()
        .route(
            "/installations/{miner_key}/installations/{install_id}",
            post(
                |State(st): State<Arc<MockZeusState>>,
                 ConnectInfo(peer): ConnectInfo<SocketAddr>,
                 AxumPath((mk, iid)): AxumPath<(String, String)>,
                 Json(mut body): Json<serde_json::Value>| async move {
                    st.observed_peer_ips
                        .lock()
                        .unwrap()
                        .insert(peer.ip().to_string());
                    body["_peer_ip"] = serde_json::Value::String(peer.ip().to_string());
                    st.installations.lock().unwrap().push(body);
                    Json(serde_json::json!({
                        "status": "ok",
                        "device_token": format!("fem_tok_{mk}_{iid}")
                    }))
                },
            ),
        )
        .route(
            "/installations/{miner_key}/leases/{install_id}",
            post(
                |State(st): State<Arc<MockZeusState>>,
                 ConnectInfo(peer): ConnectInfo<SocketAddr>,
                 AxumPath((mk, iid)): AxumPath<(String, String)>,
                 Json(body): Json<LeaseAction>| async move {
                    let ext_ip = body
                        .external_ip
                        .unwrap_or_else(|| peer.ip().to_string());
                    st.leases.lock().unwrap().push((mk, iid.clone(), ext_ip));
                    Json(serde_json::json!({
                        "granted": true,
                        "holder_install_id": iid,
                        "ttl_seconds": 900
                    }))
                },
            ),
        )
        .route(
            "/installations/ip/{external_ip}/status",
            get(
                |State(st): State<Arc<MockZeusState>>,
                 AxumPath(ext_ip): AxumPath<String>| async move {
                    let matches: Vec<_> = st
                        .leases
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(_, _, ip)| ip == &ext_ip)
                        .map(|(mk, iid, _)| serde_json::json!({"miner_key": mk, "install_id": iid}))
                        .collect();
                    Json(serde_json::json!({
                        "external_ip": ext_ip,
                        "installations_by_type": {
                            "FEM": {
                                "count": matches.len(),
                                "installations": matches
                            }
                        }
                    }))
                },
            ),
        )
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let base_url = format!("http://127.0.0.1:{}", addr.port());
    let ip1 = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
    let ip2 = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));

    let client1 = ApiClient::new_with_network(base_url.clone(), String::new(), Some(ip1), None)
        .expect("client1 bound to 127.0.0.1");
    let client2 = ApiClient::new_with_network(base_url.clone(), String::new(), Some(ip2), None)
        .expect("client2 bound to 127.0.0.2");

    let tmp = tempfile::tempdir().unwrap();
    let rt1 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-1",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(ip1),
            external_ip: Some("127.0.0.1".to_string()),
            ..Default::default()
        },
        None,
    )
    .unwrap();
    let rt2 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-2",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(ip2),
            external_ip: Some("127.0.0.2".to_string()),
            ..Default::default()
        },
        None,
    )
    .unwrap();

    let hb1 = rt1.build_heartbeat(
        "FEM-11111111111111111111111111111111",
        "install-id-1111111111111111",
        None,
    );
    let hb2 = rt2.build_heartbeat(
        "FEM-22222222222222222222222222222222",
        "install-id-2222222222222222",
        None,
    );

    let reg1 = fem_core::api::installations::register_multi(&client1, &hb1)
        .await
        .unwrap();
    let reg2 = fem_core::api::installations::register_multi(&client2, &hb2)
        .await
        .unwrap();
    assert_ne!(reg1.device_token, reg2.device_token);

    let lease1 = fem_core::api::leases::acquire(
        &client1,
        &hb1.heartbeat.miner_key,
        &hb1.heartbeat.install_id,
        &LeaseAction {
            lease_seconds: 900,
            external_ip: rt1.network.external_ip.clone(),
        },
    )
    .await
    .unwrap();
    let lease2 = fem_core::api::leases::acquire(
        &client2,
        &hb2.heartbeat.miner_key,
        &hb2.heartbeat.install_id,
        &LeaseAction {
            lease_seconds: 900,
            external_ip: rt2.network.external_ip.clone(),
        },
    )
    .await
    .unwrap();
    assert!(lease1.granted && lease2.granted);

    // Server observed TWO distinct peer source IPs (127.0.0.1 and 127.0.0.2)!
    let peers = state.observed_peer_ips.lock().unwrap().clone();
    assert!(
        peers.contains("127.0.0.1"),
        "expected peer 127.0.0.1 in {peers:?}"
    );
    assert!(
        peers.contains("127.0.0.2"),
        "expected peer 127.0.0.2 in {peers:?}"
    );

    // GET /installations/ip/{ip}/status sees each instance independently!
    let status1: serde_json::Value = client1
        .get("/installations/ip/127.0.0.1/status")
        .await
        .unwrap();
    let status2: serde_json::Value = client2
        .get("/installations/ip/127.0.0.2/status")
        .await
        .unwrap();
    assert_eq!(status1["installations_by_type"]["FEM"]["count"], 1);
    assert_eq!(status2["installations_by_type"]["FEM"]["count"], 1);
    assert_ne!(
        status1["installations_by_type"]["FEM"]["installations"][0]["miner_key"],
        status2["installations_by_type"]["FEM"]["installations"][0]["miner_key"]
    );

    server.abort();
}

#[cfg(feature = "daemon")]
#[tokio::test]
async fn r23_two_simultaneous_fem_daemons_expose_isolated_identities_and_state() {
    let tmp = tempfile::tempdir().unwrap();
    let ui_dir = tmp.path().join("ui");
    std::fs::create_dir_all(&ui_dir).unwrap();
    std::fs::write(ui_dir.join("index.html"), "<html>FEM</html>").unwrap();

    let cfg1 = DaemonConfig {
        bind_addr: "127.0.0.1:0".to_string(),
        config_dir: tmp.path().join("instances/inst-1/config"),
        data_dir: Some(tmp.path().join("instances/inst-1/data")),
        ui_dir: ui_dir.clone(),
        dry_run_poc: true,
        autostart_partners: false,
    };
    let opts1 = DaemonInstanceOptions {
        instance_id: Some("inst-1".to_string()),
        network: InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))),
            mac_address: Some("02:46:45:4d:10:01".to_string()),
            ..Default::default()
        },
        hostname: None,
    };
    let cfg2 = DaemonConfig {
        bind_addr: "127.0.0.2:0".to_string(),
        config_dir: tmp.path().join("instances/inst-2/config"),
        data_dir: Some(tmp.path().join("instances/inst-2/data")),
        ui_dir: ui_dir.clone(),
        dry_run_poc: true,
        autostart_partners: false,
    };
    let opts2 = DaemonInstanceOptions {
        instance_id: Some("inst-2".to_string()),
        network: InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))),
            mac_address: Some("02:46:45:4d:10:02".to_string()),
            ..Default::default()
        },
        hostname: None,
    };

    let app1 = init_daemon_app_with_instance(&cfg1, Some(&opts1)).expect("daemon 1 init");
    let app2 = init_daemon_app_with_instance(&cfg2, Some(&opts2)).expect("daemon 2 init");
    let rt1 = app1.instance.as_ref().expect("app1 instance");
    assert!(
        !rt1.paths
            .run_dir
            .to_string_lossy()
            .contains("instances/inst-1/instances/inst-1"),
        "instance run_dir must not double instances/<id>: {:?}",
        rt1.paths.run_dir
    );

    let l1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a1 = l1.local_addr().unwrap();
    let l2 = tokio::net::TcpListener::bind("127.0.0.2:0").await.unwrap();
    let a2 = l2.local_addr().unwrap();

    let r1 = build_router(app1.clone());
    let r2 = build_router(app2.clone());
    let s1 = tokio::spawn(async move { axum::serve(l1, r1).await.unwrap() });
    let s2 = tokio::spawn(async move { axum::serve(l2, r2).await.unwrap() });

    let http = reqwest::Client::new();
    let i1: serde_json::Value = http
        .get(format!("http://{a1}/api/instance"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let i2: serde_json::Value = http
        .get(format!("http://{a2}/api/instance"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(i1["instance_id"], "inst-1");
    assert_eq!(i2["instance_id"], "inst-2");
    assert_eq!(i1["mac_address"], "02:46:45:4d:10:01");
    assert_eq!(i2["mac_address"], "02:46:45:4d:10:02");
    assert_eq!(i1["bind_ip"], "127.0.0.1");
    assert_eq!(i2["bind_ip"], "127.0.0.2");
    assert_ne!(i1["machine_id"], i2["machine_id"]);
    assert_ne!(i1["hardware_uuid"], i2["hardware_uuid"]);
    assert_ne!(i1["hostname"], i2["hostname"]);
    assert_ne!(i1["keychain_service"], i2["keychain_service"]);

    s1.abort();
    s2.abort();
    shutdown_daemon(&app1).await;
    shutdown_daemon(&app2).await;
}

#[test]
fn r1_h4_tauri_conf_sets_strict_csp_without_unsafe_eval() {
    let raw = include_str!("../tauri.conf.json");
    let cfg: serde_json::Value =
        serde_json::from_str(raw).expect("src-tauri/tauri.conf.json must parse as valid JSON");
    let csp = cfg
        .pointer("/app/security/csp")
        .and_then(|v| v.as_str())
        .expect("app.security.csp must be a non-null CSP string (R1-H4)");
    assert!(!csp.trim().is_empty(), "CSP must not be empty");
    assert!(
        !csp.contains("unsafe-eval"),
        "CSP must never allow 'unsafe-eval': {csp}"
    );
    for required in [
        "default-src 'self'",
        "script-src 'self'",
        "ipc:",
        "http://ipc.localhost",
        "http://127.0.0.1:*",
        "https://*.frynetworks.com",
    ] {
        assert!(
            csp.contains(required),
            "CSP missing required directive fragment '{required}': {csp}"
        );
    }
}
