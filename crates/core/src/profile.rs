//! 用户 profile：只放用户真正需要配置的连接信息，不放内部常量。
//!
//! 默认路径：`<config_dir>/jita/profile.toml`（Windows 为 AppData 配置目录）。
//! 可用 `JITA_PROFILE` 直接指定文件，或用 `JITA_CONFIG_DIR` 改目录。
//! 环境变量 `JITA_COORDINATOR__URL` 等优先级高于文件。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const PROFILE_FILENAME: &str = "profile.toml";

static CONFIG_DIR_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

/// 由外壳（如 Tauri 移动端）在启动时设置配置目录。
/// 桌面端不调用时仍使用平台默认的 `<config_dir>/jita/`。
pub fn set_config_dir(dir: PathBuf) {
    let _ = CONFIG_DIR_OVERRIDE.set(dir);
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Profile {
    pub node: NodeProfile,
    pub coordinator: CoordinatorProfile,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct NodeProfile {
    pub name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CoordinatorProfile {
    pub url: String,
    /// Worker 配置了 AUTH_TOKEN 时填写；没有设置可以留空。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub token: String,
}

/// 当前 profile 文件路径。
pub fn profile_path() -> PathBuf {
    if let Some(path) = std::env::var_os("JITA_PROFILE") {
        return PathBuf::from(path);
    }
    if let Some(dir) = std::env::var_os("JITA_CONFIG_DIR") {
        return PathBuf::from(dir).join(PROFILE_FILENAME);
    }
    if let Some(dir) = CONFIG_DIR_OVERRIDE.get() {
        return dir.join(PROFILE_FILENAME);
    }
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("jita")
        .join(PROFILE_FILENAME)
}

/// 读取 profile；文件不存在时返回默认值，合并 `JITA_*` 环境变量。
pub fn load() -> Result<Profile> {
    load_from(&profile_path())
}

pub fn load_from(path: &Path) -> Result<Profile> {
    let cfg = config::Config::builder()
        .add_source(config::File::from(path.to_path_buf()).required(false))
        .add_source(config::Environment::with_prefix("JITA").separator("__"))
        .build()
        .with_context(|| format!("读取 profile {}", path.display()))?;
    cfg.try_deserialize::<Profile>()
        .with_context(|| format!("解析 profile {}", path.display()))
}

/// 写回默认 profile 文件，返回写入的路径。
pub fn save(profile: &Profile) -> Result<PathBuf> {
    let path = profile_path();
    save_to(&path, profile)?;
    Ok(path)
}

pub fn save_to(path: &Path, profile: &Profile) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录 {}", parent.display()))?;
    }
    let text = toml::to_string_pretty(profile).context("序列化 profile")?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("写入 {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("保存 {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jita-core-profile-{}-{}-{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        dir.join(PROFILE_FILENAME)
    }

    #[test]
    fn missing_file_returns_default_profile() {
        let path = temp_path("missing");
        let profile = load_from(&path).unwrap();
        assert_eq!(profile, Profile::default());
    }

    #[test]
    fn profile_round_trips_through_save_and_load() {
        let path = temp_path("roundtrip");
        let profile = Profile {
            node: NodeProfile {
                name: "my-pc".into(),
            },
            coordinator: CoordinatorProfile {
                url: "https://jita-coordinator.example.workers.dev".into(),
                token: "secret".into(),
            },
        };
        save_to(&path, &profile).unwrap();
        assert_eq!(load_from(&path).unwrap(), profile);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn empty_token_is_not_written() {
        let path = temp_path("no-token");
        let profile = Profile {
            node: NodeProfile {
                name: "my-pc".into(),
            },
            coordinator: CoordinatorProfile {
                url: "http://127.0.0.1:8787".into(),
                token: String::new(),
            },
        };
        save_to(&path, &profile).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("token"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
