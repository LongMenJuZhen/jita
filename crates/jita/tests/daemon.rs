//! 阶段 4 验收（文档 11）：`jita daemon` 真正监听 iroh，客户端用 `link` 直连：
//! `ListSessions` 返回本机扫描出的会话，带 `request_id` 的指令重发被去重。

use anyhow::{Context, Result};
use iroh::EndpointAddr;
use jita::link::{ClientCommand, CommandKind, node::ClientNode};
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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

fn start_daemon(dir: &PathBuf, home: &PathBuf) -> Result<(Child, EndpointAddr)> {
    let mut child = Command::new(bin())
        .args(["daemon", "--dir", dir.to_str().unwrap()])
        .env("HOME", home)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let stdout = child.stdout.take().context("daemon stdout")?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let info: Value = serde_json::from_str(line.trim())
        .with_context(|| format!("解析 daemon 启动行失败: {line}"))?;
    anyhow::ensure!(
        info["node"].as_str() == Some("local"),
        "单机节点名应为 local: {info}"
    );
    let addr: EndpointAddr =
        serde_json::from_value(info["endpoint_addr"].clone()).context("还原 EndpointAddr")?;
    Ok((child, addr))
}

fn stop_daemon(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn client_instructions(dir: &PathBuf, session_id: &str, request_id: &str) -> usize {
    let path = jita_core::log_path(dir, session_id);
    let Ok(replay) = jita_core::session_log::replay(&path) else {
        return 0;
    };
    replay
        .records
        .iter()
        .filter(|record| {
            record.payload.get("client_instruction").is_some()
                && record.payload["request_id"].as_str() == Some(request_id)
        })
        .count()
}

fn has_turn_stopped(dir: &PathBuf, session_id: &str) -> bool {
    let path = jita_core::log_path(dir, session_id);
    let Ok(replay) = jita_core::session_log::replay(&path) else {
        return false;
    };
    replay
        .records
        .iter()
        .any(|record| record.payload.get("turn_stopped").is_some())
}

#[tokio::test(flavor = "multi_thread")]
async fn m5_daemon_serves_list_sessions_and_deduplicates_commands() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("ws");
    let home = root.join("home");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    std::fs::create_dir_all(&home)?;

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
    // `dev script-run` 只生成日志；补上现有 GUI / 执行器约定的工作区种子，
    // 避免测试把回退路径写进真实 HOME。
    std::fs::write(dir.join("s1.workspace"), ws.display().to_string())?;

    // 2. 起 daemon 子进程，读启动行拿 EndpointAddr
    let (mut child, addr) = start_daemon(&dir, &home)?;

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
        client
            .send_command(addr.clone(), command("r1", "继续"))
            .await?,
        "新指令应被接受"
    );
    assert!(
        !client
            .send_command(addr.clone(), command("r1", "重发"))
            .await?,
        "重发不能重复执行"
    );
    // 等第一条指令真正进入会话日志，再语义化停止，确保 daemon 的 worker
    // 不会在 SendMessage 刚启动回合时被测试直接杀掉。
    let deadline = Instant::now() + Duration::from_secs(30);
    while client_instructions(&dir, "s1", "r1") == 0 {
        if Instant::now() >= deadline {
            stop_daemon(&mut child);
            anyhow::bail!("daemon 未在截止时间内执行 SendMessage");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let stop = ClientCommand {
        request_id: "r2".into(),
        session_id: "s1".into(),
        kind: CommandKind::StopTurn,
    };
    assert!(
        client.send_command(addr, stop).await?,
        "不同 requestId 应被接受"
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_turn_stopped(&dir, "s1") {
        if Instant::now() >= deadline {
            stop_daemon(&mut child);
            anyhow::bail!("StopTurn 未在截止时间内落盘");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_daemon(&mut child);
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "阶段 4 验收通过：jita daemon 真实 iroh 监听，ListSessions 返回本机会话（{} 条记录、epoch {}），\
         requestId 去重生效",
        s.last_seq, s.epoch
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn m5_daemon_executes_commands_and_dedups_across_restart() -> Result<()> {
    let root = tmp();
    let dir = root.join("sessions");
    let ws = root.join("ws");
    let home = root.join("home");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    std::fs::create_dir_all(&home)?;

    // 通过统一操作合同建会话，确保 .workspace 种子与元数据完整。
    let create = serde_json::json!({
        "request_id": "setup-create",
        "actor": { "actor": "human" },
        "op": {
            "op": "create_session",
            "title": "Daemon Restart",
            "workspace": ws.display().to_string(),
            "agent": "build",
        }
    });
    let out = Command::new(bin())
        .args(["op", &create.to_string(), "--dir", dir.to_str().unwrap()])
        .env("HOME", &home)
        .output()?;
    assert!(
        out.status.success(),
        "创建会话失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let created: Value = serde_json::from_slice(&out.stdout)?;
    let session_id = created["value"]["session"]["session_id"]
        .as_str()
        .context("create_session 缺少 session_id")?
        .to_owned();

    let send_request_id = "m5-restart-send";
    let (mut daemon1, addr1) = start_daemon(&dir, &home)?;
    let client = ClientNode::bind().await?;
    let mut send = command(send_request_id, "重启前执行一次");
    send.session_id = session_id.clone();
    assert!(
        client.send_command(addr1.clone(), send.clone()).await?,
        "首次指令应被接收"
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if client_instructions(&dir, &session_id, send_request_id) == 1 {
            break;
        }
        if Instant::now() >= deadline {
            stop_daemon(&mut daemon1);
            anyhow::bail!("daemon 未在截止时间内执行 SendMessage");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 等子进程至少写入一条它的输出记录，证明确实执行了回合，而不是只写指令。
    // UserMessage 由执行器同步写入，不能作为"子进程跑过"的证据。
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let replay = jita_core::session_log::replay(&jita_core::log_path(&dir, &session_id))?;
        if replay.records.iter().any(|record| {
            matches!(record.kind, jita_protocol::RecordKind::AssistantMessage)
                || matches!(record.kind, jita_protocol::RecordKind::ToolResult)
        }) {
            break;
        }
        if Instant::now() >= deadline {
            stop_daemon(&mut daemon1);
            anyhow::bail!("回合没有产生子进程输出记录");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 先语义化停止并等落盘，避免把仍在跑的子进程留到测试结束后。
    let stop = ClientCommand {
        request_id: "m5-restart-stop".into(),
        session_id: session_id.clone(),
        kind: CommandKind::StopTurn,
    };
    assert!(client.send_command(addr1, stop).await?);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !has_turn_stopped(&dir, &session_id) {
        if Instant::now() >= deadline {
            stop_daemon(&mut daemon1);
            anyhow::bail!("StopTurn 未在截止时间内落盘");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stop_daemon(&mut daemon1);

    // 新进程重启后重建 CommandInbox，但执行器从 ops.jsonl 载入首次结果；
    // 同一 request_id 只能有一条 SendMessage 指令落进会话日志。
    let (mut daemon2, addr2) = start_daemon(&dir, &home)?;
    assert!(
        client.send_command(addr2, send).await?,
        "重启后新收件箱会先接收，最终是否执行由持久化去重决定"
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    let count = client_instructions(&dir, &session_id, send_request_id);
    let ops = std::fs::read_to_string(dir.join("ops.jsonl")).unwrap_or_default();
    let persisted = ops
        .lines()
        .filter(|line| line.contains(send_request_id))
        .count();
    stop_daemon(&mut daemon2);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(count, 1, "重启后同一 request_id 不应重复执行");
    assert_eq!(persisted, 1, "ops.jsonl 应只记录首次结果");
    eprintln!(
        "阶段 4 重启验收通过：daemon 真正执行 SendMessage 并产生会话记录，\
         重启后同一 requestId 未重复执行"
    );
    Ok(())
}
