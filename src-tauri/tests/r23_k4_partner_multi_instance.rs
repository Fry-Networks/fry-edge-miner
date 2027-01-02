//! R23 / K4 additive multi-instance isolation tests for Sentinel, Titan,
//! Mysterium, deterministic partner ports, sidecar environment isolation,
//! and Docker CA-certificate mounting.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fem_core::instance::{sidecar_env_for, InstanceNetwork, InstancePorts, InstanceRuntime};
use fem_core::integrations::{mysterium, sentinel, titan};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_base(label: &str) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("fem-r23-k4-{label}-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp base dir");
    dir
}

fn make_instance(
    base: &Path,
    id: &str,
    bind_ip: Option<IpAddr>,
    docker_network: Option<&str>,
) -> InstanceRuntime {
    let network = InstanceNetwork {
        bind_ip,
        docker_network: docker_network.map(str::to_string),
        ..InstanceNetwork::default()
    };
    InstanceRuntime::initialize(base, id, None, None, network, None)
        .expect("initialize test instance runtime")
}

fn env_val<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[test]
fn sentinel_compose_binds_ip_and_isolates_resources_and_preserves_default() {
    let base_yaml = "\
services:
  sentinel-dvpnx:
    image: ghcr.io/sentinel-official/sentinel-dvpnx:latest
    container_name: sentinel_dvpnx_node
    ports:
      - \"37729:37729\"
      - \"51820:51820/udp\"
    volumes:
      - sentinel_config:/root/.sentinel-dvpnx

volumes:
  sentinel_config:
";

    assert_eq!(
        sentinel::effective_compose_yaml_from(base_yaml, None),
        base_yaml,
        "single-instance Sentinel compose must remain byte-identical"
    );

    let tmp = make_temp_base("sentinel");
    let inst1 = make_instance(
        &tmp,
        "inst-1",
        Some(IpAddr::V4(Ipv4Addr::new(10, 20, 0, 11))),
        Some("fem_multi_net"),
    );
    let inst2 = make_instance(
        &tmp,
        "inst-2",
        Some(IpAddr::V4(Ipv4Addr::new(10, 20, 0, 12))),
        None,
    );
    let inst_nobind = make_instance(&tmp, "inst-3", None, None);

    let y1 = sentinel::effective_compose_yaml_from(base_yaml, Some(&inst1));
    assert!(y1.contains("container_name: sentinel_dvpnx_node_inst-1"));
    assert!(y1.contains("sentinel_config_inst-1:"));
    assert!(
        y1.contains(&format!(
            "\"10.20.0.11:{}:37729\"",
            inst1.ports.sentinel_api_port
        )),
        "expected bind_ip-scoped API port in:\n{y1}"
    );
    assert!(
        y1.contains(&format!(
            "\"10.20.0.11:{}:51820/udp\"",
            inst1.ports.sentinel_wg_port
        )),
        "expected bind_ip-scoped WireGuard port in:\n{y1}"
    );
    assert!(y1.contains("networks:\n      - fem_multi_net"));
    assert!(y1.contains("\nnetworks:\n  fem_multi_net:\n    external: true\n"));

    let y2 = sentinel::effective_compose_yaml_from(base_yaml, Some(&inst2));
    assert!(y2.contains("container_name: sentinel_dvpnx_node_inst-2"));
    assert!(y2.contains("sentinel_config_inst-2:"));
    assert!(y2.contains(&format!(
        "\"10.20.0.12:{}:37729\"",
        inst2.ports.sentinel_api_port
    )));
    assert!(y2.contains(&format!(
        "\"10.20.0.12:{}:51820/udp\"",
        inst2.ports.sentinel_wg_port
    )));
    assert!(
        !y2.contains("external: true"),
        "unset docker_network must not append external network block"
    );
    assert_ne!(y1, y2);

    let y3 = sentinel::effective_compose_yaml_from(base_yaml, Some(&inst_nobind));
    assert!(y3.contains(&format!(
        "\"{}:37729\"",
        inst_nobind.ports.sentinel_api_port
    )));
    assert!(y3.contains(&format!(
        "\"{}:51820/udp\"",
        inst_nobind.ports.sentinel_wg_port
    )));

    // Also validate against the shipped embedded sentinel compose template.
    let shipped_default = sentinel::effective_compose_yaml_for(None);
    let shipped_inst1 = sentinel::effective_compose_yaml_for(Some(&inst1));
    assert!(shipped_default.contains("container_name: sentinel_dvpnx_node"));
    assert!(shipped_inst1.contains("container_name: sentinel_dvpnx_node_inst-1"));
    assert!(shipped_inst1.contains(&format!(
        "\"10.20.0.11:{}:37729\"",
        inst1.ports.sentinel_api_port
    )));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn sentinel_compose_rejects_invalid_docker_network_names() {
    let base_yaml = "\
services:
  sentinel-dvpnx:
    container_name: sentinel_dvpnx_node
    ports:
      - \"37729:37729\"
      - \"51820:51820/udp\"
    volumes:
      - sentinel_config:/root/.sentinel-dvpnx

volumes:
  sentinel_config:
";

    let tmp = make_temp_base("sentinel-net-validation");
    for bad in [
        "fem_net\n    privileged: true",
        "bad net",
        "-leading-dash",
        "net:colon",
        "net;inject",
        " fem_net ",
        "",
    ] {
        let inst = make_instance(&tmp, "inst-1", None, Some(bad));
        let rendered = sentinel::effective_compose_yaml_from(base_yaml, Some(&inst));
        assert!(
            !rendered.contains("external: true") && !rendered.contains("privileged"),
            "invalid docker_network {bad:?} must be ignored, got:\n{rendered}"
        );
    }

    let valid_inst = make_instance(&tmp, "inst-1", None, Some("fem-net_01.prod"));
    let rendered = sentinel::effective_compose_yaml_from(base_yaml, Some(&valid_inst));
    assert!(rendered.contains("networks:\n      - fem-net_01.prod"));
    assert!(rendered.contains("\nnetworks:\n  fem-net_01.prod:\n    external: true\n"));

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn instance_ports_titan_and_mysterium_are_deterministic_and_non_colliding() {
    let default_ports = InstancePorts::for_instance(None);
    assert_eq!(default_ports.titan_port(), 1234);
    assert_eq!(default_ports.mysterium_tequilapi_port(), 4050);

    let p1 = InstancePorts::for_instance(Some("inst-1"));
    let p1_again = InstancePorts::for_instance(Some("inst-1"));
    let p2 = InstancePorts::for_instance(Some("inst-2"));

    assert_eq!(p1.titan_port(), p1_again.titan_port());
    assert_eq!(
        p1.mysterium_tequilapi_port(),
        p1_again.mysterium_tequilapi_port()
    );
    assert_ne!(p1.titan_port(), 1234);
    assert_ne!(p2.titan_port(), 1234);
    assert_ne!(p1.titan_port(), p2.titan_port());
    assert_ne!(p1.mysterium_tequilapi_port(), 4050);
    assert_ne!(p2.mysterium_tequilapi_port(), 4050);
    assert_ne!(p1.mysterium_tequilapi_port(), p2.mysterium_tequilapi_port());

    // Every port allocated across inst-1 and inst-2 must be mutually disjoint.
    let all_ports = [
        p1.daemon_http_port,
        p1.frynode_api_port,
        p1.frynode_wg_port,
        p1.diiisco_port,
        p1.storj_dashboard_port,
        p1.sentinel_api_port,
        p1.sentinel_wg_port,
        p1.titan_port(),
        p1.mysterium_tequilapi_port(),
        p2.daemon_http_port,
        p2.frynode_api_port,
        p2.frynode_wg_port,
        p2.diiisco_port,
        p2.storj_dashboard_port,
        p2.sentinel_api_port,
        p2.sentinel_wg_port,
        p2.titan_port(),
        p2.mysterium_tequilapi_port(),
    ];
    let unique: HashSet<u16> = all_ports.into_iter().collect();
    assert_eq!(
        unique.len(),
        all_ports.len(),
        "multi-instance ports must never collide across inst-1 and inst-2: {all_ports:?}"
    );
}

#[test]
fn sidecar_env_isolates_titan_and_mysterium_across_instances() {
    let tmp = make_temp_base("sidecar-env");
    let inst1 = make_instance(
        &tmp,
        "inst-1",
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 15, 241))),
        None,
    );
    let inst2 = make_instance(
        &tmp,
        "inst-2",
        Some(IpAddr::V4(Ipv4Addr::new(10, 20, 0, 12))),
        None,
    );
    let inst_wildcard = make_instance(&tmp, "inst-3", None, None);

    let t1 = sidecar_env_for(&inst1, "titan");
    let t2 = sidecar_env_for(&inst2, "titan");
    let t3 = sidecar_env_for(&inst_wildcard, "titan");

    let t1_path = env_val(&t1, "TITAN_EDGE_PATH").expect("inst-1 TITAN_EDGE_PATH");
    let t2_path = env_val(&t2, "TITAN_EDGE_PATH").expect("inst-2 TITAN_EDGE_PATH");
    assert_ne!(t1_path, t2_path);
    assert!(t1_path.contains("inst-1"));
    assert!(t2_path.contains("inst-2"));

    let t1_listen = env_val(&t1, "TITAN_EDGE_LISTEN_ADDR").expect("inst-1 TITAN_EDGE_LISTEN_ADDR");
    let t2_listen = env_val(&t2, "TITAN_EDGE_LISTEN_ADDR").expect("inst-2 TITAN_EDGE_LISTEN_ADDR");
    let t3_listen = env_val(&t3, "TITAN_EDGE_LISTEN_ADDR").expect("inst-3 TITAN_EDGE_LISTEN_ADDR");
    assert_eq!(
        t1_listen,
        format!("192.168.15.241:{}", inst1.ports.titan_port())
    );
    assert_eq!(
        t2_listen,
        format!("10.20.0.12:{}", inst2.ports.titan_port())
    );
    assert_eq!(
        t3_listen,
        format!("0.0.0.0:{}", inst_wildcard.ports.titan_port())
    );
    assert_ne!(t1_listen, t2_listen);

    let m1 = sidecar_env_for(&inst1, "mysterium");
    let m2 = sidecar_env_for(&inst2, "mysterium");

    let m1_data = env_val(&m1, "MYST_DATA_DIR").expect("inst-1 MYST_DATA_DIR");
    let m2_data = env_val(&m2, "MYST_DATA_DIR").expect("inst-2 MYST_DATA_DIR");
    let m1_cfg = env_val(&m1, "MYST_CONFIG_DIR").expect("inst-1 MYST_CONFIG_DIR");
    let m2_cfg = env_val(&m2, "MYST_CONFIG_DIR").expect("inst-2 MYST_CONFIG_DIR");
    let m1_port = env_val(&m1, "MYST_TEQUILAPI_PORT").expect("inst-1 MYST_TEQUILAPI_PORT");
    let m2_port = env_val(&m2, "MYST_TEQUILAPI_PORT").expect("inst-2 MYST_TEQUILAPI_PORT");
    let m1_home = env_val(&m1, "HOME").expect("inst-1 HOME");
    let m2_home = env_val(&m2, "HOME").expect("inst-2 HOME");
    let m1_appdata = env_val(&m1, "APPDATA").expect("inst-1 APPDATA");
    let m2_appdata = env_val(&m2, "APPDATA").expect("inst-2 APPDATA");

    assert_ne!(m1_data, m2_data);
    assert_ne!(m1_cfg, m2_cfg);
    assert_ne!(m1_port, m2_port);
    assert_ne!(m1_home, m2_home);
    assert_ne!(m1_appdata, m2_appdata);
    assert!(m1_data.contains("inst-1") && m1_data.contains("mysterium"));
    assert!(m2_data.contains("inst-2") && m2_data.contains("mysterium"));
    assert!(m1_cfg.contains("inst-1") && m1_cfg.contains("mysterium"));
    assert!(m2_cfg.contains("inst-2") && m2_cfg.contains("mysterium"));
    assert_eq!(m1_port, inst1.ports.mysterium_tequilapi_port().to_string());
    assert_eq!(m2_port, inst2.ports.mysterium_tequilapi_port().to_string());

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn titan_helpers_preserve_single_instance_and_isolate_multi_instance() {
    let default_args = titan::daemon_start_args_for(None);
    assert_eq!(
        default_args,
        vec![
            "daemon",
            "start",
            "--init",
            "--url=https://cassini-locator.titannet.io:5000/rpc/v0",
        ]
    );
    assert!(titan::effective_titan_env_for(None).is_empty());

    let tmp = make_temp_base("titan-helpers");
    let inst1_wildcard = make_instance(&tmp, "inst-1", None, None);
    let inst1_bound = make_instance(
        &tmp,
        "inst-1",
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 15, 241))),
        None,
    );
    let inst2 = make_instance(
        &tmp,
        "inst-2",
        Some(IpAddr::V4(Ipv4Addr::new(10, 20, 0, 12))),
        None,
    );

    assert_eq!(
        titan::daemon_start_args_for(Some(&inst1_wildcard)),
        default_args
    );
    assert_eq!(inst1_wildcard.titan_listen_addr(), "0.0.0.0:13001");
    assert_eq!(inst1_bound.titan_listen_addr(), "192.168.15.241:13001");

    let env1 = titan::effective_titan_env_for(Some(&inst1_bound));
    let env2 = titan::effective_titan_env_for(Some(&inst2));
    assert_ne!(
        env_val(&env1, "TITAN_EDGE_PATH"),
        env_val(&env2, "TITAN_EDGE_PATH")
    );
    assert_eq!(
        env_val(&env1, "TITAN_EDGE_LISTEN_ADDR"),
        Some("192.168.15.241:13001")
    );
    assert_ne!(
        env_val(&env1, "TITAN_EDGE_LISTEN_ADDR"),
        env_val(&env2, "TITAN_EDGE_LISTEN_ADDR")
    );

    let cfg_wild = titan::render_instance_config_listen(&inst1_wildcard);
    let cfg_bound = titan::render_instance_config_listen(&inst1_bound);
    let cfg2 = titan::render_instance_config_listen(&inst2);
    assert!(cfg_wild.contains("ListenAddress = \"0.0.0.0:13001\""));
    assert!(cfg_bound.contains("ListenAddress = \"192.168.15.241:13001\""));
    assert!(cfg2.contains("ListenAddress = \"10.20.0.12:13002\""));
    assert_ne!(cfg_bound, cfg2);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn mysterium_sdk_client_args_emit_only_verified_flags_and_env_isolates_state() {
    let single = mysterium::sdk_client_args_for("tok-test-123", None);
    assert_eq!(
        single,
        vec!["--user.token=tok-test-123", "--log.level=info"]
    );

    let tmp = make_temp_base("mysterium-args");
    let inst1 = make_instance(&tmp, "inst-1", None, None);
    let inst2 = make_instance(&tmp, "inst-2", None, None);

    let a1 = mysterium::sdk_client_args_for("tok-test-123", Some(&inst1));
    let a2 = mysterium::sdk_client_args_for("tok-test-123", Some(&inst2));

    // Pinned sdk_client only defines --user.token and --log.level (rejects --data-dir).
    assert_eq!(a1, vec!["--user.token=tok-test-123", "--log.level=info"]);
    assert_eq!(a2, vec!["--user.token=tok-test-123", "--log.level=info"]);
    assert!(!a1.iter().any(|arg| arg.starts_with("--data-dir")));

    // Multi-instance isolation is enforced via sidecar_env_for.
    let e1 = sidecar_env_for(&inst1, "mysterium");
    let e2 = sidecar_env_for(&inst2, "mysterium");
    for key in ["MYST_DATA_DIR", "MYST_TEQUILAPI_PORT", "HOME", "APPDATA"] {
        let v1 = env_val(&e1, key).unwrap_or_else(|| panic!("inst-1 missing {key}"));
        let v2 = env_val(&e2, key).unwrap_or_else(|| panic!("inst-2 missing {key}"));
        assert_ne!(v1, v2, "mysterium sidecar env {key} must not collide");
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn fem_multi_docker_script_mounts_host_ca_certs_read_only() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("src-tauri parent is repo root");
    let script_path = repo_root
        .join("scripts")
        .join("multi-instance")
        .join("fem-multi-docker.sh");
    let contents = std::fs::read_to_string(&script_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", script_path.display()));
    assert!(
        contents.contains("/etc/ssl/certs:/etc/ssl/certs:ro"),
        "fem-multi-docker.sh must mount host CA certs read-only for frynode TLS verification"
    );
}
