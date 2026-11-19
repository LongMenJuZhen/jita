//! docs/04 环境验收：`.harness/env.toml` 解析（digest 锁定 / CPU 内存 / secrets）、
//! podman 只读根 + /tmp tmpfs + /workspace /cache 挂载、按 digest 启动、
//! `env_add_package` 改 env.toml 并重建镜像、env.toml 随 git tree 检查点同步。

use anyhow::{Context, Result};
use harness_core::{
    checkpoint::Checkpointer,
    container::ContainerSession,
    env::{EnvConfig, env_add_package},
};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ALPINE_DIGEST: &str =
    "sha256:0f49f331d9212aff11b932863be4eb01cdf962969aa86dab7d1ee21ac6f5f52b";

fn tmp_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "harness-env-{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn write_env(workspace: &Path) -> Result<EnvConfig> {
    let config = EnvConfig {
        image: "docker.io/library/alpine".into(),
        digest: ALPINE_DIGEST.into(),
        cpus: Some(1),
        memory_mb: Some(256),
        secrets: vec!["GITHUB_TOKEN".into()],
        packages: vec![],
    };
    config.save(workspace)?;
    Ok(config)
}

fn podman(args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new("podman").args(args).output()?)
}

fn extract_tree(workspace: &Path, tree: &str, target: &Path) -> Result<()> {
    std::fs::create_dir_all(target)?;
    let archive = Command::new("git")
        .args(["-C"])
        .arg(workspace)
        .args(["archive", tree])
        .output()?;
    anyhow::ensure!(archive.status.success(), "git archive 失败");
    let mut child = Command::new("tar")
        .args(["-x", "-C"])
        .arg(target)
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .as_mut()
        .context("tar stdin")?
        .write_all(&archive.stdout)?;
    anyhow::ensure!(child.wait()?.success(), "tar 解包失败");
    Ok(())
}

#[test]
fn env_toml_digest_lock_readonly_root_and_checkpoint_sync() -> Result<()> {
    let root = tmp_dir("main");
    let workspace = root.join("workspace");
    let session_dir = root.join("sessions");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&session_dir)?;
    let initial = write_env(&workspace)?;
    let session = ContainerSession::new(
        &format!("env-{}", std::process::id()),
        &workspace,
        &session_dir,
    );
    let _ = podman(&["rm", "-f", &session.name]);

    // ---- 1. 解析 ----
    let loaded = EnvConfig::load(&workspace)?;
    assert_eq!(loaded, initial);
    assert_eq!(loaded.declared_secrets(), &["GITHUB_TOKEN"]);
    assert_eq!(
        loaded.resolved_image(),
        format!("docker.io/library/alpine@{ALPINE_DIGEST}")
    );
    assert!(loaded.run_args("c", &workspace, &root.join("cache"), &session_dir)?
        .contains(&"--read-only".to_owned()));

    // ---- 2. 按 env.toml 启动容器 ----
    session.ensure()?;

    let image = podman(&[
        "inspect",
        "-f",
        "{{.Config.Image}}",
        &session.name,
    ])?;
    assert!(
        String::from_utf8_lossy(&image.stdout).contains("@sha256:"),
        "容器必须按 digest 锁定的镜像启动: {}",
        String::from_utf8_lossy(&image.stdout)
    );

    let readonly = podman(&[
        "inspect",
        "-f",
        "{{.HostConfig.ReadonlyRootfs}}",
        &session.name,
    ])?;
    assert_eq!(
        String::from_utf8_lossy(&readonly.stdout).trim(),
        "true",
        "根文件系统必须只读"
    );

    // 根不可写
    let root_write = Command::new("podman")
        .args(["exec", &session.name, "sh", "-c", "touch /root/should_fail"])
        .output()?;
    assert!(
        !root_write.status.success(),
        "只读根不允许写 /root"
    );
    assert!(
        String::from_utf8_lossy(&root_write.stderr).contains("Read-only"),
        "应为 Read-only file system: {}",
        String::from_utf8_lossy(&root_write.stderr)
    );

    // /tmp 是 tmpfs、/workspace 与 /cache 挂载可写
    for (path, expect) in [
        ("/tmp/scratch", "tmpfs"),
        ("/workspace/writable", "workspace"),
        ("/cache/writable", "cache"),
    ] {
        let out = Command::new("podman")
            .args([
                "exec",
                &session.name,
                "sh",
                "-c",
                &format!("echo ok > {path} && cat {path}"),
            ])
            .output()?;
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ok"),
            "{expect} 挂载 {path} 应可写: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 资源上限写进容器配置
    let memory = podman(&[
        "inspect",
        "-f",
        "{{.HostConfig.Memory}}",
        &session.name,
    ])?;
    assert_eq!(
        String::from_utf8_lossy(&memory.stdout).trim().parse::<u64>()?,
        256 * 1024 * 1024,
        "memory_mb=256 应生效"
    );

    // ---- 3. env_add_package：改 env.toml 并重建镜像 ----
    let change = env_add_package(&workspace, "ripgrep")?;
    assert_eq!(change.package, "ripgrep");
    assert_ne!(change.old_digest, change.new_digest, "重建后 digest 必须变化");
    let updated = EnvConfig::load(&workspace)?;
    assert!(updated.packages.contains(&"ripgrep".to_owned()));
    assert_eq!(updated.digest, change.new_digest);
    assert_eq!(updated.resolved_image(), change.new_image);
    assert!(updated.resolved_image().starts_with("sha256:"));

    // 新镜像里确实带着新增的包声明，且能用内容寻址引用启动
    let rebuilt = Command::new("podman")
        .args(["run", "--rm", &change.new_image, "cat", "/opt/jita/packages/installed.txt"])
        .output()?;
    assert!(
        rebuilt.status.success()
            && String::from_utf8_lossy(&rebuilt.stdout).contains("ripgrep"),
        "重建的镜像应包含新包声明: {}",
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    // 真实包安装：ripgrep 必须能在新镜像里直接运行（不只是写一行声明）
    let installed = Command::new("podman")
        .args(["run", "--rm", &change.new_image, "rg", "--version"])
        .output()?;
    assert!(
        installed.status.success()
            && String::from_utf8_lossy(&installed.stdout).contains("ripgrep"),
        "env_add_package 应真的装好包: {}",
        String::from_utf8_lossy(&installed.stderr)
    );

    // ---- 4. env.toml 随检查点同步 ----
    let checkpointer = Checkpointer::new(&workspace, &session_dir)?;
    let tree = checkpointer.snapshot()?;
    let restored = root.join("restored");
    extract_tree(&workspace, &tree, &restored)?;
    let synced = EnvConfig::load(&restored)?;
    assert_eq!(
        synced, updated,
        "工作区检查点还原后 env.toml 必须与当前一致（包声明 + 新 digest）"
    );
    assert!(EnvConfig::path(&restored).exists());

    session.remove();
    let _ = podman(&["rmi", &change.new_image]);
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "docs/04 环境验收通过：按 {} 启动、只读根不可写、/tmp /workspace /cache 可写、\
         memory=256MB、env_add_package 重建出 {}、env.toml 随检查点还原一致",
        &ALPINE_DIGEST[..19],
        &change.new_digest[..19]
    );
    Ok(())
}
