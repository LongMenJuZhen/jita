//! M0 门槛（文档 00「可靠」）：工具卡死/失联不能拖住整个会话。
//!
//! 用真实手段注入卡死：脚本推理的第一步调用 `shell` 执行 `sleep 3600`，
//! 把工具截止时间配成 600ms。断言会话在截止时间附近继续，日志里有意图
//! 和结构化 timeout 完成记录，后续步骤正常结束；另有一个取消令牌测试。

use anyhow::{Context, Result};
use jita_protocol::RecordKind;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-m0-deadline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn cfg(dir: &PathBuf, workspace: &PathBuf, steps: usize) -> jita_session::M0Config {
    jita_session::M0Config {
        dir: dir.clone(),
        session_id: "m0-deadline".into(),
        workspace: workspace.clone(),
        steps,
        step_delay_ms: 0,
        checkpoints: false,
        container: false,
        browser: false,
        browser_seed: None,
        provider: false,
    }
}

fn replay(dir: &PathBuf) -> Result<Value> {
    let rp = jita_core::session_log::replay(&jita_core::log_path(dir, "m0-deadline"))?;
    Ok(serde_json::json!({
        "records": rp.records.iter().map(|r| serde_json::json!({
            "kind": r.kind,
            "intent_key": r.intent_key,
            "payload": r.payload,
        })).collect::<Vec<_>>(),
    }))
}

#[test]
fn m0_stuck_tool_returns_structured_timeout() -> Result<()> {
    let _guard = ENV_LOCK.lock().unwrap();
    let root = tmp();
    let dir = root.join("sessions");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&workspace)?;
    // 第一步真实卡住：shell 不带自己的 timeout，只有外层 JITA_TOOL_TIMEOUT_MS。
    // 这是界面里的真实情形；外层截止必须传到 shell，否则 sleep 会成为孤儿进程。
    // 单测进程内串行修改环境变量；用 unsafe 块明确这是测试内的全局状态。
    unsafe {
        std::env::set_var("JITA_SCRIPTED_TOOL", "shell");
        std::env::set_var("JITA_SCRIPTED_ARGS", r#"{"command":"sleep 3617"}"#);
        std::env::set_var("JITA_TOOL_TIMEOUT_MS", "600");
    }

    let started = Instant::now();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let report = runtime.block_on(jita_session::gdk::run_gdk(&cfg(&dir, &workspace, 2)));
    unsafe {
        std::env::remove_var("JITA_SCRIPTED_TOOL");
        std::env::remove_var("JITA_SCRIPTED_ARGS");
        std::env::remove_var("JITA_TOOL_TIMEOUT_MS");
    }
    assert_no_process("sleep 3617");
    let elapsed = started.elapsed();
    let report = report.context("卡死工具不应让会话失败")?;
    runtime.shutdown_timeout(Duration::from_secs(2));

    assert!(
        elapsed < Duration::from_secs(5),
        "卡死工具没有在截止时间附近返回：{elapsed:?}"
    );
    assert_eq!(report.tool_calls, 2, "超时后会话应继续执行后续步骤");
    assert_eq!(
        std::fs::read_to_string(workspace.join("gdk-step-1.txt"))?,
        "gdk step 1\n",
        "后续步骤没有正常结束"
    );

    let log = replay(&dir)?;
    let records = log["records"].as_array().unwrap();
    let intent = records
        .iter()
        .find(|r| {
            r["intent_key"] == "call-0" && r["kind"] == serde_json::json!(RecordKind::ToolIntent)
        })
        .context("call-0 缺少意图记录")?;
    assert_eq!(intent["payload"]["tool"], "shell");
    let result = records
        .iter()
        .find(|r| {
            r["intent_key"] == "call-0" && r["kind"] == serde_json::json!(RecordKind::ToolResult)
        })
        .context("call-0 缺少完成记录（超时也必须先写完成记录）")?;
    let error = &result["payload"]["result"]["error"];
    assert_eq!(
        error["kind"], "timeout",
        "完成记录缺少结构化 timeout：{result}"
    );
    assert_eq!(error["tool"], "shell");
    assert!(error["after_ms"].as_u64().unwrap() >= 500);
    assert!(error["hint"].as_str().unwrap().contains("工具不可用"));

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn m0_cancelled_tool_returns_structured_cancelled() -> Result<()> {
    let _guard = ENV_LOCK.lock().unwrap();
    let root = tmp();
    let dir = root.join("sessions");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&workspace)?;
    let log_file = jita_core::log_path(&dir, "m0-deadline");
    // 外层截止很长，保证是「取消」不是「超时」；取消时必须当场杀掉 shell 进程组。
    unsafe {
        std::env::set_var("JITA_SCRIPTED_TOOL", "shell");
        std::env::set_var(
            "JITA_SCRIPTED_ARGS",
            r#"{"command":"sleep 3618","timeout_ms":60000}"#,
        );
    }

    let token = jita_session::gdk::new_cancel_token();
    let cancel = token.clone();
    let run_cfg = cfg(&dir, &workspace, 2);
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let report = runtime.block_on(jita_session::gdk::run_gdk_with_cancel(&run_cfg, cancel));
        // 取消时 shell 进程组已被杀掉，阻塞线程随即返回。
        runtime.shutdown_timeout(Duration::from_millis(20));
        let _ = tx.send(report.map(|_| ()));
    });

    // 等到 call-0 的意图落盘，说明工具真的开始执行了，再停止回合。
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(3) {
            panic!("等待工具意图落盘超时");
        }
        if let Ok(rp) = jita_core::session_log::replay(&log_file) {
            if rp.records.iter().any(|r| {
                r.kind == RecordKind::ToolIntent && r.intent_key.as_deref() == Some("call-0")
            }) {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    token.cancel();
    let result = rx
        .recv_timeout(Duration::from_secs(5))
        .context("取消后会话没有及时结束")?;
    assert_no_process("sleep 3618");
    unsafe {
        std::env::remove_var("JITA_SCRIPTED_TOOL");
        std::env::remove_var("JITA_SCRIPTED_ARGS");
    }
    result?;
    handle.join().ok();

    let log = replay(&dir)?;
    let records = log["records"].as_array().unwrap();
    let result = records
        .iter()
        .find(|r| {
            r["intent_key"] == "call-0" && r["kind"] == serde_json::json!(RecordKind::ToolResult)
        })
        .context("call-0 缺少取消完成记录")?;
    assert_eq!(
        result["payload"]["result"]["error"]["kind"], "cancelled",
        "取消应返回结构化 cancelled：{result}"
    );

    // 等卡住的阻塞线程按 shell 自己的 1s 截止清理子进程，避免留下 sleep。
    std::thread::sleep(Duration::from_millis(1200));
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 断言没有命令行等于 `cmdline` 的残留进程（给 kill 留 1 秒收尾）。
fn assert_no_process(cmdline: &str) {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let alive = std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::read(e.path().join("cmdline")).ok())
            .any(|raw| {
                let joined: Vec<String> = raw
                    .split(|b| *b == 0)
                    .filter(|p| !p.is_empty())
                    .map(|p| String::from_utf8_lossy(p).into_owned())
                    .collect();
                joined.join(" ") == cmdline
            });
        if !alive {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "工具截止/取消后残留孤儿进程：{cmdline}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
