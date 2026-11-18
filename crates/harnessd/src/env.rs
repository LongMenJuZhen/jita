//! docs/04「环境」：`.harness/env.toml` 解析、镜像 digest 锁定、只读根 +
//! `/workspace` `/cache` 挂载、CPU/内存上限、secrets 声明，以及
//! `env_add_package` 改 env.toml 并重建镜像。
//!
//! 环境 = 镜像 digest + 工作区。env.toml 放在工作区里（`.harness/env.toml`），
//! 因此会随 git tree 检查点同步（文档 04「改动本身在工作区里，会随检查点同步」）。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ENV_REL: &str = ".harness/env.toml";
pub const WORKSPACE_MOUNT: &str = "/workspace";
pub const CACHE_MOUNT: &str = "/cache";
pub const HARNESS_MOUNT: &str = "/harness";
pub const TMPFS_SPEC: &str = "/tmp:rw,size=64m";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct EnvConfig {
    /// 镜像名（不含 digest），或重建后的内容寻址引用 `sha256:<id>`
    pub image: String,
    /// 锁定的 registry manifest digest：`sha256:<64 hex>`（审计 + 拼引用）
    pub digest: String,
    /// CPU 上限（核）
    pub cpus: Option<u64>,
    /// 内存上限（MB）
    pub memory_mb: Option<u64>,
    /// 任务声明需要的凭据（节点只在启动容器时解密注入）
    pub secrets: Vec<String>,
    /// env_add_package 追加的包声明
    pub packages: Vec<String>,
}

impl Default for EnvConfig {
    fn default() -> Self {
        Self {
            image: "docker.io/diygod/rsshub:chromium-bundled".to_owned(),
            digest: String::new(),
            cpus: Some(2),
            memory_mb: Some(2048),
            secrets: Vec::new(),
            packages: Vec::new(),
        }
    }
}

impl EnvConfig {
    pub fn path(workspace: &Path) -> PathBuf {
        workspace.join(ENV_REL)
    }

    pub fn load(workspace: &Path) -> Result<Self> {
        let path = Self::path(workspace);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("读取 {}", path.display()))?;
        let config: EnvConfig = toml::from_str(&text).context("解析 env.toml")?;
        config.validate()?;
        Ok(config)
    }

    /// 工作区里没有 env.toml 时回落到默认容器行为（保持 M1 验收不变）。
    pub fn load_if_exists(workspace: &Path) -> Result<Option<Self>> {
        if Self::path(workspace).exists() {
            Ok(Some(Self::load(workspace)?))
        } else {
            Ok(None)
        }
    }

    pub fn save(&self, workspace: &Path) -> Result<()> {
        let path = Self::path(workspace);
        std::fs::create_dir_all(path.parent().context("env.toml 没有父目录")?)?;
        std::fs::write(&path, toml::to_string_pretty(self)?)
            .with_context(|| format!("写入 {}", path.display()))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() {
            bail!("env.toml 缺少 image");
        }
        let hex = self
            .digest
            .strip_prefix("sha256:")
            .context("env.toml 的 digest 必须是 sha256:<64 hex>（镜像按 digest 锁定）")?;
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            bail!("env.toml 的 digest 必须是 64 位 hex: {}", self.digest);
        }
        if self.cpus == Some(0) {
            bail!("cpus 必须 > 0");
        }
        if self.memory_mb == Some(0) {
            bail!("memory_mb 必须 > 0");
        }
        Ok(())
    }

    /// 按 digest 锁定的镜像引用。重建后的镜像本身就是内容寻址 ID。
    pub fn resolved_image(&self) -> String {
        if self.image.starts_with("sha256:") || self.image.contains('@') {
            self.image.clone()
        } else {
            format!("{}@{}", self.image, self.digest)
        }
    }

    pub fn declared_secrets(&self) -> &[String] {
        &self.secrets
    }

    /// 启动容器时把声明的凭据解密后注入（`--env NAME=value`）。
    /// 只注入 env.toml 声明过的键，不把整个凭据库塞进容器。
    pub fn secret_env_args(&self, values: &BTreeMap<String, String>) -> Vec<String> {
        self.secrets
            .iter()
            .filter_map(|name| {
                values
                    .get(name)
                    .map(|value| format!("--env={name}={value}"))
            })
            .collect()
    }

    /// docs/04 的 podman 启动参数：只读根 + /tmp tmpfs + 两个挂载 + 资源上限。
    pub fn run_args(
        &self,
        name: &str,
        workspace: &Path,
        cache: &Path,
        session_dir: &Path,
    ) -> Result<Vec<String>> {
        self.validate()?;
        let mut args: Vec<String> = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.into(),
            "--read-only".into(),
            "--tmpfs".into(),
            TMPFS_SPEC.into(),
            "-v".into(),
            format!("{}:{}", workspace.display(), WORKSPACE_MOUNT),
            "-v".into(),
            format!("{}:{}", cache.display(), CACHE_MOUNT),
            "-v".into(),
            format!("{}:{}", session_dir.display(), HARNESS_MOUNT),
        ];
        if let Some(cpus) = self.cpus {
            args.push(format!("--cpus={cpus}"));
        }
        if let Some(memory_mb) = self.memory_mb {
            args.push(format!("--memory={memory_mb}m"));
        }
        args.extend([
            "--entrypoint".into(),
            "sh".into(),
            self.resolved_image(),
            "-c".into(),
            // busybox sleep 不支持 "infinity"；exec 让 SIGTERM 直达 sleep，
            // 容器可被 podman rm -f 立即停止。
            "exec sleep 100000".into(),
        ]);
        Ok(args)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvChange {
    pub package: String,
    pub old_digest: String,
    pub new_digest: String,
    pub new_image: String,
}

/// docs/04：根文件系统只读，直接 `apt install` 会失败，所以用 `env_add_package`
/// 改 env.toml 并重建镜像；改动本身写在工作区里，随检查点同步。
///
/// 真实部署里 Dockerfile 用 apt/apk 安装包；本地 MVP 用一层「包声明」文件
/// 产生新的内容寻址镜像，验证「改 env.toml + 重建 + 新 digest 锁定」这条链路。
pub fn env_add_package(workspace: &Path, package: &str) -> Result<EnvChange> {
    let mut config = EnvConfig::load(workspace)?;
    if config.packages.iter().any(|p| p == package) {
        bail!("包 {package} 已在 env.toml 中");
    }
    let old_digest = config.digest.clone();
    config.packages.push(package.to_owned());

    let (new_image, new_digest) = rebuild_image(&config, package)?;
    config.image = new_image.clone();
    config.digest = new_digest.clone();
    config.save(workspace)?;

    Ok(EnvChange {
        package: package.to_owned(),
        old_digest,
        new_digest,
        new_image,
    })
}

fn rebuild_image(config: &EnvConfig, package: &str) -> Result<(String, String)> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_nanos();
    let build_dir = std::env::temp_dir().join(format!("jita-env-build-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&build_dir)?;
    // 包内容做简单转义，避免注入到 Dockerfile 的 RUN 里
    let safe: String = package
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
        .collect();
    // 真实安装包：容器根文件系统只读，直接装会失败，所以重建镜像。
    // 自动识别 apk（alpine）/ apt（debian、ubuntu 系），推理后端那层不要求 Rust。
    let dockerfile = format!(
        "FROM {base}\n\
         RUN mkdir -p /opt/jita/packages && printf '%s\\n' '{safe}' >> /opt/jita/packages/installed.txt\n\
         RUN if command -v apk >/dev/null 2>&1; then apk add --no-cache '{safe}'; elif command -v apt-get >/dev/null 2>&1; then apt-get update && apt-get install -y --no-install-recommends '{safe}' && rm -rf /var/lib/apt/lists/*; else echo 'no supported package manager' >&2; exit 1; fi\n",
        base = config.resolved_image(),
        safe = safe,
    );
    std::fs::write(build_dir.join("Dockerfile"), dockerfile)?;
    let tag = format!("localhost/jita-env:{}", &stamp.to_string()[..12.min(stamp.to_string().len())]);

    let built = Command::new("podman")
        .args(["build", "-q", "-t", &tag, "-f"])
        .arg(build_dir.join("Dockerfile"))
        .arg(&build_dir)
        .output()
        .context("podman build")?;
    if !built.status.success() {
        let _ = std::fs::remove_dir_all(&build_dir);
        bail!("重建镜像失败: {}", String::from_utf8_lossy(&built.stderr));
    }
    let inspected = Command::new("podman")
        .args(["image", "inspect", "--format", "{{.Id}}", &tag])
        .output()
        .context("podman image inspect")?;
    if !inspected.status.success() {
        let _ = std::fs::remove_dir_all(&build_dir);
        bail!("读取新镜像 ID 失败: {}", String::from_utf8_lossy(&inspected.stderr));
    }
    let id = String::from_utf8_lossy(&inspected.stdout).trim().to_owned();
    let _ = std::fs::remove_dir_all(&build_dir);
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("新镜像 ID 不是预期的 hex: {id}");
    }
    // 内容寻址引用：podman 可直接用 sha256:<id> 启动本地镜像
    let digest = format!("sha256:{id}");
    Ok((digest.clone(), digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_digest_and_resolves_image() {
        let cfg = EnvConfig {
            image: "docker.io/library/alpine".into(),
            digest: "sha256:0f49f331d9212aff11b932863be4eb01cdf962969aa86dab7d1ee21ac6f5f52b".into(),
            cpus: Some(2),
            memory_mb: Some(512),
            secrets: vec!["GITHUB_TOKEN".into()],
            packages: vec![],
        };
        cfg.validate().unwrap();
        assert_eq!(
            cfg.resolved_image(),
            "docker.io/library/alpine@sha256:0f49f331d9212aff11b932863be4eb01cdf962969aa86dab7d1ee21ac6f5f52b"
        );
        assert_eq!(cfg.declared_secrets(), &["GITHUB_TOKEN"]);
        let mut values = BTreeMap::new();
        values.insert("GITHUB_TOKEN".to_owned(), "secret".to_owned());
        values.insert("UNDECLARED".to_owned(), "nope".to_owned());
        assert_eq!(cfg.secret_env_args(&values), vec!["--env=GITHUB_TOKEN=secret"]);

        let bad = EnvConfig { digest: "latest".into(), ..cfg };
        assert!(bad.validate().is_err(), "未锁定 digest 必须被拒");
    }

    #[test]
    fn run_args_have_readonly_root_mounts_and_limits() {
        let cfg = EnvConfig {
            image: "docker.io/library/alpine".into(),
            digest: "sha256:0f49f331d9212aff11b932863be4eb01cdf962969aa86dab7d1ee21ac6f5f52b".into(),
            cpus: Some(1),
            memory_mb: Some(256),
            ..Default::default()
        };
        let args = cfg
            .run_args("c1", Path::new("/ws"), Path::new("/cache"), Path::new("/sess"))
            .unwrap();
        assert!(args.contains(&"--read-only".to_owned()));
        assert!(args.iter().any(|a| a.contains("/tmp:rw")));
        assert!(args.iter().any(|a| a == "/ws:/workspace"));
        assert!(args.iter().any(|a| a == "/cache:/cache"));
        assert!(args.contains(&"--cpus=1".to_owned()));
        assert!(args.contains(&"--memory=256m".to_owned()));
        assert!(args.iter().any(|a| a.contains("@sha256:")));
    }
}
