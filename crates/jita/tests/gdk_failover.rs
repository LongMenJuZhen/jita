//! 验证文档 01 的关键性质：agent 循环基于 goose-agent 状态机，每步都从
//! 持久化会话重新读状态，另一台机器（这里是重启后的进程）拿到同一份日志
//! 就能从同一个位置接着走。
//!
//! 与 `failover.rs` 同一套门槛，但走的是 `harnessd gdk-run`（真实 GDK
//! `StateMachine::run` + `SessionLoader`/`EffectHandler`/`ToolProvider`）：
//! 100 次 SIGKILL 后不重复执行、不丢已提交记录。

use anyhow::{Context, Result};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn delay_ms(i: u64) -> u64 {
    let x = i
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((x >> 33) % 8) + 1
}

fn replay(dir: &str, session: &str) -> Result<Value> {
    let out = Command::new(bin())
        .args(["dev", "replay", "--session", session, "--dir", dir])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "replay failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

#[test]
fn m0_gdk_state_machine_survives_100_kills() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "jita-gdk-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir: PathBuf = root.join("sessions");
    let ws: PathBuf = root.join("workspace");
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&ws)?;
    let dir_s = dir.to_str().unwrap().to_owned();
    let ws_s = ws.to_str().unwrap().to_owned();
    let session = "g1";
    let steps = 600usize;
    let steps_s = steps.to_string();

    let mut killed = 0usize;
    let mut torn_tails = 0usize;

    for i in 0..100u64 {
        let mut child = Command::new(bin())
            .args([
                "dev", "agent-run",
                "--session",
                session,
                "--dir",
                &dir_s,
                "--workspace",
                &ws_s,
                "--steps",
                &steps_s,
                "--step-delay-ms",
                "1",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(delay_ms(i)));
        if child.try_wait()?.is_none() {
            child.kill()?; // SIGKILL
            killed += 1;
        }
        child.wait()?;

        // 进程可能在打开会话日志之前就被 kill（还没提交任何记录）：此时
        // 日志文件尚不存在，等价于空日志，继续下一次重启。
        if !dir.join(format!("{session}.hlog")).exists() {
            continue;
        }
        let v = replay(&dir_s, session)?;
        assert_eq!(v["chain_valid"], true, "kill #{i}: 日志链损坏");
        if !v["truncated_at"].is_null() {
            torn_tails += 1;
        }
    }

    // 最后一次不打断，让状态机跑完
    let out = Command::new(bin())
        .args([
            "dev", "agent-run",
            "--session",
            session,
            "--dir",
            &dir_s,
            "--workspace",
            &ws_s,
            "--steps",
            &steps_s,
            "--step-delay-ms",
            "0",
        ])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "final gdk-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let v = replay(&dir_s, session)?;
    // 1 条 kickoff + 每步 4 条（工具请求 / 意图 / 结果 / 工具响应）
    let expected = 1 + 4 * steps;
    assert_eq!(
        v["records"].as_u64().unwrap() as usize,
        expected,
        "GDK 日志记录数应为 {expected}（不丢已提交记录 + 不重复执行）；摘要 records={}",
        v["records"]
    );
    assert_eq!(v["final_seq"].as_u64().unwrap() as usize, expected);
    assert!(v["truncated_at"].is_null());

    let intents = v["intents"].as_object().context("intents")?;
    let results = v["results"].as_object().context("results")?;
    assert_eq!(intents.len(), steps, "意图记录数不等于步骤数");
    assert_eq!(results.len(), steps, "完成记录数不等于步骤数");
    for step in 0..steps {
        let key = format!("call-{step}");
        assert_eq!(
            intents.get(&key).and_then(Value::as_u64),
            Some(1),
            "{key} 的意图记录不唯一（重复执行）"
        );
        assert_eq!(
            results.get(&key).and_then(Value::as_u64),
            Some(1),
            "{key} 的完成记录不唯一（重复执行）"
        );
        let content = std::fs::read_to_string(ws.join(format!("gdk-step-{step}.txt")))
            .with_context(|| format!("gdk-step-{step}.txt 缺失"))?;
        assert_eq!(content, format!("gdk step {step}\n"));
    }

    // 每个工具调用最多物理执行 2 次（正常 1 次 + 被打断后重做 1 次）
    let effects = std::fs::read_to_string(ws.join("effects.log"))?;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for line in effects.lines() {
        if let Some(key) = line.split_whitespace().next() {
            *counts.entry(key.to_owned()).or_default() += 1;
        }
    }
    for (key, n) in &counts {
        assert!(*n <= 2, "{key} 被物理执行了 {n} 次，超过最多重做一次");
    }

    eprintln!(
        "GDK 接管验收通过：SIGKILL {killed}/100 次，残缺尾部 {torn_tails} 次，\
         最终 {expected} 条记录 / {steps} 个工具调用，各 1 意图 + 1 完成，\
         物理重做 {} 次",
        counts.values().filter(|n| **n > 1).count()
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
