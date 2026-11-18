//! M1 验收（docs/07）：「随机 kill 100 次，会话、工作区始终一致」。
//!
//! 走 `gdk-run --checkpoints`：每次工具调用后用隐藏 index 把工作区写成
//! git tree，`workspace = T` 与结果写进同一个批次；重启时从最近检查点还原。
//! 核对：
//!   - 每条完成记录都带 T，且 T 是合法的 40 位 tree hash；
//!   - 最终工作区与最后检查点逐字节一致（`harnessd verify`）；
//!   - 从最后检查点能用 git archive 完整还原出工作区；
//!   - 100 次 SIGKILL 后日志链完好、每个调用 1 意图 + 1 完成。

use anyhow::{Context, Result};
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_harnessd")
}

fn replay(dir: &str, session: &str) -> Result<Value> {
    let out = Command::new(bin())
        .args(["replay", "--session", session, "--dir", dir])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "replay failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn verify(dir: &str, session: &str, workspace: &str) -> Result<Value> {
    let out = Command::new(bin())
        .args([
            "verify",
            "--session",
            session,
            "--dir",
            dir,
            "--workspace",
            workspace,
        ])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "verify failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn delay_ms(i: u64) -> u64 {
    let x = i
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    ((x >> 33) % 3) + 1
}

#[test]
fn m1_workspace_matches_checkpoint_after_100_kills() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "harness-m1-{}-{}",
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
    let session = "m1";
    let steps = 250usize;
    let steps_s = steps.to_string();

    let mut killed = 0usize;
    for i in 0..100u64 {
        let mut child = Command::new(bin())
            .args([
                "gdk-run",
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
                "--checkpoints",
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

        let v = replay(&dir_s, session)?;
        assert_eq!(v["chain_valid"], true, "kill #{i}: 日志链损坏");
    }

    // 最后一次不打断，让状态机跑完
    let out = Command::new(bin())
        .args([
            "gdk-run",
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
            "--checkpoints",
        ])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "final gdk-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let v = replay(&dir_s, session)?;
    assert_eq!(
        v["records"].as_u64().unwrap() as usize,
        1 + 4 * steps,
        "记录数应为 1 + 4*steps"
    );
    assert_eq!(
        v["checkpoints"].as_u64().unwrap() as usize,
        steps,
        "每条完成记录都必须带 workspace = T"
    );
    let last_tree = v["last_workspace"]
        .as_str()
        .context("缺少最后检查点")?
        .to_owned();
    assert_eq!(last_tree.len(), 40);
    assert!(last_tree.bytes().all(|b| b.is_ascii_hexdigit()));

    let vrf = verify(&dir_s, session, &ws_s)?;
    assert_eq!(
        vrf["matches"], true,
        "工作区与最后检查点不一致：current={} last={}",
        vrf["current_workspace"], vrf["last_checkpoint"]
    );

    // 从最后检查点完整还原出一份工作区，逐文件核对
    let restored = root.join("restored");
    std::fs::create_dir_all(&restored)?;
    let archive = Command::new("git")
        .args(["-C", &ws_s, "archive", &last_tree])
        .output()?;
    anyhow::ensure!(archive.status.success(), "git archive 失败");
    let mut child = Command::new("tar")
        .args(["-x", "-C"])
        .arg(&restored)
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .as_mut()
        .context("tar stdin")?
        .write_all(&archive.stdout)?;
    anyhow::ensure!(child.wait()?.success(), "tar 解包失败");
    for step in 0..steps {
        let name = format!("gdk-step-{step}.txt");
        assert_eq!(
            std::fs::read_to_string(restored.join(&name))
                .with_context(|| format!("检查点里缺少 {name}"))?,
            format!("gdk step {step}\n"),
            "检查点还原出的 {name} 内容不对"
        );
    }

    let intents = v["intents"].as_object().context("intents")?;
    let results = v["results"].as_object().context("results")?;
    for step in 0..steps {
        let key = format!("call-{step}");
        assert_eq!(intents.get(&key).and_then(Value::as_u64), Some(1));
        assert_eq!(results.get(&key).and_then(Value::as_u64), Some(1));
    }

    eprintln!(
        "M1 验收通过：SIGKILL {killed}/100 次，{steps} 个检查点，\
         最终 tree={last_tree}，工作区与检查点一致且可完整还原"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
