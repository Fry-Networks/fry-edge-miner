use crate::api::client::{ApiClient, ApiError};
use crate::api::types::{InstallationHeartbeat, MultiInstanceHeartbeat, RegistrationResponse};

/// POST /installations/{miner_key}/installations/{install_id} — upsert installation heartbeat
pub async fn register(
    client: &ApiClient,
    request: &InstallationHeartbeat,
) -> Result<RegistrationResponse, ApiError> {
    let payload =
        MultiInstanceHeartbeat::from_heartbeat(request, crate::instance::active_instance());
    register_multi(client, &payload).await
}

/// POST /installations/{miner_key}/installations/{install_id} with explicit multi-instance metadata
pub async fn register_multi(
    client: &ApiClient,
    request: &MultiInstanceHeartbeat,
) -> Result<RegistrationResponse, ApiError> {
    client
        .post(
            &format!(
                "/installations/{}/installations/{}",
                request.heartbeat.miner_key, request.heartbeat.install_id
            ),
            request,
        )
        .await
}

/// DELETE /installations/{miner_key}/installations/{install_id} — remove installation
pub async fn unregister(
    client: &ApiClient,
    miner_key: &str,
    install_id: &str,
) -> Result<(), ApiError> {
    client
        .delete(&format!(
            "/installations/{}/installations/{}",
            miner_key, install_id
        ))
        .await
}
