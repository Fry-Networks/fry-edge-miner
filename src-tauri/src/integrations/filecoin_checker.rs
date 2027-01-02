// Retired-partner compatibility module exercised via --lib/integration tests; not instantiated in desktop bin.
#![allow(dead_code)]

use super::{HealthStatus, Integration, PocGateData};
use anyhow::Result;
use async_trait::async_trait;
use std::path::PathBuf;
use tracing::{info, warn};

/// Upstream Checker / Filecoin Station domains verified retired (NXDOMAIN or expired parking).
pub const UPSTREAM_RETIRED_DOMAINS: [&str; 4] = [
    "checker.network",
    "filstation.app",
    "api.filspark.com",
    "station-wallet-screening.fly.dev",
];

/// Resolve the local deploy directory with multi-instance isolation.
pub fn resolve_local_deploy_dir_for(
    local_data_dir: Option<PathBuf>,
    is_multi_instance: bool,
) -> Result<PathBuf> {
    if is_multi_instance {
        return Ok(super::download::partners_base_dir().join("filecoin_checker"));
    }
    let base = local_data_dir.ok_or_else(|| {
        anyhow::anyhow!(
            "Could not determine this OS's local application data directory — \
             Filecoin Checker cannot resolve where to deploy"
        )
    })?;
    Ok(super::download::resolve_deploy_dir(
        base.join("FryEdgeMiner").join("filecoin_checker"),
        super::download::partners_base_dir().join("filecoin_checker"),
    ))
}

fn deploy_dir() -> Result<PathBuf> {
    resolve_local_deploy_dir_for(
        dirs::data_local_dir(),
        crate::instance::active_instance().is_some(),
    )
}

fn compose_file() -> Result<PathBuf> {
    Ok(deploy_dir()?.join("docker-compose.yml"))
}

/// Compose project name, isolated per instance when multi-instance mode is active.
pub fn compose_project_name_for(instance_id: Option<&str>) -> String {
    match instance_id {
        Some(id) => crate::instance::compose_project_for("fem-filecoin-checker", Some(id)),
        None => "filecoin_checker".to_string(),
    }
}

/// Container name, isolated per instance when multi-instance mode is active.
pub fn container_name_for(instance_id: Option<&str>) -> String {
    match instance_id {
        Some(id) => crate::instance::container_name_for("filecoin_checker_node", Some(id)),
        None => "filecoin_checker_node".to_string(),
    }
}

/// Render the embedded `docker-compose.yml` with per-instance container, project label,
/// and volume names so multiple instances never collide on Docker resources.
pub fn render_compose_for(instance_id: Option<&str>) -> String {
    let base = include_str!("filecoin_checker_deploy/docker-compose.yml");
    let Some(id) = instance_id else {
        return base.to_string();
    };
    let project = compose_project_name_for(Some(id));
    let container = container_name_for(Some(id));
    base.replace(
        "container_name: filecoin_checker_node",
        &format!("container_name: {container}"),
    )
    .replace(
        "com.docker.compose.project: filecoin_checker",
        &format!("com.docker.compose.project: {project}"),
    )
    .replace(
        "- checker_local:/home/node/.local",
        &format!("- checker_local_{id}:/home/node/.local"),
    )
    .replace("checker_local:", &format!("checker_local_{id}:"))
}

/// Return true if container logs indicate a retired-upstream DNS NXDOMAIN or
/// expired-domain wallet-screening failure.
pub fn is_retired_upstream_error(logs: &str) -> bool {
    let lower = logs.to_lowercase();
    if lower.contains("failed to validate fil_wallet_address")
        || lower.contains("domain registration has expired")
    {
        return true;
    }
    let has_dns_error = lower.contains("nxdomain")
        || lower.contains("enotfound")
        || lower.contains("getaddrinfo")
        || lower.contains("eai_again");
    let mentions_retired_domain = UPSTREAM_RETIRED_DOMAINS.iter().any(|d| lower.contains(d));
    has_dns_error && mentions_retired_domain
}

/// Classify Checker container logs into a non-crashing `HealthStatus`.
pub fn classify_checker_logs(logs: &str) -> HealthStatus {
    if is_retired_upstream_error(logs) {
        return HealthStatus::Unhealthy(
            "Checker upstream network is retired / DNS NXDOMAIN \
             (station-wallet-screening.fly.dev, filstation.app, api.filspark.com \
             decommissioned; checker.network expired). Waiting on an upstream replacement."
                .to_string(),
        );
    }

    if logs.contains("error") || logs.contains("ERROR") || logs.contains("panic") {
        return HealthStatus::Unhealthy("Error detected in Checker logs".to_string());
    }

    if logs.contains("jobs-completed") || logs.contains("activity:info") {
        return HealthStatus::Healthy;
    }

    HealthStatus::Starting
}

fn active_instance_id() -> Option<&'static str> {
    crate::instance::active_instance().map(|inst| inst.id.as_str())
}

fn active_compose_project() -> String {
    compose_project_name_for(active_instance_id())
}

/// Check if Docker is available via a bounded probe.
fn docker_available() -> bool {
    super::docker_manager::docker_cli_probe_bounded() == Some(true)
}

/// Extract last `n` lines of subprocess output for error display.
fn tail_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

pub struct FilecoinCheckerIntegration;

#[async_trait]
impl Integration for FilecoinCheckerIntegration {
    fn id(&self) -> &str {
        "filecoin_checker"
    }

    fn display_name(&self) -> &str {
        "Filecoin / Checker"
    }

    /// B3: a user who clicked the toggle may be asked to approve the Docker
    /// Desktop install once. Satisfying Docker first with that authority leaves
    /// the ordinary install path below untouched — `ensure_docker` is
    /// idempotent, so its call inside `install()` then finds Docker ready.
    /// Every other caller of `install()` (boot recovery, the Docker watcher)
    /// keeps getting Automatic, which the gate refuses without prompting.
    async fn install_for_user(&self) -> Result<()> {
        super::docker_manager::ensure_docker_with(
            crate::elevation_gate::ElevationTrigger::UserClick,
        )
        .await?;
        self.install().await
    }

    async fn install(&self) -> Result<()> {
        // Ensure Docker is available, auto-installing if needed
        super::docker_manager::ensure_docker().await?;

        let deploy_dir_path = deploy_dir()?;
        tokio::fs::create_dir_all(&deploy_dir_path).await?;

        let compose = compose_file()?;
        let project = active_compose_project();

        // Write docker-compose.yml from embedded content (namespaced in multi-instance mode)
        tokio::fs::write(&compose, render_compose_for(active_instance_id())).await?;

        // Pull latest image
        info!(project = %project, "Pulling Filecoin Checker image");
        let output = crate::integrations::docker_manager::docker_command()
            .args([
                "compose",
                "-p",
                &project,
                "-f",
                &compose.to_string_lossy(),
                "pull",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(stderr = %stderr, "docker compose pull failed");
            anyhow::bail!(
                "Failed to pull Filecoin Checker image: {}",
                tail_lines(&stderr, 10)
            );
        }

        info!(project = %project, "Filecoin Checker install complete");
        Ok(())
    }

    async fn start(&self) -> Result<()> {
        super::docker_manager::ensure_docker().await?;
        let deploy_dir_path = deploy_dir()?;
        let compose = compose_file()?;
        if !compose.exists() {
            anyhow::bail!(
                "Filecoin Checker is not installed yet (deploy directory missing at {}) — toggle it off and on to reinstall",
                deploy_dir_path.display()
            );
        }

        let project = active_compose_project();

        // install() only runs when installed_version() is None, so an existing
        // deploy dir would otherwise pin a stale compose file forever. Refresh
        // it from the shipped content on every start.
        tokio::fs::write(&compose, render_compose_for(active_instance_id())).await?;

        info!(project = %project, "Starting Filecoin Checker containers");
        let output = crate::integrations::docker_manager::docker_command()
            .args([
                "compose",
                "-p",
                &project,
                "-f",
                &compose.to_string_lossy(),
                "up",
                "-d",
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            warn!(stderr = %stderr, "Failed to start Filecoin Checker");
            anyhow::bail!(
                "Failed to start Filecoin Checker: {}",
                tail_lines(&stderr, 10)
            );
        }

        tokio::time::sleep(tokio::time::Duration::from_secs(3)).await;
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        let compose = compose_file()?;
        if compose.exists() {
            let project = active_compose_project();
            crate::integrations::docker_manager::docker_command()
                .args([
                    "compose",
                    "-p",
                    &project,
                    "-f",
                    &compose.to_string_lossy(),
                    "stop",
                ])
                .output()?;
            info!(project = %project, "Stopped Filecoin Checker containers");
        }
        Ok(())
    }

    async fn health_check(&self) -> HealthStatus {
        if !docker_available() {
            return HealthStatus::Unhealthy("Docker not available".to_string());
        }

        let Ok(compose) = compose_file() else {
            return HealthStatus::Unhealthy(
                "Could not resolve Filecoin Checker deploy directory".to_string(),
            );
        };
        if !compose.exists() {
            return HealthStatus::Stopped;
        }

        let project = active_compose_project();
        let label_filter = format!("label=com.docker.compose.project={project}");

        // Check if container is running via docker ps
        let output = match crate::integrations::docker_manager::docker_command()
            .args(["ps", "--filter", &label_filter])
            .output()
        {
            Ok(o) => o,
            Err(_) => return HealthStatus::Unhealthy("Failed to query Docker".to_string()),
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let is_running = stdout.lines().count() > 1; // header + at least one container line

        // Even if the container exited under `restart: on-failure:3` due to retired DNS
        // NXDOMAIN, inspect logs so health_check reports the exact retired/NXDOMAIN cause
        // cleanly instead of masking it as Stopped.
        let logs_output = match crate::integrations::docker_manager::docker_command()
            .args([
                "compose",
                "-p",
                &project,
                "-f",
                &compose.to_string_lossy(),
                "logs",
                "--tail",
                "50",
            ])
            .output()
        {
            Ok(o) => o,
            Err(_) => {
                return if is_running {
                    HealthStatus::Starting
                } else {
                    HealthStatus::Stopped
                };
            }
        };

        let logs = format!(
            "{}{}",
            String::from_utf8_lossy(&logs_output.stdout),
            String::from_utf8_lossy(&logs_output.stderr)
        );

        if is_retired_upstream_error(&logs) {
            return classify_checker_logs(&logs);
        }

        if !is_running {
            return HealthStatus::Stopped;
        }

        classify_checker_logs(&logs)
    }

    async fn check_update(&self) -> Result<Option<String>> {
        Ok(None) // Docker images auto-update via pull
    }

    async fn apply_update(&self, _version: &str) -> Result<()> {
        self.install().await // re-pull latest images
    }

    fn installed_version(&self) -> Option<String> {
        if compose_file().ok().is_some_and(|p| p.exists()) {
            Some("22.3.1".to_string())
        } else {
            None
        }
    }

    fn collect_poc_data(&self) -> PocGateData {
        let compose_exists = compose_file().ok().is_some_and(|p| p.exists());
        PocGateData {
            poa: compose_exists && docker_available(),
            ..Default::default()
        }
    }

    fn requires_docker(&self) -> bool {
        true
    }
}
