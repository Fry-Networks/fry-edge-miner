//! R23 RED->GREEN integration & unit tests for native FEM multi-instance support:
//! - Single-instance 100% backwards compatibility (paths, keychain service, container names, ports, JSON)
//! - Instance ID validation & CLI/env precedence (`--instance` > `FEM_INSTANCE_ID`)
//! - Isolated per-instance directories (`instances/<id>/{config,data,logs,run,home}`) & advisory lock
//! - Isolated OS keychain namespace (`com.frynetworks.fem.<id>`)
//! - Deterministic unique synthetic hardware/device identity + LAA unicast MAC (`02:...`)
//! - Non-overlapping deterministic port allocations & partner sidecar isolation parity (all 10 partners)
//! - Source-IP bound `ApiClient` + mock `ZEUS00` `hardware_exe_api` (`POST /installations`, `POST /leases`, `GET /installations/ip/{ip}/status`)
//! - Simultaneous 2-instance `fem-daemon` HTTP `/health` & `/api/instance` verification

#[cfg(feature = "daemon")]
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

#[cfg(feature = "daemon")]
use fem_core::api::client::ApiClient;
#[cfg(feature = "daemon")]
use fem_core::api::types::LeaseAction;
use fem_core::api::types::{InstallationHeartbeat, MultiInstanceHeartbeat};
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

#[test]
fn r23_rework_high1_diiisco_multi_instance_isolation() {
    use fem_core::integrations::diiisco::{
        compose_project_for_instance, effective_compose_yaml_for, image_ref_for, image_repo_for,
        latest_ref_for, resolve_local_deploy_dir_for,
    };

    let tmp = tempfile::tempdir().unwrap();
    let r1 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-1",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 203, 77, 11))),
            ..Default::default()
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
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 203, 77, 12))),
            ..Default::default()
        },
        None,
    )
    .unwrap();

    // (a) Multi-instance compose adds `diiisco-ollama` network alias on ollama
    //     and scopes image repo to `diiisco-node-<id>`.
    let yaml1 = effective_compose_yaml_for(Some(&r1));
    assert!(
        yaml1.contains("container_name: diiisco-ollama-inst-1"),
        "ollama container name must be instance-scoped"
    );
    assert!(
        yaml1.contains("aliases:\n          - diiisco-ollama"),
        "ollama service must publish the `diiisco-ollama` network alias so diiisco-node-inst-1 resolves http://diiisco-ollama:\n{yaml1}"
    );
    assert!(
        yaml1.contains("image: diiisco-node-inst-1:${DIIISCO_IMAGE_TAG:-latest}"),
        "diiisco image must be instance-scoped in compose:\n{yaml1}"
    );
    assert!(
        !yaml1.contains("image: diiisco-node:${DIIISCO_IMAGE_TAG:-latest}"),
        "unscoped diiisco-node image must not remain in multi-instance compose"
    );
    assert!(yaml1.contains("container_name: diiisco-node-inst-1"));
    assert!(yaml1.contains("name: diiisco_ollama_models_inst-1"));
    assert!(yaml1.contains("name: diiisco_node_data_inst-1"));

    // Single-instance compose stays byte-identical to embedded template.
    let single_yaml = effective_compose_yaml_for(None);
    assert!(single_yaml.contains("image: diiisco-node:${DIIISCO_IMAGE_TAG:-latest}"));
    assert!(single_yaml.contains("container_name: diiisco-ollama\n"));
    assert!(!single_yaml.contains("aliases:"));

    // (b) Image repository/tag scoping across instances.
    assert_eq!(image_repo_for(None), "diiisco-node");
    assert_eq!(image_repo_for(Some("inst-1")), "diiisco-node-inst-1");
    assert_eq!(image_repo_for(Some("inst-2")), "diiisco-node-inst-2");
    assert_eq!(latest_ref_for(None), "diiisco-node:latest");
    assert_eq!(latest_ref_for(Some("inst-1")), "diiisco-node-inst-1:latest");
    assert_eq!(
        image_ref_for(Some("inst-1"), "fem-0123456789ab"),
        "diiisco-node-inst-1:fem-0123456789ab"
    );
    assert_ne!(latest_ref_for(Some(&r1.id)), latest_ref_for(Some(&r2.id)));

    // (c) Compose project name helper and stop() wiring.
    assert_eq!(
        compose_project_for_instance(Some(&r1)),
        Some("fem-diiisco-inst-1".to_string())
    );
    assert_eq!(compose_project_for_instance(None), None);
    let diiisco_src = include_str!("../src/integrations/diiisco.rs");
    let stop_body = diiisco_src
        .split("async fn stop(&self)")
        .nth(1)
        .expect("diiisco stop() must exist")
        .split("async fn health_check")
        .next()
        .unwrap();
    assert!(
        stop_body.contains("COMPOSE_PROJECT_NAME"),
        "DiiiscoIntegration::stop() must set COMPOSE_PROJECT_NAME in multi-instance mode:\n{stop_body}"
    );

    // (d) Deploy dir bypasses legacy grandfathering in multi-instance mode.
    let legacy_root = tmp.path().join("legacy_local");
    let legacy_diiisco = legacy_root.join("FryEdgeMiner").join("diiisco");
    std::fs::create_dir_all(&legacy_diiisco).unwrap();
    let multi_dir = resolve_local_deploy_dir_for(Some(legacy_root.clone()), true).unwrap();
    assert_ne!(
        multi_dir, legacy_diiisco,
        "multi-instance mode must NOT grandfather a shared legacy deploy dir"
    );
    assert_eq!(
        multi_dir,
        fem_core::integrations::download::partners_base_dir().join("diiisco")
    );
    let single_dir = resolve_local_deploy_dir_for(Some(legacy_root), false).unwrap();
    assert_eq!(
        single_dir, legacy_diiisco,
        "single-instance mode must preserve legacy deploy dir grandfathering"
    );

    // (e) diiisco_rebuild.rs uses ops.image_repo() (zero hardcoded "diiisco-node:{tag}" lookups).
    let rebuild_src = include_str!("../src/integrations/diiisco_rebuild.rs");
    let rebuild_code: String = rebuild_src
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !rebuild_code.contains("\"diiisco-node:{tag}\""),
        "diiisco_rebuild.rs must scope candidate lookups via ops.image_repo()"
    );
    assert!(
        rebuild_code.contains("ops.image_repo()"),
        "diiisco_rebuild.rs must query ops.image_repo() for multi-instance image scoping"
    );
}

#[test]
fn r23_rework_high2_aem_and_space_acres_sidecar_isolation() {
    use fem_core::integrations::aem;
    use fem_core::integrations::space_acres;

    let tmp = tempfile::tempdir().unwrap();
    let r1 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-1",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 203, 77, 21))),
            mac_address: Some("02:46:45:4d:20:01".to_string()),
            ..Default::default()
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
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 203, 77, 22))),
            mac_address: Some("02:46:45:4d:20:02".to_string()),
            ..Default::default()
        },
        None,
    )
    .unwrap();

    // (a) AEM spawn command injects isolated sidecar_env_for(rt, "aem").
    let aem_cmd = aem::prepare_spawn_command(Path::new("/usr/bin/true"), Some(&r1));
    let aem_envs: std::collections::HashMap<String, String> = aem_cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(
        aem_envs.get("FEM_INSTANCE_ID").map(String::as_str),
        Some("inst-1")
    );
    assert!(
        aem_envs
            .get("APPDATA")
            .is_some_and(|v| v.contains("inst-1") && v.contains("aem")),
        "aem spawn must isolate APPDATA under instance home: {aem_envs:?}"
    );
    assert!(
        aem_envs
            .get("LOCALAPPDATA")
            .is_some_and(|v| v.contains("inst-1") && v.contains("aem")),
        "aem spawn must isolate LOCALAPPDATA under instance home: {aem_envs:?}"
    );
    assert!(
        aem_envs
            .get("HOME")
            .is_some_and(|v| v.contains("inst-1") && v.contains("aem")),
        "aem spawn must isolate HOME under instance home: {aem_envs:?}"
    );
    let aem_single = aem::prepare_spawn_command(Path::new("/usr/bin/true"), None);
    assert_eq!(
        aem_single.get_envs().count(),
        0,
        "single-instance aem spawn must not inject instance env overrides"
    );

    // (b) SpaceAcres spawn command injects isolated sidecar_env_for(rt, "space_acres").
    let sa_cmd = space_acres::prepare_spawn_command(Path::new("/usr/bin/true"), Some(&r1));
    let sa_envs: std::collections::HashMap<String, String> = sa_cmd
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().into_owned(),
                v?.to_string_lossy().into_owned(),
            ))
        })
        .collect();
    assert_eq!(
        sa_envs.get("FEM_INSTANCE_ID").map(String::as_str),
        Some("inst-1")
    );
    assert!(
        sa_envs
            .get("LOCALAPPDATA")
            .is_some_and(|v| v.contains("inst-1") && v.contains("space_acres")),
        "space_acres spawn must isolate LOCALAPPDATA: {sa_envs:?}"
    );
    assert!(
        sa_envs
            .get("XDG_CONFIG_HOME")
            .is_some_and(|v| v.contains("inst-1") && v.contains("space_acres")),
        "space_acres spawn must isolate XDG_CONFIG_HOME: {sa_envs:?}"
    );

    // (c) SpaceAcres config path is isolated per instance and preserved in single-instance.
    let sa_cfg1 = space_acres::space_acres_config_path_for(Some(&r1)).unwrap();
    let sa_cfg2 = space_acres::space_acres_config_path_for(Some(&r2)).unwrap();
    assert_ne!(sa_cfg1, sa_cfg2);
    assert!(
        sa_cfg1.starts_with(r1.paths.home_dir.join("space_acres")),
        "space_acres config path must live under instance home: {sa_cfg1:?}"
    );
    assert!(sa_cfg1.ends_with(Path::new("space-acres").join("config.json")));
    assert!(sa_cfg2.starts_with(r2.paths.home_dir.join("space_acres")));

    // (d) SpaceAcres stop() guards global taskkill/killall in multi-instance mode.
    let sa_src = include_str!("../src/integrations/space_acres.rs");
    let stop_body = sa_src
        .split("async fn stop(&self) -> Result<()> {")
        .nth(1)
        .expect("space_acres stop() must exist")
        .split("async fn stop_for_restart")
        .next()
        .unwrap();
    let guard_pos = stop_body
        .find("crate::instance::active_instance().is_some()")
        .expect(
            "space_acres stop() must guard global kill sweep behind active_instance().is_some()",
        );
    let sweep_pos = stop_body
        .find("taskkill")
        .expect("single-instance adoption fallback must remain after the guard");
    assert!(
        guard_pos < sweep_pos,
        "multi-instance stop() guard must run BEFORE global taskkill/killall sweep"
    );
}

#[test]
fn r23_rework_high3_and_low1_windows_overrides_cli_flags_and_orphan_sweep() {
    use fem_core::instance::{parse_cli_and_env_overrides, resolve_instance_base_root};
    use fem_core::updater_auto::{fem_roots_for, process_is_under};
    use std::path::PathBuf;

    let tmp = tempfile::tempdir().unwrap();
    let state_root = tmp.path().join("StateRoot");
    let win_cfg = state_root.join("instances/inst-1/config");
    let win_data = state_root.join("instances/inst-1/data");

    // (a) Honor FEM_CONFIG_DIR & FEM_DATA_DIR without double-nesting instances/<id>.
    let env_map: std::collections::HashMap<&str, String> = [
        ("FEM_INSTANCE_ID", "inst-1".to_string()),
        ("FEM_CONFIG_DIR", win_cfg.to_string_lossy().into_owned()),
        ("FEM_DATA_DIR", win_data.to_string_lossy().into_owned()),
        ("FEM_BIND_IP", "192.168.50.201".to_string()),
        ("FEM_MAC_ADDRESS", "02:46:45:4d:30:01".to_string()),
        ("FEM_HOSTNAME", "win-env-host".to_string()),
    ]
    .into_iter()
    .collect();

    let parsed = parse_cli_and_env_overrides(&[], |k| env_map.get(k).cloned()).unwrap();
    assert_eq!(parsed.instance_id.as_deref(), Some("inst-1"));
    assert_eq!(parsed.config_dir.as_deref(), Some(win_cfg.as_path()));
    assert_eq!(parsed.data_dir.as_deref(), Some(win_data.as_path()));
    assert_eq!(parsed.hostname.as_deref(), Some("win-env-host"));

    let fake_appdata = tmp.path().join("AppData/Roaming/com.frynetworks.fem");
    let resolved_base = resolve_instance_base_root(
        &fake_appdata,
        "inst-1",
        parsed.config_dir.as_deref(),
        parsed.data_dir.as_deref(),
    );
    assert_eq!(resolved_base, state_root);

    let rt = InstanceRuntime::initialize(
        &resolved_base,
        "inst-1",
        parsed.config_dir.clone(),
        parsed.data_dir.clone(),
        parsed.network.clone(),
        parsed.hostname.as_deref(),
    )
    .unwrap();
    assert_eq!(rt.paths.config_dir, win_cfg);
    assert_eq!(rt.paths.data_dir, win_data);
    assert_eq!(
        rt.paths.run_dir,
        state_root.join("instances").join("inst-1").join("run")
    );
    assert!(
        !rt.paths
            .run_dir
            .to_string_lossy()
            .replace('\\', "/")
            .contains("instances/inst-1/instances/inst-1"),
        "must never double-nest instances/<id>: {:?}",
        rt.paths.run_dir
    );

    // (b) LOW-1: CLI flags override env vars (--bind-ip, --bind-interface, --mac, --external-ip, --hostname)
    //     and tolerate unknown desktop flags.
    let cli: Vec<String> = vec![
        "--minimized".into(),
        "--instance".into(),
        "inst-2".into(),
        "--bind-ip".into(),
        "192.168.50.202".into(),
        "--bind-interface=vEthernet (FEM-inst-2)".into(),
        "--mac".into(),
        "02-46-45-4d-30-02".into(),
        "--external-ip".into(),
        "198.51.100.202".into(),
        "--hostname=cli-override-2".into(),
    ];
    let parsed_cli = parse_cli_and_env_overrides(&cli, |k| env_map.get(k).cloned()).unwrap();
    assert_eq!(parsed_cli.instance_id.as_deref(), Some("inst-2"));
    assert_eq!(
        parsed_cli.network.bind_ip,
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 50, 202)))
    );
    assert_eq!(
        parsed_cli.network.bind_interface.as_deref(),
        Some("vEthernet (FEM-inst-2)")
    );
    assert_eq!(
        parsed_cli.network.mac_address.as_deref(),
        Some("02:46:45:4d:30:02")
    );
    assert_eq!(
        parsed_cli.network.external_ip.as_deref(),
        Some("198.51.100.202")
    );
    assert_eq!(parsed_cli.hostname.as_deref(), Some("cli-override-2"));

    // Verify main.rs wires parse_cli_and_env_overrides + resolve_instance_base_root.
    let main_src = include_str!("../src/main.rs");
    assert!(main_src.contains("parse_cli_and_env_overrides("));
    assert!(main_src.contains("resolve_instance_base_root("));

    // (c) Orphan sweep fem_roots_for excludes shared install dir in multi-instance mode.
    let install_dir = PathBuf::from(r"C:\Program Files\Fry Edge Miner");
    let inst1_partners =
        PathBuf::from(r"C:\ProgramData\FryEdgeMiner\instances\inst-1\data\FryEdgeMiner\partners");
    let multi_roots = fem_roots_for(Some(install_dir.clone()), inst1_partners.clone(), true);
    assert_eq!(multi_roots, vec![inst1_partners.clone()]);
    assert!(
        !process_is_under(
            r"C:\Program Files\Fry Edge Miner\resources\frynode.exe",
            &multi_roots
        ),
        "multi-instance orphan sweep must NEVER select shared install-dir frynode.exe"
    );
    assert!(
        !process_is_under(
            r"C:\ProgramData\FryEdgeMiner\instances\inst-2\data\FryEdgeMiner\partners\titan\titan-edge.exe",
            &multi_roots
        ),
        "multi-instance orphan sweep must NEVER select a sibling instance's partner"
    );
    assert!(
        process_is_under(
            r"C:\ProgramData\FryEdgeMiner\instances\inst-1\data\FryEdgeMiner\partners\titan\titan-edge.exe",
            &multi_roots
        ),
        "multi-instance orphan sweep still covers this instance's own partners dir"
    );

    let single_roots = fem_roots_for(Some(install_dir.clone()), inst1_partners.clone(), false);
    assert_eq!(single_roots, vec![install_dir, inst1_partners]);
}

#[test]
fn r23_rework_medium1_fryvpn_dynamic_fallback_port_range() {
    use fem_core::integrations::fryvpn::api_port_fallback_max;

    // Single-instance default keeps historical cap (8120).
    assert_eq!(api_port_fallback_max(8088), 8120);
    // Multi-instance preferred port gets a live +32 fallback window (not an inverted 18090..=8120 range).
    let multi_pref = InstancePorts::for_instance(Some("inst-1")).frynode_api_port;
    assert_eq!(multi_pref, 18089);
    let multi_max = api_port_fallback_max(multi_pref);
    assert_eq!(multi_max, 18121);
    assert!(multi_pref.saturating_add(1) <= multi_max);
    // Saturates safely near u16::MAX.
    assert_eq!(api_port_fallback_max(65530), u16::MAX);

    // Ensure fryvpn.rs uses api_port_fallback_max rather than raw ..=FRYNODE_API_PORT_FALLBACK_MAX.
    let fryvpn_src = include_str!("../src/integrations/fryvpn.rs");
    let non_test = fryvpn_src.split("#[cfg(test)]").next().unwrap();
    assert!(
        !non_test.contains("..=FRYNODE_API_PORT_FALLBACK_MAX"),
        "fryvpn.rs must use api_port_fallback_max() instead of hardcoded ..=FRYNODE_API_PORT_FALLBACK_MAX"
    );
}

#[test]
fn r23_rework_medium2_sentinel_deploy_dir_and_health_check_compose_cmd() {
    use fem_core::integrations::sentinel::resolve_local_deploy_dir_for;

    let tmp = tempfile::tempdir().unwrap();
    let legacy_root = tmp.path().join("legacy_local");
    let legacy_sentinel = legacy_root.join("FryEdgeMiner").join("sentinel");
    std::fs::create_dir_all(&legacy_sentinel).unwrap();

    // Multi-instance mode bypasses legacy grandfathering.
    let multi_dir = resolve_local_deploy_dir_for(Some(legacy_root.clone()), true).unwrap();
    assert_ne!(multi_dir, legacy_sentinel);
    assert_eq!(
        multi_dir,
        fem_core::integrations::download::partners_base_dir().join("sentinel")
    );

    // Single-instance mode preserves legacy grandfathering and None error handling.
    let single_dir = resolve_local_deploy_dir_for(Some(legacy_root), false).unwrap();
    assert_eq!(single_dir, legacy_sentinel);
    assert!(resolve_local_deploy_dir_for(None, false).is_err());

    // health_check() must use Self::docker_compose_cmd() (zero raw docker_command() calls).
    let sentinel_src = include_str!("../src/integrations/sentinel.rs");
    let health_body = sentinel_src
        .split("async fn health_check(&self) -> HealthStatus {")
        .nth(1)
        .expect("sentinel health_check must exist")
        .split("async fn check_update")
        .next()
        .unwrap();
    assert!(
        !health_body.contains("docker_command()"),
        "sentinel health_check() must use Self::docker_compose_cmd() instead of raw docker_command():\n{health_body}"
    );
    assert!(
        health_body.matches("Self::docker_compose_cmd()").count() >= 2,
        "sentinel health_check() must use Self::docker_compose_cmd() for both ps and logs"
    );
}

#[test]
fn r23_rework_low2_systemd_unit_avoids_deprecated_permissions_start_only() {
    let unit = include_str!("../../packaging/systemd/fem-instance@.service");
    assert!(
        !unit.contains("PermissionsStartOnly"),
        "systemd unit must not use deprecated PermissionsStartOnly=true"
    );
    assert!(
        unit.contains("ExecStartPre=+"),
        "systemd unit must use '+' prefix on privileged ExecStartPre hook"
    );
    assert!(
        unit.contains("ExecStopPost=-+") || unit.contains("ExecStopPost=+-"),
        "systemd unit must use '+' prefix alongside '-' on privileged ExecStopPost hook"
    );
}

#[test]
fn r23_r2_fryvpn_active_api_port_defaults_to_preferred() {
    use fem_core::integrations::fryvpn::resolve_active_api_port;

    // Pure resolution behavior: 0 falls back to preferred port (single-instance 8088 or multi-instance 18089+);
    // explicit non-zero active port is preserved.
    assert_eq!(resolve_active_api_port(0, 8088), 8088);
    assert_eq!(resolve_active_api_port(0, 18089), 18089);
    assert_eq!(resolve_active_api_port(18095, 18089), 18095);

    let fryvpn_src = include_str!("../src/integrations/fryvpn.rs");
    assert!(
        fryvpn_src.contains("static ACTIVE_API_PORT: AtomicU16 = AtomicU16::new(0);"),
        "fryvpn.rs must initialize ACTIVE_API_PORT to 0 so co-located default+multi instances never default-probe port 8088"
    );
    assert!(
        fryvpn_src.contains("ACTIVE_API_PORT.store(0, Ordering::Relaxed);"),
        "fryvpn.rs stop() must reset ACTIVE_API_PORT to 0 rather than FRYNODE_API_PORT (8088)"
    );
    let active_fn = fryvpn_src
        .split("pub(crate) fn active_api_port() -> u16 {")
        .nth(1)
        .expect("active_api_port() must exist")
        .split("fn preferred_api_port()")
        .next()
        .unwrap();
    assert!(
        active_fn.contains("preferred_api_port()"),
        "active_api_port() must fall back to preferred_api_port() when ACTIVE_API_PORT == 0:\n{active_fn}"
    );
}

#[test]
fn r23_r2_diiisco_compose_yaml_normalizes_crlf() {
    use fem_core::integrations::diiisco::effective_compose_yaml_from;

    let tmp = tempfile::tempdir().unwrap();
    let r1 = InstanceRuntime::initialize(
        tmp.path(),
        "inst-1",
        None,
        None,
        InstanceNetwork {
            bind_ip: Some(IpAddr::V4(Ipv4Addr::new(10, 203, 77, 31))),
            ..Default::default()
        },
        None,
    )
    .unwrap();

    // Simulate a Windows git autocrlf checkout where docker-compose.yml has CRLF line endings.
    let crlf_template = include_str!("../src/integrations/diiisco_deploy/docker-compose.yml")
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    assert!(crlf_template.contains("container_name: diiisco-ollama\r\n"));

    let rendered_multi = effective_compose_yaml_from(&crlf_template, Some(&r1));
    assert!(
        !rendered_multi.contains("\r\n"),
        "rendered multi-instance compose YAML must not contain stray CRLF"
    );
    assert!(
        rendered_multi.contains("container_name: diiisco-ollama-inst-1\n"),
        "CRLF input must still rewrite diiisco-ollama container_name:\n{rendered_multi}"
    );
    assert!(
        rendered_multi.contains("aliases:\n          - diiisco-ollama\n"),
        "CRLF input must still inject diiisco-ollama network alias:\n{rendered_multi}"
    );

    let rendered_single = effective_compose_yaml_from(&crlf_template, None);
    assert!(
        rendered_single.contains("container_name: diiisco-ollama\n"),
        "single-instance compose YAML must normalize CRLF cleanly"
    );
}
