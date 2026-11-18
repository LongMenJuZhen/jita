//! 浏览器状态（文档 03）。
//!
//! - 每个会话的容器里跑一个无头 Chromium，agent 用 CDP 控制。
//! - 每个检查点经 CDP 导出 cookie / 各 origin 的 localStorage / 标签页 URL，
//!   不复制 Chromium 用户目录（带锁的 SQLite/LevelDB 无法在运行中一致拷出）。
//! - 状态文件用池密钥经 age 加密，存在会话目录里；**不进工作区、不进 git 快照**。
//! - 会话日志里只记它的 hash `B`，和 `workspace = T` 写在同一个批次里。
//! - 内容没变（hash 相同）就不写新文件。
//! - 接管时解密状态文件，经 CDP 导入到新 Chromium，不用重新登录。
//!
//! 注：IndexedDB 没有对应的 CDP 导出 API，本实现覆盖 cookie / localStorage /
//! 标签页（文档 03 表格里「登录状态」的前两项与标签页）。

use age::secrecy::SecretString;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::container::{CDP_PORT, ContainerSession};

/// 手工配置的池密钥（M4 之前没有 DEK，文档 03）。
pub const DEFAULT_POOL_KEY: &str = "jita-m1-pool-key";

pub struct BrowserManager {
    pub container: ContainerSession,
    /// 加密状态文件目录（会话目录下，不进工作区 / git 快照）
    pub state_dir: PathBuf,
    pub pool_key: String,
}

impl BrowserManager {
    pub fn new(container: ContainerSession, session_dir: &Path, pool_key: &str) -> Result<Self> {
        let state_dir = session_dir.join("browser-state");
        std::fs::create_dir_all(&state_dir)?;
        Ok(Self {
            container,
            state_dir,
            pool_key: pool_key.to_owned(),
        })
    }

    /// 经真实 CDP 导出状态（原始 JSON，含 Chromium 补充的元数据）。
    pub fn export_raw(&self) -> Result<Value> {
        let port = CDP_PORT.to_string();
        let out = self.container.exec(&[
            "node",
            "/harness/cdp-tool.js",
            "export",
            "--port",
            &port,
        ])?;
        if !out.status.success() {
            bail!("CDP 导出失败: {}", String::from_utf8_lossy(&out.stderr));
        }
        serde_json::from_slice(&out.stdout).context("解析 CDP 导出结果")
    }

    /// IndexedDB 的 `getAllKeys/getAll` 顺序由底层实现决定，导入后可能与导出前
    /// 不同；按 key 规范化，保证「内容没变 hash 就不变」。
    fn canonical_indexeddb(value: &Value) -> Value {
        let mut origins = Map::new();
        if let Some(obj) = value.as_object() {
            for (origin, dbs) in obj {
                let mut dbs_out = Map::new();
                if let Some(dbs_obj) = dbs.as_object() {
                    for (db_name, info) in dbs_obj {
                        let mut info_out = Map::new();
                        if let Some(version) = info.get("version") {
                            info_out.insert("version".to_owned(), version.clone());
                        }
                        let mut stores_out = Map::new();
                        if let Some(stores) = info.get("stores").and_then(Value::as_object) {
                            for (store, entries) in stores {
                                let mut rows = entries.as_array().cloned().unwrap_or_default();
                                rows.sort_by(|a, b| {
                                    let ka = a.get(0).and_then(Value::as_str).unwrap_or("");
                                    let kb = b.get(0).and_then(Value::as_str).unwrap_or("");
                                    ka.cmp(kb)
                                });
                                stores_out.insert(store.clone(), Value::Array(rows));
                            }
                        }
                        info_out.insert("stores".to_owned(), Value::Object(stores_out));
                        dbs_out.insert(db_name.clone(), Value::Object(info_out));
                    }
                }
                origins.insert(origin.clone(), Value::Object(dbs_out));
            }
        }
        Value::Object(origins)
    }

    /// 规范化：去掉 Chromium 补充的元数据字段，只保留登录状态本身，
    /// 保证「内容没变 hash 就不变」且导入后导出能得到同一个 B。
    pub fn normalize(raw: &Value) -> Value {
        let empty = Vec::new();
        let cookies: Vec<Value> = raw
            .get("cookies")
            .and_then(Value::as_array)
            .unwrap_or(&empty)
            .iter()
            .map(|c| {
                let mut m = Map::new();
                for k in [
                    "name", "value", "domain", "path", "httpOnly", "secure", "session",
                    "sameSite", "expires",
                ] {
                    if let Some(v) = c.get(k) {
                        m.insert(k.to_owned(), v.clone());
                    }
                }
                Value::Object(m)
            })
            .collect();
        let storage = raw
            .get("storage")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        // docs/03：登录状态还包括 IndexedDB；CDP 无导出 API，由容器内
        // 页面内异步 JS 枚举后随状态一起导出/导入。
        let indexeddb = raw
            .get("indexeddb")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        // screencast 只取稳定的可用性/尺寸元数据（不含易变的帧字节），
        // 保证「内容没变 hash 就不变」；实际 PNG 帧由独立 screencast 模式串流。
        let screencast = raw
            .get("screencast")
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new()));
        let mut tabs: Vec<Value> = raw
            .get("tabs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        tabs.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        Value::Object(Map::from_iter([
            ("version".to_owned(), Value::from(1)),
            ("cookies".to_owned(), Value::Array(cookies)),
            ("storage".to_owned(), storage),
            ("indexeddb".to_owned(), Self::canonical_indexeddb(&indexeddb)),
            ("screencast".to_owned(), screencast),
            ("tabs".to_owned(), Value::Array(tabs)),
        ]))
    }

    pub fn hash(state: &Value) -> Result<String> {
        let bytes = serde_json::to_vec(state)?;
        let digest = Sha256::digest(&bytes);
        Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// 打检查点：导出 → 规范化 → hash B → age 加密写文件 → 返回 B。
    pub fn checkpoint(&self) -> Result<String> {
        let raw = self.export_raw()?;
        let b = Self::hash(&Self::normalize(&raw))?;
        let path = self.state_dir.join(format!("{b}.age"));
        if !path.exists() {
            // 存原始导出（含元数据），导入时最可靠；日志里只记规范化后的 B。
            let encrypted = self.encrypt(&serde_json::to_vec(&raw)?)?;
            std::fs::write(&path, encrypted)?;
        }
        Ok(b)
    }

    /// 读回加密状态文件并解密（校验用，不导入）。
    pub fn read_encrypted(&self, b: &str) -> Result<Value> {
        let path = self.state_dir.join(format!("{b}.age"));
        let encrypted = std::fs::read(&path)
            .with_context(|| format!("缺少浏览器状态文件 {}", path.display()))?;
        let plain = self.decrypt(&encrypted)?;
        serde_json::from_slice(&plain).context("解析解密后的浏览器状态")
    }

    /// 经 CDP 把状态导入容器里的 Chromium（明文只经 stdin，不落盘）。
    pub fn import(&self, state: &Value) -> Result<()> {
        let bytes = serde_json::to_vec(state)?;
        let port = CDP_PORT.to_string();
        let out = self.container.exec_with_stdin(
            &[
                "node",
                "/harness/cdp-tool.js",
                "import",
                "--port",
                &port,
                "--file",
                "-",
            ],
            &bytes,
        )?;
        if !out.status.success() {
            bail!("CDP 导入失败: {}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(())
    }

    /// 接管：解密 <B>.age 并导入到（新的）Chromium，登录状态不用重登。
    pub fn restore(&self, b: &str) -> Result<Value> {
        let raw = self.read_encrypted(b)?;
        self.import(&raw)?;
        Ok(raw)
    }

    /// 当前浏览器登录状态是否与检查点 B 一致。
    pub fn verify(&self, b: &str) -> Result<bool> {
        let raw = self.export_raw()?;
        Ok(Self::hash(&Self::normalize(&raw))? == b)
    }

    /// 登录状态摘要，供验收测试核对（cookie / localStorage / 标签页）。
    pub fn summary(state: &Value) -> Value {
        let n = Self::normalize(state);
        Value::Object(Map::from_iter([
            ("cookies".to_owned(), Value::from(n["cookies"].as_array().map_or(0, Vec::len))),
            (
                "storage_origins".to_owned(),
                Value::from(n["storage"].as_object().map_or(0, Map::len)),
            ),
            (
                "indexeddb_origins".to_owned(),
                Value::from(n["indexeddb"].as_object().map_or(0, Map::len)),
            ),
            ("screencast".to_owned(), n["screencast"].clone()),
            ("tabs".to_owned(), Value::from(n["tabs"].as_array().map_or(0, Vec::len))),
            ("cookies_plain".to_owned(), n["cookies"].clone()),
            ("storage_plain".to_owned(), n["storage"].clone()),
            ("indexeddb_plain".to_owned(), n["indexeddb"].clone()),
            ("tabs_plain".to_owned(), n["tabs"].clone()),
        ]))
    }

    fn encrypt(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let passphrase = SecretString::from(self.pool_key.clone());
        let encryptor = age::Encryptor::with_user_passphrase(passphrase);
        let mut encrypted = Vec::new();
        let mut writer = encryptor.wrap_output(&mut encrypted)?;
        writer.write_all(plain)?;
        writer.finish()?;
        Ok(encrypted)
    }

    fn decrypt(&self, encrypted: &[u8]) -> Result<Vec<u8>> {
        let decryptor = age::Decryptor::new(encrypted)?;
        let passphrase = SecretString::from(self.pool_key.clone());
        let identity = age::scrypt::Identity::new(passphrase);
        let mut reader = decryptor.decrypt(std::iter::once(&identity as _))?;
        let mut plain = Vec::new();
        reader.read_to_end(&mut plain)?;
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_is_stable_and_drops_chrome_metadata() {
        let raw = serde_json::json!({
            "version": 1,
            "cookies": [
                {"name":"a","value":"1","domain":"x","path":"/","size":9,"priority":"Medium","sourcePort":80},
                {"name":"b","value":"2","domain":"x","path":"/","size":9}
            ],
            "storage": {"http://x": {"k":"v"}},
            "tabs": ["http://x/b", "about:blank"]
        });
        let a = BrowserManager::normalize(&raw);
        let b = BrowserManager::normalize(&raw);
        assert_eq!(BrowserManager::hash(&a).unwrap(), BrowserManager::hash(&b).unwrap());
        assert!(a["cookies"][0].get("size").is_none(), "元数据不应进入 hash");
        assert_eq!(a["tabs"], serde_json::json!(["about:blank", "http://x/b"]));
    }

    #[test]
    fn age_roundtrip_with_pool_key() {
        // 直接验证 age 加解密（不依赖容器）
        let passphrase = SecretString::from(DEFAULT_POOL_KEY.to_owned());
        let encryptor = age::Encryptor::with_user_passphrase(passphrase.clone());
        let mut encrypted = Vec::new();
        let mut w = encryptor.wrap_output(&mut encrypted).unwrap();
        w.write_all(b"cookie=secret").unwrap();
        w.finish().unwrap();
        let d = age::Decryptor::new(&encrypted[..]).unwrap();
        let id = age::scrypt::Identity::new(passphrase);
        let mut r = d.decrypt(std::iter::once(&id as _)).unwrap();
        let mut plain = Vec::new();
        r.read_to_end(&mut plain).unwrap();
        assert_eq!(plain, b"cookie=secret");
    }
}
