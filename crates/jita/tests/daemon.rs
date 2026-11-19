//! 阶段 4 验收（文档 11）：`jita daemon` 真正监听 iroh，客户端用 `link` 直连：
//! `ListSessions` 返回本机扫描出的会话，带 `request_id` 的指令重发被去重。

use anyhow::{Context, Result};
use iroh::EndpointAddr;
use jita::link::{ClientCommand, CommandKind, node::ClientNode};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-daemon-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn command(id: &str, text: &str) -> ClientCommand {
    ClientCommand {
        request_id: id.into(),
        session_id: "s1".into(),
        kind: CommandKind::Message(text.into()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn m5_daemon_serves_list_sessions_and_deduplicates_commands() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("ws");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;

    // 1. 先用 dev 子命令生成一个真实会话
    let out = Command::new(bin())
        .args([
            "dev",
            "script-run",
            "--session",
            "s1",
            "--dir",
            dir.to_str().unwrap(),
            "--workspace",
            ws.to_str().unwrap(),
            "--steps",
            "3",
        ])
        .output()?;
    assert!(
        out.status.success(),
        "生成会话失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. 起 daemon 子进程，读启动行拿 EndpointAddr
    let mut child: Child = Command::new(bin())
        .args(["daemon", "--dir", dir.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let stdout = child.stdout.take().context("daemon stdout")?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let info: Value = serde_json::from_str(line.trim())
        .with_context(|| format!("解析 daemon 启动行失败: {line}"))?;
    let addr: EndpointAddr =
        serde_json::from_value(info["endpoint_addr"].clone()).context("还原 EndpointAddr")?;
    assert_eq!(info["node"], "local", "单机节点名应为 local");

    // 3. 客户端直连
    let client = ClientNode::bind().await?;
    let sessions = client.sessions(addr.clone()).await?;
    assert_eq!(sessions.len(), 1, "应看到刚才生成的会话: {sessions:?}");
    let s = &sessions[0];
    assert_eq!(s.session_id, "s1");
    assert!(s.last_seq >= 6, "3 步至少 6 条记录，实际 {}", s.last_seq);
    assert_eq!(s.driver.as_deref(), Some("local"));
    assert!(s.epoch >= 1, "epoch 应来自单机本地仲裁");

    // 4. 指令去重：同 requestId 重发，第二次必须被拒
    assert!(
        client.send_command(addr.clone(), command("r1", "继续")).await?,
        "新指令应被接受"
    );
    assert!(
        !client.send_command(addr.clone(), command("r1", "重发")).await?,
        "重发不能重复执行"
    );
    assert!(
        client.send_command(addr.clone(), command("r2", "停止")).await?,
        "不同 requestId 应被接受"
    );

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "阶段 4 验收通过：jita daemon 真实 iroh 监听，ListSessions 返回本机会话（{} 条记录、epoch {}），\
         requestId 去重生效",
        s.last_seq, s.epoch
    );
    Ok(())
}
