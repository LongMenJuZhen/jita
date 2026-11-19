//! M0 验收门槛（docs/07-milestones.md）：
//! 「随机 `kill -9` 100 次，不重复执行，不丢已提交记录」。
//!
//! 用真实子进程 + `Child::kill()`（Unix 上即 SIGKILL）反复打断 M0 循环，
//! 每次重启都从同一份会话日志恢复，最后核对：
//!   - 每个步骤恰好 1 条意图 + 1 条完成记录（不重复执行）；
//!   - 日志链完整、seq 连续、无残缺帧（不丢已提交记录）；
//!   - 工作区文件内容正确；
//!   - 每次 kill 后日志链都依然有效。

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
    ((x >> 33) % 26) + 1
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
fn m0_kill_9_one_hundred_times() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "harness-m0-{}-{}",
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
    let session = "s1";
    // 任务足够长，保证 100 次迭代里进程都还在跑（否则 kill 落在已退出的进程上）。
    let steps = 800usize;
    let steps_s = steps.to_string();

    let mut killed = 0usize;
    let mut torn_tails = 0usize;
    let mut max_records_seen = 0usize;

    for i in 0..100u64 {
        let mut child = Command::new(bin())
            .args([
                "dev", "script-run",
                "--session",
                session,
                "--dir",
                &dir_s,
                "--workspace",
                &ws_s,
                "--steps",
                &steps_s,
                "--step-delay-ms",
                "2",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(delay_ms(i)));
        if child.try_wait()?.is_none() {
            // Unix: SIGKILL，等价于 kill -9
            child.kill()?;
            killed += 1;
        }
        child.wait()?;

        // 进程可能在打开会话日志之前就被 kill（还没提交任何记录）：此时
        // 日志文件尚不存在，等价于空日志，不丢已提交记录，继续下一次重启。
        if !dir.join(format!("{session}.hlog")).exists() {
            continue;
        }
        let v = replay(&dir_s, session)?;
        assert_eq!(v["chain_valid"], true, "kill #{i}: 日志链损坏");
        if !v["truncated_at"].is_null() {
            torn_tails += 1;
        }
        max_records_seen = max_records_seen.max(v["records"].as_u64().unwrap() as usize);
    }

    // 最后一次不打断，让会话跑完
    let out = Command::new(bin())
        .args([
            "dev", "script-run",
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
        "final run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let v = replay(&dir_s, session)?;
    let records = v["records"].as_u64().unwrap() as usize;
    let expected = 2 * steps; // 每步恰好一条意图 + 一条完成记录
    assert_eq!(
        records, expected,
        "记录数应为 {expected}（不丢已提交记录 + 不重复执行），实际 {records}；摘要={v}"
    );
    assert_eq!(v["final_seq"].as_u64().unwrap() as usize, expected);
    assert!(v["truncated_at"].is_null(), "最终日志不应有残缺帧");
    assert_eq!(v["chain_valid"], true);

    let intents = v["intents"].as_object().context("intents")?;
    let results = v["results"].as_object().context("results")?;
    assert_eq!(intents.len(), steps, "意图记录数不等于步骤数");
    assert_eq!(results.len(), steps, "完成记录数不等于步骤数");
    for step in 0..steps {
        let key = format!("step-{step}");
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
        let content = std::fs::read_to_string(ws.join(format!("step-{step}.txt")))
            .with_context(|| format!("step-{step}.txt 缺失"))?;
        assert_eq!(content, format!("step {step} content\n"));
    }

    // 物理执行次数：正常 1 次；若恰好在工具执行中被 kill，允许重做 1 次（文档 02「最多重做一个工具调用」）
    let effects = std::fs::read_to_string(ws.join("effects.log"))?;
    let mut counts: std::collections::BTreeMap<String, usize> = Default::default();
    for line in effects.lines() {
        if let Some(key) = line.split_whitespace().next() {
            *counts.entry(key.to_owned()).or_default() += 1;
        }
    }
    for (key, n) in &counts {
        assert!(
            *n <= 2,
            "{key} 被物理执行了 {n} 次，超过「最多重做一个工具调用」"
        );
    }

    eprintln!(
        "M0 验收通过：SIGKILL {killed}/100 次，残缺尾部 {torn_tails} 次，\
         中途最多见到 {max_records_seen} 条记录，最终 {records} 条，\
         {steps} 个步骤各 1 意图 + 1 完成，物理重做 {} 次",
        counts.values().filter(|n| **n > 1).count()
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
