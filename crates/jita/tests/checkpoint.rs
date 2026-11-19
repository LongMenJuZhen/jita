//! M1 验收（docs/07）：「随机 kill 100 次，会话、工作区、浏览器登录状态始终一致」。
//!
//! 走 `gdk-run --checkpoints --container --browser`：
//! - 工具经 `podman exec` 在容器里执行（不是宿主机）；
//! - 每次工具调用后用隐藏 index 打 git tree 检查点，`workspace = T` 与结果同批次；
//! - 同时经真实 CDP 导出 cookie / localStorage / IndexedDB / 标签页 +
//!   `Page.startScreencast` 可用性元数据，用池密钥 age 加密成状态文件
//!   （不进工作区、不进 git 快照），hash `B` 与 `T` 写进同一个批次；
//! - 重启时从 `B` 解密并导入 Chromium（含 IndexedDB 异步回写），登录状态不用重登；
//! - `screencast` 模式输出真实 PNG 帧，供 M5 客户端画面串流。
//!
//! 核对：100 次 SIGKILL 后日志链完好、每条完成记录都带 T 和 B、工作区与
//! 最后检查点一致、浏览器登录状态（含 IndexedDB）与 B 一致、全新 Chromium
//! 导入后无需重新登录、screencast 仍能输出合法 PNG 帧。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

const CHROME: &str = "/app/node_modules/.cache/ms-playwright/chromium_headless_shell-1228/chrome-headless-shell-linux64/chrome-headless-shell";

fn cli_json(args: &[&str]) -> Result<Value> {
    let out = Command::new(bin()).args(args).output()?;
    anyhow::ensure!(
        out.status.success(),
        "命令 {:?} 失败: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}

fn replay(dir: &str, session: &str) -> Result<Value> {
    cli_json(&["dev", "replay", "--session", session, "--dir", dir])
}

fn workspace_verify(dir: &str, session: &str, ws: &str) -> Result<Value> {
    cli_json(&[
        "dev", "verify",
        "--session",
        session,
        "--dir",
        dir,
        "--workspace",
        ws,
    ])
}

fn browser_verify(dir: &str, session: &str, ws: &str) -> Result<Value> {
    cli_json(&[
        "dev", "browser-verify",
        "--session",
        session,
        "--dir",
        dir,
        "--workspace",
        ws,
    ])
}

fn browser_restore(dir: &str, session: &str, ws: &str) -> Result<Value> {
    cli_json(&[
        "dev", "browser-restore",
        "--session",
        session,
        "--dir",
        dir,
        "--workspace",
        ws,
    ])
}

/// 杀掉容器里的 Chromium，用一个全新的 profile 重启 —— 模拟接管后的新浏览器
/// （登录状态此时为空，需要靠加密状态文件恢复）。
fn cdp_alive(container: &str) -> Result<bool> {
    Ok(Command::new("podman")
        .args([
            "exec",
            container,
            "sh",
            "-c",
            "curl -sf http://127.0.0.1:9222/json/version >/dev/null",
        ])
        .status()?
        .success())
}

fn restart_chromium(container: &str) -> Result<()> {
    // 按容器启动时记录的 PID 精确杀掉旧 Chromium，等待 CDP 端口释放，
    // 再用一个全新的 user-data-dir 启动（登录状态此时为空）。
    let _ = Command::new("podman")
        .args([
            "exec",
            container,
            "sh",
            "-c",
            "kill -9 $(cat /tmp/chrome.pid) 2>/dev/null || true",
        ])
        .output()?;
    for _ in 0..20 {
        if !cdp_alive(container)? {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    anyhow::ensure!(
        !cdp_alive(container)?,
        "旧 Chromium 没被杀掉，无法模拟全新浏览器"
    );

    let script = format!(
        "{CHROME} --no-sandbox --disable-gpu --remote-debugging-port=9222 \
         --remote-allow-origins=* --user-data-dir=/tmp/chrome-profile-FRESH \
         about:blank >/tmp/chrome-fresh.log 2>&1 & echo $! > /tmp/chrome.pid"
    );
    let out = Command::new("podman")
        .args(["exec", "-d", container, "sh", "-c", &script])
        .output()?;
    anyhow::ensure!(
        out.status.success(),
        "重启 Chromium 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for _ in 0..40 {
        if cdp_alive(container)? {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("全新 Chromium 的 CDP 未就绪")
}

fn delay_ms(i: u64) -> u64 {
    let x = i
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    // 不能太短：要等子进程完成 exec / clap / tokio runtime 初始化并打开日志
    ((x >> 33) % 20) + 10
}

#[test]
fn m1_workspace_and_browser_match_after_100_kills() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "harness-m1b-{}-{}",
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
    let session = format!("m1-{}", std::process::id());
    let container = format!("jita-{session}");
    let _ = Command::new("podman")
        .args(["rm", "-f", &container])
        .output();

    // 初始登录状态：cookie + localStorage + 标签页（模拟「登录过的网站」）
    let seed = json!({
        "version": 1,
        "cookies": [{
            "name": "session", "value": "logged-in-token",
            "domain": "127.0.0.1", "path": "/", "expires": -1,
            "httpOnly": false, "secure": false, "session": true, "sameSite": "Lax"
        }],
        "storage": {"http://127.0.0.1:8080": {"user": "alice", "theme": "dark"}},
        // docs/03：登录状态还包括 IndexedDB，由页面内异步 JS 导出/导入
        // 格式：origin -> 库名 -> { version, stores: { 表名: [[key, value], ...] } }
        "indexeddb": {"http://127.0.0.1:8080": {
            "auth": {
                "version": 1,
                "stores": {"session": [["user", "alice"], ["token", "idb-login-token"]]}
            }
        }},
        "tabs": ["http://127.0.0.1:8080/app"]
    });
    let seed_path = root.join("seed.json");
    std::fs::write(&seed_path, serde_json::to_vec(&seed)?)?;
    let seed_s = seed_path.to_str().unwrap().to_owned();

    let steps = 60usize;
    let steps_s = steps.to_string();
    let base = |delay: &str| {
        vec![
            "dev".to_owned(), "agent-run".to_owned(),
            "--session".into(),
            session.clone(),
            "--dir".into(),
            dir_s.clone(),
            "--workspace".into(),
            ws_s.clone(),
            "--steps".into(),
            steps_s.clone(),
            "--step-delay-ms".into(),
            delay.to_owned(),
            "--checkpoints".into(),
            "--container".into(),
            "--browser".into(),
            "--browser-seed".into(),
            seed_s.clone(),
        ]
    };

    // 预热：先完整启动一次（容器就绪、日志创建、初始登录状态导入），
    // 避免前几次 kill 落在 podman run / 进程 exec 阶段。
    let warm = [
        "dev", "agent-run",
        "--session",
        &session,
        "--dir",
        &dir_s,
        "--workspace",
        &ws_s,
        "--steps",
        "0",
        "--step-delay-ms",
        "0",
        "--checkpoints",
        "--container",
        "--browser",
        "--browser-seed",
        &seed_s,
    ];
    let warm_out = Command::new(bin()).args(&warm).output()?;
    anyhow::ensure!(
        warm_out.status.success(),
        "预热失败: {}",
        String::from_utf8_lossy(&warm_out.stderr)
    );

    let mut killed = 0usize;
    for i in 0..100u64 {
        let args = base("1");
        let mut child = Command::new(bin())
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(delay_ms(i)));
        if child.try_wait()?.is_none() {
            child.kill()?; // SIGKILL
            killed += 1;
        }
        child.wait()?;

        let v = replay(&dir_s, &session)?;
        assert_eq!(v["chain_valid"], true, "kill #{i}: 日志链损坏");
    }

    // 最后一次不打断，让状态机跑完
    let args = base("0");
    let out = Command::new(bin()).args(&args).output()?;
    anyhow::ensure!(
        out.status.success(),
        "final gdk-run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // ---- 会话日志：每条完成记录都带 workspace=T 和 browser=B ----
    let v = replay(&dir_s, &session)?;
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
    assert_eq!(
        v["browser_checkpoints"].as_u64().unwrap() as usize,
        steps,
        "每条完成记录都必须带 browser = B（与 T 同批次）"
    );
    let last_tree = v["last_workspace"]
        .as_str()
        .context("缺少最后工作区检查点")?
        .to_owned();
    let last_browser = v["last_browser"]
        .as_str()
        .context("缺少最后浏览器检查点")?
        .to_owned();
    assert_eq!(last_tree.len(), 40);
    assert_eq!(last_browser.len(), 64, "B 是 SHA-256 hex");

    // ---- 工作区一致性 ----
    let vrf = workspace_verify(&dir_s, &session, &ws_s)?;
    assert_eq!(
        vrf["matches"], true,
        "工作区与最后检查点不一致：current={} last={}",
        vrf["current_workspace"], vrf["last_checkpoint"]
    );
    // 检查点可完整还原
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
            format!("gdk step {step}\n")
        );
    }

    // ---- 浏览器登录状态：与 B 一致 ----
    let bv = browser_verify(&dir_s, &session, &ws_s)?;
    assert_eq!(
        bv["matches_current_browser"], true,
        "浏览器登录状态与日志里的 B 不一致"
    );
    assert_eq!(bv["browser_hash"], last_browser);
    let s = &bv["summary"];
    assert!(s["cookies"].as_u64().unwrap() >= 1, "cookie 不能丢");
    assert!(s["storage_origins"].as_u64().unwrap() >= 1, "localStorage 不能丢");
    assert!(
        s["indexeddb_origins"].as_u64().unwrap() >= 1,
        "IndexedDB 登录状态不能丢"
    );
    assert!(s["tabs"].as_u64().unwrap() >= 1, "标签页不能丢");
    assert_eq!(
        s["screencast"]["available"], true,
        "Page.startScreencast 画面串流应可用"
    );
    assert!(
        s["cookies_plain"].to_string().contains("logged-in-token"),
        "登录 cookie 应保留"
    );
    assert!(
        s["storage_plain"].to_string().contains("alice"),
        "localStorage 里的登录用户应保留"
    );
    assert!(
        s["indexeddb_plain"].to_string().contains("idb-login-token"),
        "IndexedDB 里的登录 token 应保留"
    );

    // ---- 接管：全新 Chromium 导入加密状态后不用重新登录 ----
    restart_chromium(&container)?;
    let fresh = browser_verify(&dir_s, &session, &ws_s)?;
    assert_eq!(
        fresh["matches_current_browser"], false,
        "全新 profile 的浏览器本应没有登录状态"
    );
    let br = browser_restore(&dir_s, &session, &ws_s)?;
    assert_eq!(br["restored_browser_hash"], last_browser);
    assert_eq!(
        br["matches_current_browser"], true,
        "从加密状态文件导入后登录状态应完全恢复（不用重新登录）"
    );
    let after = browser_verify(&dir_s, &session, &ws_s)?;
    assert_eq!(after["matches_current_browser"], true);
    assert_eq!(
        after["summary"]["cookies_plain"], bv["summary"]["cookies_plain"],
        "接管前后 cookie 必须一致"
    );
    assert_eq!(
        after["summary"]["storage_plain"], bv["summary"]["storage_plain"],
        "接管前后 localStorage 必须一致"
    );
    assert_eq!(
        after["summary"]["indexeddb_plain"], bv["summary"]["indexeddb_plain"],
        "接管前后 IndexedDB 必须一致"
    );
    assert_eq!(
        after["summary"]["screencast"], bv["summary"]["screencast"],
        "接管前后 screencast 可用性必须一致"
    );

    // ---- M5 画面串流：接管后的新 Chromium 仍能输出真实 PNG 帧 ----
    let frame_out = Command::new("podman")
        .args([
            "exec",
            &container,
            "node",
            "/harness/cdp-tool.js",
            "screencast",
            "--port",
            "9222",
            "--file",
            "/harness/frame.png",
        ])
        .output()?;
    anyhow::ensure!(
        frame_out.status.success(),
        "screencast 失败: {}",
        String::from_utf8_lossy(&frame_out.stderr)
    );
    let frame: Value = serde_json::from_slice(&frame_out.stdout)?;
    assert_eq!(frame["png"], true, "应输出合法 PNG 帧");
    assert!(frame["bytes"].as_u64().unwrap() > 0, "帧不应为空");
    let magic = Command::new("podman")
        .args([
            "exec",
            &container,
            "node",
            "-e",
            "console.log(require('fs').readFileSync('/harness/frame.png').slice(0,8).toString('hex'))",
        ])
        .output()?;
    assert_eq!(
        String::from_utf8_lossy(&magic.stdout).trim(),
        "89504e470d0a1a0a",
        "写出的帧必须是 PNG"
    );

    let intents = v["intents"].as_object().context("intents")?;
    let results = v["results"].as_object().context("results")?;
    for step in 0..steps {
        let key = format!("call-{step}");
        assert_eq!(intents.get(&key).and_then(Value::as_u64), Some(1));
        assert_eq!(results.get(&key).and_then(Value::as_u64), Some(1));
    }

    let _ = Command::new("podman")
        .args(["rm", "-f", &container])
        .output();
    eprintln!(
        "M1 完整验收通过：SIGKILL {killed}/100 次，{steps} 个 T + {steps} 个 B（同批次），\
         工作区 tree={last_tree}，浏览器 B={}，容器执行 + CDP 登录状态\
         (cookie/localStorage/IndexedDB) 跨全新 Chromium 恢复成功，screencast PNG 帧可用",
        &last_browser[..12]
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
