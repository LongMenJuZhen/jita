//! podman 容器会话（文档 01「一个会话对应一个容器」/ 04「运行时」）。
//!
//! 工具调用经 `podman exec` 在容器里执行，容器里跑一个无头 Chromium
//! （CDP 9222）供 agent 使用。容器按会话名复用，`kill -9` 掉 harnessd
//! 后重启不重建容器 —— 与真实节点上「driver 进程挂了但容器还在」一致。

use anyhow::{Context, Result, bail};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

/// 本地已有、内含真实 Chromium 的镜像（Playwright chromium_headless_shell）。
pub const CONTAINER_IMAGE: &str = "docker.io/diygod/rsshub:chromium-bundled";
const CHROME_BIN: &str = "/app/node_modules/.cache/ms-playwright/chromium_headless_shell-1228/chrome-headless-shell-linux64/chrome-headless-shell";
pub const CDP_PORT: u16 = 9222;

#[derive(Clone, Debug)]
pub struct ContainerSession {
    pub name: String,
    pub workspace: PathBuf,
    pub session_dir: PathBuf,
}

impl ContainerSession {
    pub fn new(session_id: &str, workspace: &Path, session_dir: &Path) -> Self {
        let safe: String = session_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect();
        Self {
            name: format!("jita-{safe}"),
            workspace: workspace.to_owned(),
            session_dir: session_dir.to_owned(),
        }
    }

    /// 确保容器在运行；首次启动会写出容器内需要的 CDP 工具脚本。
    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.workspace)?;
        std::fs::create_dir_all(&self.session_dir)?;
        std::fs::write(
            self.session_dir.join("cdp-tool.js"),
            include_str!("../assets/cdp-tool.js"),
        )?;
        std::fs::write(
            self.session_dir.join("app-server.js"),
            include_str!("../assets/app-server.js"),
        )?;

        // docs/04：工作区里有 .harness/env.toml 时按 digest 锁定 + 只读根 + 资源上限启动。
        if let Some(config) = crate::env::EnvConfig::load_if_exists(&self.workspace)? {
            return self.ensure_with_env(&config);
        }

        let exists = Command::new("podman")
            .args(["container", "exists", &self.name])
            .status()
            .context("podman container exists")?
            .success();
        if exists {
            let out = Command::new("podman")
                .args(["inspect", "-f", "{{.State.Running}}", &self.name])
                .output()?;
            if String::from_utf8_lossy(&out.stdout).trim() != "true" {
                let started = Command::new("podman")
                    .args(["start", &self.name])
                    .output()?;
                if !started.status.success() {
                    bail!(
                        "podman start {} 失败: {}",
                        self.name,
                        String::from_utf8_lossy(&started.stderr)
                    );
                }
            }
        } else {
            let script = format!(
                "node /harness/app-server.js >/tmp/http.log 2>&1 & \
                 {CHROME_BIN} --no-sandbox --disable-gpu \
                 --remote-debugging-port={CDP_PORT} --remote-allow-origins=* \
                 --user-data-dir=/tmp/chrome-profile about:blank >/tmp/chrome.log 2>&1 & \
                 echo $! > /tmp/chrome.pid; sleep infinity"
            );
            let run = Command::new("podman")
                .args([
                    "run",
                    "-d",
                    "--name",
                    &self.name,
                    "-v",
                    &format!("{}:/workspace", self.workspace.display()),
                    "-v",
                    &format!("{}:/harness", self.session_dir.display()),
                    "--entrypoint",
                    "sh",
                    CONTAINER_IMAGE,
                    "-c",
                    &script,
                ])
                .output()
                .context("podman run")?;
            if !run.status.success() {
                bail!(
                    "podman run {} 失败: {}",
                    self.name,
                    String::from_utf8_lossy(&run.stderr)
                );
            }
        }
        self.wait_cdp()
    }

    /// 按 env.toml 启动：只读根 + /tmp tmpfs + /workspace /cache 挂载 + 资源上限，
    /// 镜像按 digest 锁定。此模式不启动 Chromium（环境验收不需要浏览器）。
    fn ensure_with_env(&self, config: &crate::env::EnvConfig) -> Result<()> {
        let exists = Command::new("podman")
            .args(["container", "exists", &self.name])
            .status()?
            .success();
        if exists {
            let out = Command::new("podman")
                .args(["inspect", "-f", "{{.State.Running}}", &self.name])
                .output()?;
            if String::from_utf8_lossy(&out.stdout).trim() != "true" {
                let started = Command::new("podman")
                    .args(["start", &self.name])
                    .output()?;
                if !started.status.success() {
                    bail!(
                        "podman start {} 失败: {}",
                        self.name,
                        String::from_utf8_lossy(&started.stderr)
                    );
                }
            }
            return Ok(());
        }

        let cache = self
            .session_dir
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("cache");
        std::fs::create_dir_all(&cache)?;
        let args = config.run_args(&self.name, &self.workspace, &cache, &self.session_dir)?;
        let run = Command::new("podman")
            .args(&args)
            .output()
            .with_context(|| format!("podman 按 env.toml 启动 {}", self.name))?;
        if !run.status.success() {
            bail!(
                "podman 按 env.toml 启动失败: {}",
                String::from_utf8_lossy(&run.stderr)
            );
        }
        Ok(())
    }

    pub fn wait_cdp(&self) -> Result<()> {
        for _ in 0..40 {
            let ok = self
                .exec(&[
                    "sh",
                    "-c",
                    &format!("curl -sf http://127.0.0.1:{CDP_PORT}/json/version >/dev/null"),
                ])?
                .status
                .success();
            if ok {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        bail!("容器 {} 里的 Chromium CDP 未就绪", self.name)
    }

    pub fn exec(&self, args: &[&str]) -> Result<Output> {
        let mut cmd = Command::new("podman");
        cmd.arg("exec").arg(&self.name).args(args);
        Ok(cmd.output().context("podman exec")?)
    }

    pub fn exec_with_stdin(&self, args: &[&str], input: &[u8]) -> Result<Output> {
        let mut child = Command::new("podman")
            .args(["exec", "-i"])
            .arg(&self.name)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("podman exec -i")?;
        child
            .stdin
            .as_mut()
            .context("podman stdin")?
            .write_all(input)?;
        Ok(child.wait_with_output()?)
    }

    /// 在容器的 /workspace 里写文件（工具执行）。内容经 stdin 传入，避免
    /// shell 转义问题；路径作为参数传给 sh，不做字符串拼接。
    pub fn exec_write_file(&self, rel: &str, content: &str) -> Result<()> {
        if rel.starts_with('/') || rel.contains("..") {
            bail!("路径越出工作区: {rel}");
        }
        let out = self.exec_with_stdin(
            &[
                "sh",
                "-c",
                "mkdir -p \"$(dirname \"/workspace/$1\")\" && cat > \"/workspace/$1\"",
                "sh",
                rel,
            ],
            content.as_bytes(),
        )?;
        if !out.status.success() {
            bail!(
                "容器内写文件失败: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(())
    }

    pub fn remove(&self) {
        // 先 SIGKILL 再 rm，避免 `sleep` 类主进程不响应 SIGTERM 时
        // podman rm -f 白等 10 秒。
        let _ = Command::new("podman")
            .args(["kill", "-s", "KILL", &self.name])
            .status();
        let _ = Command::new("podman")
            .args(["rm", "-f", &self.name])
            .status();
    }
}
