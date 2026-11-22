//! 模型提供方配置（本机 `provider.toml`）的读写与校验（文档 06 / 09）。
//!
//! 客户端「凭据」页填的配置写进本机文件（权限 0600），harnessd 读取；
//! **不经 Cloudflare**，节点之间的凭据同步走文档 04 的点对点机制。
//! 环境变量 `JITA_PROVIDER_*` 优先级高于这份文件。
//!
//! 分两层：底层 `load` / `save` / `validate` 只碰数据与文件，守护进程直接用；
//! `SettingsState` 在其上包一层客户端界面状态（掩码显示、操作反馈）。

use anyhow::{Context, Result, bail};
use jita_protocol::{ProviderSettings, provider_config_path};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 读配置文件；文件不存在时返回默认值（不算错误，调用方视为「未配置」）。
pub fn load(path: &Path) -> Result<ProviderSettings> {
    if !path.exists() {
        return Ok(ProviderSettings::default());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("读取 {}", path.display()))?;
    toml::from_str::<ProviderSettings>(&text)
        .with_context(|| format!("解析 {}", path.display()))
}

/// 保存配置：目录自动创建，文件权限 0600（含密钥类内容）。
/// provider.toml 与 coordinator.toml 共用同一份落盘逻辑。
pub fn save(path: &Path, settings: &ProviderSettings) -> Result<()> {
    write_toml(path, settings)
}

fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = toml::to_string_pretty(value).context("序列化 toml")?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建配置目录 {}", parent.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("写入 {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

// ---------------------------------------------------------------- coordinator.toml

/// 本机接入 Cloudflare coordinator 的配置（文档 13 第 3 节）。
/// 留空 / 文件不存在 = 单机，使用本地仲裁。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CoordinatorSettings {
    pub url: String,
    pub pool_id: String,
    pub node_name: String,
}

impl Default for CoordinatorSettings {
    fn default() -> Self {
        Self {
            url: String::new(),
            pool_id: String::new(),
            node_name: "local".into(),
        }
    }
}

pub const COORDINATOR_CONFIG_PATH_ENV: &str = "JITA_COORDINATOR_CONFIG";
pub const COORDINATOR_URL_ENV: &str = "JITA_COORDINATOR_URL";
pub const COORDINATOR_FILENAME: &str = "coordinator.toml";

/// 与 provider.toml 同目录；可用 `JITA_COORDINATOR_CONFIG` 直接指定路径，
/// 或 `JITA_CONFIG_DIR` 改目录。
pub fn coordinator_config_path() -> PathBuf {
    if let Some(p) = std::env::var_os(COORDINATOR_CONFIG_PATH_ENV) {
        return PathBuf::from(p);
    }
    let dir = std::env::var_os("JITA_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(".config").join("jita"))
        })
        .unwrap_or_else(|| PathBuf::from("."));
    dir.join(COORDINATOR_FILENAME)
}

pub fn load_coordinator(path: &Path) -> Result<CoordinatorSettings> {
    if !path.exists() {
        return Ok(CoordinatorSettings::default());
    }
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("读取 {}", path.display()))?;
    toml::from_str(&text).with_context(|| format!("解析 {}", path.display()))
}

pub fn save_coordinator(path: &Path, settings: &CoordinatorSettings) -> Result<()> {
    write_toml(path, settings)
}

/// 生效配置：`JITA_COORDINATOR_URL` 环境变量优先于文件。
/// 返回 None 表示未配置（单机），路径完全不变。
pub fn effective_coordinator() -> Option<CoordinatorSettings> {
    let mut settings = load_coordinator(&coordinator_config_path()).unwrap_or_default();
    if let Ok(url) = std::env::var(COORDINATOR_URL_ENV) {
        if !url.trim().is_empty() {
            settings.url = url;
        }
    }
    if settings.url.trim().is_empty() {
        None
    } else {
        Some(settings)
    }
}

/// 校验必填项；关闭状态不校验（方便先清空再保存）。
pub fn validate(settings: &ProviderSettings) -> Result<()> {
    if !settings.enabled {
        return Ok(());
    }
    let url = settings.base_url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("Base URL 必须以 http:// 或 https:// 开头");
    }
    if url.contains(char::is_whitespace) {
        bail!("Base URL 不能包含空白");
    }
    if settings.model.trim().is_empty() {
        bail!("模型名不能为空");
    }
    let fallback = settings.fallback_base_url.trim();
    if !fallback.is_empty() {
        if !(fallback.starts_with("http://") || fallback.starts_with("https://")) {
            bail!("Fallback Base URL 必须以 http:// 或 https:// 开头");
        }
        if fallback.contains(char::is_whitespace) {
            bail!("Fallback Base URL 不能包含空白");
        }
    }
    Ok(())
}

/// 客户端「凭据」页的界面状态：配置数据 + 掩码显示与操作反馈。
#[derive(Clone, Debug)]
pub struct SettingsState {
    pub settings: ProviderSettings,
    /// API key 默认掩码显示
    pub show_api_key: bool,
    /// 最近一次操作反馈
    pub status: String,
    pub status_ok: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            settings: ProviderSettings::default(),
            show_api_key: false,
            status: String::new(),
            status_ok: true,
        }
    }
}

impl SettingsState {
    /// 从指定路径读配置；文件不存在时返回空配置（不算错误）。
    pub fn load(path: &Path) -> Result<Self> {
        Ok(Self {
            settings: load(path)?,
            show_api_key: false,
            status: String::new(),
            status_ok: true,
        })
    }

    /// 从默认路径（`$HOME/.config/jita/provider.toml`）载入，失败也不让界面崩。
    pub fn load_default() -> Self {
        let path = provider_config_path();
        match Self::load(&path) {
            Ok(s) => s,
            Err(e) => {
                let mut s = Self::default();
                s.note(false, format!("读取配置失败：{e}"));
                s
            }
        }
    }

    pub fn note(&mut self, ok: bool, msg: impl Into<String>) {
        self.status_ok = ok;
        self.status = msg.into();
    }

    pub fn validate(&self) -> Result<()> {
        validate(&self.settings)
    }

    /// 保存到指定路径（含校验）。
    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.validate()?;
        save(path, &self.settings)?;
        self.note(true, format!("已保存到 {}", path.display()));
        Ok(())
    }

    pub fn save_default(&mut self) {
        let path = provider_config_path();
        if let Err(e) = self.save(&path) {
            self.note(false, format!("保存失败：{e}"));
        }
    }

    /// 从 `JITA_PROVIDER_*` 环境变量填充表单（便于把现有 CI 配置搬进界面）。
    pub fn fill_from_env(&mut self) {
        let get = |k: &str| std::env::var(k).unwrap_or_default();
        self.settings.enabled = true;
        self.settings.base_url = get("JITA_PROVIDER_BASE_URL");
        self.settings.api_key = get("JITA_PROVIDER_API_KEY");
        self.settings.model = get("JITA_PROVIDER_MODEL");
        self.settings.system_prompt = get("JITA_PROVIDER_SYSTEM");
        self.settings.kickoff_prompt = get("JITA_PROVIDER_PROMPT");
        self.note(true, "已从环境变量填充，检查后点「保存」生效");
    }

    /// 本地 Ollama 预设（文档 06：MVP 用本机小模型做离线兜底）。
    pub fn apply_ollama_preset(&mut self) {
        self.settings.enabled = true;
        self.settings.base_url = "http://127.0.0.1:11434".into();
        self.settings.api_key.clear();
        self.settings.model = "qwen3.5:0.8b".into();
        if self.settings.system_prompt.is_empty() {
            self.settings.system_prompt =
                "You MUST call the write_file tool with a relative filename. Never reply with plain text."
                    .into();
        }
        if self.settings.kickoff_prompt.is_empty() {
            self.settings.kickoff_prompt =
                "Write the text hello into a.txt using the write_file tool.".into();
        }
        self.note(true, "已填入本地 Ollama · qwen3.5:0.8b 预设，点「保存」生效");
    }

    pub fn clear(&mut self) {
        self.settings = ProviderSettings::default();
        self.show_api_key = false;
        self.note(true, "已清空；保存后将回退到环境变量 / 脚本推理");
    }

    /// API key 的展示形式（永不完整显示）。
    pub fn masked_api_key(&self) -> String {
        let k = self.settings.api_key.as_str();
        if k.is_empty() {
            return "（未填写）".into();
        }
        if k.len() <= 8 {
            return format!("{}***", &k[..1]);
        }
        format!("{}…{}", &k[..3], &k[k.len() - 4..])
    }

    /// 只测端点连通性：**不发送 API key**（避免密钥出现在进程命令行里）。
    /// 任何 HTTP 响应码都算「端点可达」，连不上 / 超时才算失败。
    pub fn test_connection(&mut self) {
        let url = self.settings.base_url.trim().trim_end_matches('/');
        let endpoint = format!("{url}/v1/models");
        let result = (|| -> Result<String> {
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                bail!("先填合法的 Base URL");
            }
            let out = std::process::Command::new("curl")
                .args([
                    "-sS",
                    "-m",
                    "8",
                    "-o",
                    "/dev/null",
                    "-w",
                    "%{http_code}",
                    &endpoint,
                ])
                .output()
                .context("调用 curl 失败（本机可能没装 curl）")?;
            let code = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !out.status.success() && code.is_empty() {
                bail!(
                    "端点不可达：{}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            if code.is_empty() || code == "000" {
                bail!("端点不可达（无 HTTP 响应）");
            }
            Ok(format!("端点可达 · HTTP {code} · 未发送 API key"))
        })();
        match result {
            Ok(msg) => self.note(true, msg),
            Err(e) => self.note(false, format!("测试连接失败：{e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 本测试专用的临时目录（结束时整个删掉；绝不能动 `/tmp` 本身）。
    fn tmp_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "jita-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn settings_round_trip_and_permissions() {
        let root = tmp_dir();
        let path = root.join("provider.toml");
        let settings = ProviderSettings {
            enabled: true,
            base_url: "https://api.example.com".into(),
            api_key: "sk-secret-1234567890".into(),
            model: "gpt-4o-mini".into(),
            system_prompt: "system".into(),
            kickoff_prompt: "do it".into(),
            fallback_base_url: "http://127.0.0.1:11434".into(),
            fallback_api_key: String::new(),
            fallback_model: "qwen3.5:0.8b".into(),
            small_model: "qwen3.5:0.8b".into(),
        };
        save(&path, &settings).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "含 API key 的配置文件权限应为 0600");
        }

        let loaded = load(&path).unwrap();
        assert_eq!(loaded, settings);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_returns_default_when_file_missing() {
        let path = tmp_dir().join("nope.toml");
        assert_eq!(load(&path).unwrap(), ProviderSettings::default());
    }

    #[test]
    fn validation_rejects_bad_url_and_empty_model() {
        let mut s = ProviderSettings {
            enabled: true,
            base_url: "not-a-url".into(),
            ..Default::default()
        };
        assert!(validate(&s).is_err());
        s.base_url = "https://api.example.com".into();
        assert!(validate(&s).is_err(), "模型名为空应被拒");
        s.model = "qwen3.5:0.8b".into();
        assert!(validate(&s).is_ok());
        s.fallback_base_url = "not-a-url".into();
        assert!(validate(&s).is_err(), "fallback URL 也必须校验");
        s.fallback_base_url.clear();
        // 关闭状态不校验
        s.enabled = false;
        s.base_url.clear();
        assert!(validate(&s).is_ok());
    }

    #[test]
    fn api_key_is_never_shown_in_full() {
        let mut state = SettingsState::default();
        assert_eq!(state.masked_api_key(), "（未填写）");
        state.settings.api_key = "sk-secret-1234567890".into();
        let masked = state.masked_api_key();
        assert!(!masked.contains("secret"));
        assert!(masked.starts_with("sk-") && masked.ends_with("7890"));
    }

    #[test]
    fn ollama_preset_uses_qwen35_and_local_endpoint() {
        let mut state = SettingsState::default();
        state.apply_ollama_preset();
        assert!(state.settings.enabled);
        assert_eq!(state.settings.base_url, "http://127.0.0.1:11434");
        assert_eq!(state.settings.model, "qwen3.5:0.8b");
        assert!(state.validate().is_ok());
    }

    #[test]
    fn disabled_settings_serialize_with_serde_defaults() {
        // 旧配置文件缺字段时 serde(default) 不应报错
        let text = "enabled = false\nbase_url = \"http://127.0.0.1:11434\"\n";
        let parsed: ProviderSettings = toml::from_str(text).unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.base_url, "http://127.0.0.1:11434");
        assert!(parsed.model.is_empty());
    }
}

#[cfg(test)]
mod coordinator_config_tests {
    use super::*;

    fn tmp() -> PathBuf {
        std::env::temp_dir().join(format!(
            "jita-coord-cfg-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn coordinator_config_round_trip_and_permissions() {
        let dir = tmp();
        let path = dir.join("coordinator.toml");
        let settings = CoordinatorSettings {
            url: "https://jita-coordinator.example.workers.dev".into(),
            pool_id: "pool-abc".into(),
            node_name: "pc".into(),
        };
        save_coordinator(&path, &settings).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(load_coordinator(&path).unwrap(), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_means_single_device() {
        assert_eq!(load_coordinator(&tmp().join("nope.toml")).unwrap(), CoordinatorSettings::default());
    }
}
