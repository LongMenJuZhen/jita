//! M1 新门槛（docs/07）：「不配置 Cloudflare、拔掉网线时，除云端模型外全部可用」。
//!
//! 用 `unshare --user --map-root-user --net` 把 harnessd 放进没有外部网络的
//! network namespace（真实断网），且不设置任何 Cloudflare/coordinator 环境变量；
//! 单机本地仲裁（`jita-arbiter::local`，状态存本地 SQLite）分配租约与 epoch。
//!
//! 验证：断网 + 无 Cloudflare 时 agent 循环、本地仲裁、崩溃恢复（重启不重复
//! 执行）、检查点都正常；epoch 在 harnessd 重启时 +1。

use anyhow::Result;
use jita_arbiter::local::peek_epoch;
use jita_core::session_log;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-single-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// 在隔离 netns 里跑一次命令（无外部网络）
fn offline(args: &[&str]) -> Result<std::process::Output> {
    let mut cmd = Command::new("unshare");
    cmd.args(["--user", "--map-root-user", "--net"]);
    cmd.args(args);
    // 明确不提供任何 Cloudflare / coordinator 配置
    for key in [
        "CLOUDFLARE_ACCOUNT_ID",
        "CLOUDFLARE_API_TOKEN",
        "CF_ACCOUNT_ID",
        "WRANGLER_SEND_METRICS",
        "JITA_COORDINATOR_URL",
    ] {
        cmd.env_remove(key);
    }
    Ok(cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()?)
}

#[test]
fn m1_single_device_works_without_cloudflare_or_network() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&workspace)?;
    let dir_s = dir.to_str().unwrap().to_owned();
    let ws_s = workspace.to_str().unwrap().to_owned();

    // ---- 证据 0：需要 user/net namespace 权限；无权限时明确跳过并说明 ----
    let ns_ok = Command::new("unshare")
        .args(["--user", "--map-root-user", "--net", "true"])
        .output()?;
    if !ns_ok.status.success() {
        eprintln!(
            "skip: 无 user/net namespace 权限（unshare 不可用），M1 单机断网门槛未运行：{}",
            String::from_utf8_lossy(&ns_ok.stderr).trim()
        );
        return Ok(());
    }

    // ---- 证据 1：netns 里确实没有外部网络（拔网线）----
    let probe = offline(&[
        "sh",
        "-c",
        "curl -sf --max-time 3 https://example.com >/dev/null 2>&1 && echo ONLINE || echo OFFLINE",
    ])?;
    assert_eq!(
        String::from_utf8_lossy(&probe.stdout).trim(),
        "OFFLINE",
        "netns 必须真的没有外部网络"
    );

    // ---- 证据 2：断网 + 无 Cloudflare 时，单机 agent 循环跑通 ----
    let mut args: Vec<String> = vec![bin().to_owned(), "dev".into(), "script-run".into()];
    args.extend([
        "--session".into(), "s1".into(),
        "--dir".into(), dir_s.clone(),
        "--workspace".into(), ws_s.clone(),
        "--steps".into(), "5".into(),
    ]);
    let first = offline(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>())?;
    assert!(
        first.status.success(),
        "断网单机跑失败: {}",
        String::from_utf8_lossy(&first.stderr)
    );

    let log_path = dir.join("s1.hlog");
    let rp = session_log::replay(&log_path)?;
    assert!(rp.truncated_at.is_none());
    assert!(rp.records.len() >= 10, "5 个步骤应有意图+完成记录");
    let epoch1 = rp.records.last().unwrap().epoch;
    assert!(epoch1 >= 1, "epoch 应来自内置本地仲裁，不是旧的 0");
    let db = dir.join("arbiter.db");
    assert!(db.exists(), "单机仲裁状态应存本地 SQLite");
    assert_eq!(peek_epoch(&db, "s1")?, epoch1, "SQLite 里的 epoch 与日志一致");

    // ---- 证据 3：重启（模拟崩溃恢复）不重复执行，epoch 重启 +1 ----
    let second = offline(&args.iter().map(|s| s.as_str()).collect::<Vec<_>>())?;
    assert!(
        second.status.success(),
        "重启失败: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let rp2 = session_log::replay(&log_path)?;
    assert_eq!(
        rp2.records.len(),
        rp.records.len(),
        "重启不应重复执行已完成的步骤"
    );
    assert_eq!(peek_epoch(&db, "s1")?, epoch1 + 1, "harnessd 重启 epoch 应 +1");
    // 本地仲裁状态在 netns 外也能读（同一份 SQLite）
    let mut arbiter = jita_arbiter::local::LocalArbiter::open(&db, "local")?;
    let lease = arbiter.lease("s1")?;
    assert_eq!(lease.holder_node, "local", "单机租约永远归本机");

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "M1 单机门槛通过：断网 netns + 无 Cloudflare，agent 跑通、本地 SQLite 仲裁 epoch={}（重启 +1）、重启不重复执行。",
        epoch1
    );
    Ok(())
}
