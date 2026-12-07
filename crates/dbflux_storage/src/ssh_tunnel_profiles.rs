use dbflux_core::{SshAuthMethod, SshTunnelConfig, SshTunnelProfile};

use crate::bootstrap::StorageRuntime;
use crate::error::StorageError;
use crate::repositories::ssh_tunnel_profiles::{SshTunnelProfileDto, SshTunnelProfileRepository};

/// Loads every SSH tunnel profile that can be used. A failed read of the list
/// is an error, because code that saves the profiles would write a partial
/// list back. A row that cannot be used is skipped and logged: saving only
/// upserts, so a skipped row keeps its stored data, and a connection that
/// references it later reports it as not found, with the log saying why.
pub fn try_load_ssh_tunnel_profiles(
    runtime: &StorageRuntime,
) -> Result<Vec<SshTunnelProfile>, StorageError> {
    let repo = runtime.ssh_tunnels();

    Ok(repo
        .all()?
        .into_iter()
        .filter_map(|dto| profile_from_dto(&repo, dto))
        .collect())
}

/// Read-only convenience for callers that never write the profiles back: a
/// failed read is logged and yields no profiles. Code that saves them must use
/// [`try_load_ssh_tunnel_profiles`].
pub fn load_ssh_tunnel_profiles(runtime: &StorageRuntime) -> Vec<SshTunnelProfile> {
    try_load_ssh_tunnel_profiles(runtime).unwrap_or_else(|error| {
        log::error!("Failed to load SSH tunnel profiles: {error}");
        Vec::new()
    })
}

fn profile_from_dto(
    repo: &SshTunnelProfileRepository,
    dto: SshTunnelProfileDto,
) -> Option<SshTunnelProfile> {
    let Ok(id) = uuid::Uuid::parse_str(&dto.id) else {
        log::warn!(
            "Skipping SSH tunnel profile '{}': its id '{}' is not a UUID",
            dto.name,
            dto.id
        );
        return None;
    };
    let Ok(port) = u16::try_from(dto.port) else {
        log::warn!(
            "Skipping SSH tunnel profile '{}' ({id}): port {} is out of range",
            dto.name,
            dto.port
        );
        return None;
    };
    let auth_method = match dto.auth_method.as_str() {
        "key" => SshAuthMethod::PrivateKey {
            key_path: key_path(repo, &dto, &id)?,
        },
        _ => SshAuthMethod::Password,
    };
    let config = SshTunnelConfig {
        host: dto.host,
        port,
        user: dto.user,
        auth_method,
        ssh_config_host: dto.ssh_config_host,
    };
    Some(SshTunnelProfile {
        id,
        name: dto.name,
        config,
        save_secret: dto.save_secret,
    })
}

/// The profile's key path, `Some(None)` when it has none. `None` when the
/// path cannot be read: the profile is skipped rather than loaded without its
/// key, which the next save would store over the real path.
fn key_path(
    repo: &SshTunnelProfileRepository,
    dto: &SshTunnelProfileDto,
    id: &uuid::Uuid,
) -> Option<Option<std::path::PathBuf>> {
    match repo.get_auth(&dto.id) {
        Ok(auth) => Some(
            auth.and_then(|auth| auth.key_path)
                .map(std::path::PathBuf::from),
        ),
        Err(error) => {
            log::warn!(
                "Skipping SSH tunnel profile '{}' ({id}): failed to read its key path: {error}",
                dto.name
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unusable_rows_are_skipped_and_the_rest_load() {
        let runtime = StorageRuntime::in_memory().expect("runtime");
        let repo = runtime.ssh_tunnels();
        let good_id = uuid::Uuid::new_v4();
        let good = SshTunnelProfileDto::new(
            good_id,
            "good".to_string(),
            "bastion.example.com".to_string(),
            2222,
            "deploy".to_string(),
        );
        let mut bad_id = SshTunnelProfileDto::new(
            uuid::Uuid::new_v4(),
            "bad-id".to_string(),
            "h".to_string(),
            22,
            "u".to_string(),
        );
        bad_id.id = "not-a-uuid".to_string();
        let bad_port = SshTunnelProfileDto::new(
            uuid::Uuid::new_v4(),
            "bad-port".to_string(),
            "h".to_string(),
            70_000,
            "u".to_string(),
        );
        for dto in [&good, &bad_id, &bad_port] {
            repo.insert(dto, None).expect("insert");
        }

        let loaded = load_ssh_tunnel_profiles(&runtime);

        assert_eq!(loaded.len(), 1, "loaded: {loaded:?}");
        assert_eq!(loaded[0].id, good_id);
        assert_eq!(loaded[0].config.port, 2222);
    }
}
