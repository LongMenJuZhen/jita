//! 「凭据」配置页的状态与本机持久化（文档 06 / 09）。
//!
//! 用户在原生客户端里填的模型提供方配置写进本机 `provider.toml`（权限 0600），
//! harnessd 启动时读取；**不经 Cloudflare**。环境变量 `JITA_PROVIDER_*` 优先级
//! 更高，方便临时覆盖或 CI 里跑验收。

use anyhow::{Context, Result, bail};
use harness_protocol::{
    ProviderSettings, provider_config_path,
};
use std::path::Path;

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
        let settings = if path.exists() {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("读取 {}", path.display()))?;
            toml::from_str::<ProviderSettings>(&text)
                .with_context(|| format!("解析 {}", path.display()))?
        } else {
            ProviderSettings::default()
        };
        Ok(Self {
            settings,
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

    /// 校验必填项（关闭状态下不校验，方便先清空再保存）。
    pub fn validate(&self) -> Result<()> {
        if !self.settings.enabled {
            return Ok(());
        }
        let url = self.settings.base_url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            bail!("Base URL 必须以 http:// 或 https:// 开头");
        }
        if url.contains(char::is_whitespace) {
            bail!("Base URL 不能包含空白");
        }
        if self.settings.model.trim().is_empty() {
            bail!("模型名不能为空");
        }
        Ok(())
    }

    /// 保存到指定路径，目录自动创建，文件权限 0600（含 API key）。
    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.validate()?;
        let text = toml::to_string_pretty(&self.settings).context("序列化 provider.toml")?;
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

    fn tmp_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "jita-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn settings_round_trip_and_permissions() {
        let path = tmp_path();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut s = SettingsState::default();
        s.settings.enabled = true;
        s.settings.base_url = "https://api.example.com".into();
        s.settings.api_key = "sk-secret-1234567890".into();
        s.settings.model = "gpt-4o-mini".into();
        s.settings.system_prompt = "system".into();
        s.settings.kickoff_prompt = "do it".into();
        s.save(&path).unwrap();
        assert!(s.status_ok);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "含 API key 的配置文件权限应为 0600");
        }

        let loaded = SettingsState::load(&path).unwrap();
        assert_eq!(loaded.settings, s.settings);
        assert_eq!(loaded.settings.api_key, "sk-secret-1234567890");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn validation_rejects_bad_url_and_empty_model() {
        let mut s = SettingsState::default();
        s.settings.enabled = true;
        s.settings.base_url = "not-a-url".into();
        assert!(s.validate().is_err());
        s.settings.base_url = "https://api.example.com".into();
        s.settings.model = String::new();
        assert!(s.validate().is_err());
        s.settings.model = "qwen3.5:0.8b".into();
        assert!(s.validate().is_ok());
        // 关闭状态不校验
        s.settings.enabled = false;
        s.settings.base_url.clear();
        assert!(s.validate().is_ok());
    }

    #[test]
    fn api_key_is_never_shown_in_full() {
        let mut s = SettingsState::default();
        assert_eq!(s.masked_api_key(), "（未填写）");
        s.settings.api_key = "sk-secret-1234567890".into();
        let masked = s.masked_api_key();
        assert!(!masked.contains("secret"));
        assert!(masked.starts_with("sk-") && masked.ends_with("7890"));
    }

    #[test]
    fn ollama_preset_uses_qwen35_and_local_endpoint() {
        let mut s = SettingsState::default();
        s.apply_ollama_preset();
        assert!(s.settings.enabled);
        assert_eq!(s.settings.base_url, "http://127.0.0.1:11434");
        assert_eq!(s.settings.model, "qwen3.5:0.8b");
        assert!(s.validate().is_ok());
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
