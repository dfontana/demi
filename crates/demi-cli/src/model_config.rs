//! Bounded user-config loading for the provider-neutral model pool.
//! This module never reads a provider credential; the caller supplies an availability boolean.
use std::{
    ffi::OsStr,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

use demi_provider::model_pool::{
    ModelPoolConfig, ModelPoolError, ModelPreset, ModelRequest, ModelSelection,
    ProviderAvailability, SessionModelRouter, ThinkingLevel,
};

const MAX_CONFIG_BYTES: usize = 64 * 1024;

/// Resolve the conventional user config path. An explicit `--model-config` path takes precedence
/// in the CLI; this helper only computes the fallback and performs no filesystem access.
pub fn default_config_path_from(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = xdg_config_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(path.join("demi").join("models.json"));
    }
    home.map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join(".config").join("demi").join("models.json"))
}

pub fn default_config_path_from_env() -> Option<PathBuf> {
    default_config_path_from(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Load user presets, construct the eligible snapshot from the supplied adapter availability,
/// then apply ephemeral session overrides. No configuration is created or rewritten.
pub fn prepare_session_router(
    explicit_path: Option<&Path>,
    availability: ProviderAvailability,
    session_default: Option<&str>,
    session_cheap: Option<&str>,
) -> Result<SessionModelRouter, ModelConfigError> {
    let path = explicit_path
        .map(Path::to_path_buf)
        .or_else(default_config_path_from_env)
        .ok_or(ModelConfigError::ConfigPathUnavailable)?;
    let bytes = read_config(&path)?;
    let config = ModelPoolConfig::from_json(&bytes)?;
    let router = config.build_router(availability)?;
    if let Some(reference) = session_default {
        router.set_session_override(ModelPreset::Default, reference)?;
    }
    if let Some(reference) = session_cheap {
        router.set_session_override(ModelPreset::Cheap, reference)?;
    }
    Ok(router)
}

pub fn select_startup_model(
    router: &SessionModelRouter,
    preset: ModelPreset,
    explicit_model: Option<&str>,
    thinking: Option<ThinkingLevel>,
    minimum_context_window: Option<u32>,
) -> Result<ModelSelection, ModelPoolError> {
    let request = ModelRequest {
        model: explicit_model.map(str::to_owned),
        thinking,
        minimum_context_window,
    };
    router.select_for_foreground_turn(preset, &request)
}

fn read_config(path: &Path) -> Result<Vec<u8>, ModelConfigError> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| ModelConfigError::ConfigUnavailable)?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_CONFIG_BYTES as u64 {
        return Err(ModelConfigError::ConfigUnavailable);
    }
    let file = File::open(path).map_err(|_| ModelConfigError::ConfigUnavailable)?;
    if !file
        .metadata()
        .map_err(|_| ModelConfigError::ConfigUnavailable)?
        .is_file()
    {
        return Err(ModelConfigError::ConfigUnavailable);
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take((MAX_CONFIG_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| ModelConfigError::ConfigUnavailable)?;
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(ModelConfigError::ConfigUnavailable);
    }
    Ok(bytes)
}

#[derive(Debug)]
pub enum ModelConfigError {
    ConfigPathUnavailable,
    ConfigUnavailable,
    ModelPool(ModelPoolError),
}

impl From<ModelPoolError> for ModelConfigError {
    fn from(error: ModelPoolError) -> Self {
        Self::ModelPool(error)
    }
}

impl std::fmt::Display for ModelConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigPathUnavailable => formatter.write_str(
                "model-pool configuration path unavailable; pass --model-config PATH or set XDG_CONFIG_HOME/HOME",
            ),
            Self::ConfigUnavailable => formatter.write_str(
                "model configuration unavailable; the selected file must be regular JSON no larger than 64 KiB and contain an eligible pool with distinct default/cheap presets",
            ),
            Self::ModelPool(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for ModelConfigError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{ffi::OsStr, fs, io::Write};

    const CONFIG: &str = r#"{
        "version": 1,
        "models": [
            {"model":"openai/model-pro","aliases":["pro"],"context_window":200000},
            {"model":"openai/model-lite","aliases":["lite"],"context_window":64000},
            {"model":"openai/model-alt","aliases":["alt"],"context_window":128000}
        ],
        "default":"pro",
        "cheap":"lite"
    }"#;

    #[test]
    fn resolves_xdg_then_home_config_paths_without_accessing_them() {
        assert_eq!(
            default_config_path_from(Some(OsStr::new("/tmp/config")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/tmp/config/demi/models.json"))
        );
        assert_eq!(
            default_config_path_from(Some(OsStr::new("relative")), Some(OsStr::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/demi/models.json"))
        );
        assert_eq!(
            default_config_path_from(None, Some(OsStr::new("relative"))),
            None
        );
    }

    #[test]
    fn session_overrides_leave_user_configuration_byte_identical_and_reset_on_reopen() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models.json");
        fs::write(&path, CONFIG).unwrap();
        let saved_bytes = fs::read(&path).unwrap();

        let router = prepare_session_router(
            Some(&path),
            ProviderAvailability {
                openai: true,
                codex: false,
            },
            Some("alt"),
            None,
        )
        .unwrap();
        assert_eq!(
            router.snapshot().saved_default.canonical_id(),
            "openai/model-pro"
        );
        assert_eq!(
            router.snapshot().effective_default.canonical_id(),
            "openai/model-alt"
        );
        assert_eq!(fs::read(&path).unwrap(), saved_bytes);

        drop(router);
        let reopened = prepare_session_router(
            Some(&path),
            ProviderAvailability {
                openai: true,
                codex: false,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            reopened.snapshot().effective_default.canonical_id(),
            "openai/model-pro"
        );
        assert!(!reopened.snapshot().default_overridden);
        assert_eq!(fs::read(&path).unwrap(), saved_bytes);
    }

    #[test]
    fn startup_selection_uses_default_or_explicit_cheap_preset_without_substitution() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models.json");
        fs::write(&path, CONFIG).unwrap();
        let router = prepare_session_router(
            Some(&path),
            ProviderAvailability {
                openai: true,
                codex: false,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            select_startup_model(&router, ModelPreset::Default, None, None, None)
                .unwrap()
                .model_id(),
            "model-pro"
        );
        assert_eq!(
            select_startup_model(&router, ModelPreset::Cheap, None, None, None)
                .unwrap()
                .model_id(),
            "model-lite"
        );
        assert!(
            select_startup_model(
                &router,
                ModelPreset::Default,
                Some("not-configured"),
                None,
                None
            )
            .is_err()
        );
        assert!(
            select_startup_model(
                &router,
                ModelPreset::Default,
                None,
                Some(ThinkingLevel::High),
                None
            )
            .is_err()
        );
        assert!(
            select_startup_model(&router, ModelPreset::Default, None, None, Some(300_000)).is_err()
        );
    }

    #[test]
    fn malformed_or_credential_bearing_config_is_rejected_without_echoing_values() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("models.json");
        fs::write(
            &path,
            r#"{"version":1,"models":[{"model":"openai/a"}],"default":"a","cheap":"openai/a","api_key":"private-test-value"}"#,
        )
        .unwrap();
        let error = prepare_session_router(
            Some(&path),
            ProviderAvailability {
                openai: true,
                codex: false,
            },
            None,
            None,
        )
        .err()
        .expect("credential-bearing unknown field must be rejected");
        assert!(!error.to_string().contains("private-test-value"));
    }

    #[test]
    fn config_reader_bounds_files_and_rejects_symlink_paths() {
        let directory = tempfile::tempdir().unwrap();
        let large = directory.path().join("large.json");
        let mut file = fs::File::create(&large).unwrap();
        file.write_all(&vec![b' '; MAX_CONFIG_BYTES + 1]).unwrap();
        assert!(matches!(
            read_config(&large),
            Err(ModelConfigError::ConfigUnavailable)
        ));

        let target = directory.path().join("target.json");
        fs::write(&target, CONFIG).unwrap();
        let link = directory.path().join("link.json");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(unix)]
        assert!(matches!(
            read_config(&link),
            Err(ModelConfigError::ConfigUnavailable)
        ));
    }
}
