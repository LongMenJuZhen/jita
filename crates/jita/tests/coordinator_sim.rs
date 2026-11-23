//! 文档 13 阶段 4：本地模拟 coordinator 端到端门槛。
//!
//! 用真实 HTTP + 真实签名跑 `jita dev coordinator-sim`（不依赖 Cloudflare /
//! node / wrangler），覆盖：引导、配对、鉴权、重放、时钟偏移、断网、
//! 重启后状态恢复。测试名带 `m3_`，自动进入 M3 门槛。

use anyhow::Result;
use jita_protocol::RecordKind;
use jita_protocol::coordinator::{AUTH_HEADER, Auth, public_key_hex, sign_auth};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn tmp() -> PathBuf {
    // 同一个测试二进制内的用例并行启动时，毫秒时间戳仍可能相同；
    // 加原子计数避免两个用例共用根目录后互相删除会话日志。
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "jita-sim-e2e-{}-{}-{}",
        std::process::id(),
        now_ms(),
        seq
    ))
}

fn start_sim(
    port: u16,
    token: &str,
    state: Option<&PathBuf>,
    fail_after: Option<usize>,
    clock_skew_ms: i64,
) -> Child {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jita"));
    cmd.args([
        "dev",
        "coordinator-sim",
        "--port",
        &port.to_string(),
        "--setup-token",
        token,
        "--clock-skew-ms",
        &clock_skew_ms.to_string(),
    ]);
    if let Some(p) = state {
        cmd.args(["--state", p.to_str().unwrap()]);
    }
    if let Some(n) = fail_after {
        cmd.args(["--fail-after", &n.to_string()]);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::config::Config::builder().http_status_as_error(false).build(),
    )
}

fn get(base: &str, path: &str, auth: Option<Auth>) -> (u16, Value) {
    let mut req = agent().get(&format!("{base}{path}"));
    if let Some(a) = auth {
        req = req.header(AUTH_HEADER, &serde_json::to_string(&a).unwrap());
    }
    match req.call() {
        Ok(mut resp) => {
            let code = resp.status().as_u16();
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            (code, serde_json::from_str(&text).unwrap_or(json!({})))
        }
        Err(_) => (0, json!({})),
    }
}

fn post(base: &str, path: &str, body: Value, auth: Option<Auth>) -> (u16, Value) {
    let mut req = agent().post(&format!("{base}{path}"));
    if let Some(a) = auth {
        req = req.header(AUTH_HEADER, &serde_json::to_string(&a).unwrap());
    }
    match req.send_json(&body) {
        Ok(mut resp) => {
            let code = resp.status().as_u16();
            let text = resp.body_mut().read_to_string().unwrap_or_default();
            (code, serde_json::from_str(&text).unwrap_or(json!({})))
        }
        Err(_) => (0, json!({})),
    }
}

fn wait_ready(base: &str) -> Result<()> {
    for _ in 0..60 {
        let (code, v) = get(base, "/health", None);
        if code == 200 && v["ok"] == true {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    anyhow::bail!("模拟 coordinator 未就绪: {base}")
}

fn signed(sk: &[u8; 32], method: &str, path: &str, nonce: &str) -> Auth {
    sign_auth(sk, "pc", method, path, now_ms(), nonce)
}

#[test]
fn m3_coordinator_sim_end_to_end() -> Result<()> {
    let root = tmp();
    std::fs::create_dir_all(&root)?;
    let state = root.join("pool-a.json");
    let base_port = 18000 + (std::process::id() % 400) as u16 * 3;
    let base = format!("http://127.0.0.1:{base_port}");
    let sk = [3u8; 32];
    let pk = public_key_hex(&sk);

    let mut sim = start_sim(base_port, "secret", Some(&state), None, 0);
    wait_ready(&base)?;

    // 1. SETUP_TOKEN 引导，且是一次性的
    let (code, v) = post(
        &base,
        "/pool/init",
        json!({"setup_token": "secret", "node": "pc", "public_key": pk}),
        None,
    );
    assert_eq!(code, 200);
    assert_eq!(v["ok"], true);
    assert!(!v["pool_id"].as_str().unwrap_or_default().is_empty());
    let (_, v) = post(
        &base,
        "/pool/init",
        json!({"setup_token": "secret", "node": "pc", "public_key": pk}),
        None,
    );
    assert_eq!(v["ok"], false, "SETUP_TOKEN 必须作废");

    // 2. 第二个节点：join → 配对码 → 批准 → 名册
    let nas_pk = public_key_hex(&[4u8; 32]);
    let (_, v) = post(
        &base,
        "/pool/join",
        json!({"node": "nas", "public_key": nas_pk}),
        None,
    );
    assert_eq!(v["ok"], true);
    let code = v["code"].as_str().unwrap().to_owned();
    // 真实环境实测发现：approve / revoke / nodes 原先不要签名，任何人 join 后自己
    // approve 就能进池。现在必须由名册里已批准的节点签名；verify-auth 外部不可达。
    let (c, _) = post(&base, "/pool/approve", json!({"code": code}), None);
    assert_eq!(c, 401, "未签名 approve 必须被拒");
    let (c, _) = post(&base, "/pool/revoke", json!({"node": "pc"}), None);
    assert_eq!(c, 401, "未签名 revoke 必须被拒");
    let (c, _) = get(&base, "/pool/nodes", None);
    assert_eq!(c, 401, "未签名读名册必须被拒");
    let (c, _) = get(&base, "/pool/verify-auth/pc/x/1", None);
    assert_eq!(c, 404, "verify-auth 是内部接口，外部不可达");
    let ap = "/pool/approve";
    let (c, v) = post(
        &base,
        ap,
        json!({"code": code}),
        Some(signed(&sk, "POST", ap, "ap1")),
    );
    assert_eq!(c, 200, "已批准节点签名的 approve 应通过: {v}");
    assert_eq!(v["ok"], true);
    let np = "/pool/nodes";
    let (_, v) = get(&base, np, Some(signed(&sk, "GET", np, "nodes1")));
    assert_eq!(v["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(v["setup_done"], true);

    // 3. 带签名续约：bootstrap 租约可被第一个 driver 接管
    let path = "/s/s1/renew";
    let (code, v) = post(
        &base,
        path,
        json!({"node": "pc", "epoch": 0}),
        Some(signed(&sk, "POST", path, "n1")),
    );
    assert_eq!(code, 200, "带签名的续约应通过: {v}");
    assert_eq!(v["ok"], true);
    // 状态查询也走签名
    let spath = "/s/s1";
    let (code, v) = get(&base, spath, Some(signed(&sk, "GET", spath, "n2")));
    assert_eq!(code, 200);
    assert_eq!(v["holder"], "pc");

    // 4. 无签名 / nonce 重放都被拒
    let (code, _) = post(&base, path, json!({"node": "pc", "epoch": 0}), None);
    assert_eq!(code, 401);
    let replay = sign_auth(&sk, "pc", "POST", path, now_ms(), "n1");
    let (code, _) = post(&base, path, json!({"node": "pc", "epoch": 0}), Some(replay));
    assert_eq!(code, 401, "nonce 重放必须被拒");

    // 5. 时钟偏移：服务端时钟与节点差 120 秒，签名请求被拒
    let skew_port = base_port + 1;
    let skew_state = root.join("pool-skew.json");
    let mut skew = start_sim(skew_port, "secret", Some(&skew_state), None, 120_000);
    let skew_base = format!("http://127.0.0.1:{skew_port}");
    wait_ready(&skew_base)?;
    post(
        &skew_base,
        "/pool/init",
        json!({"setup_token": "secret", "node": "pc", "public_key": pk}),
        None,
    );
    let (code, _) = post(
        &skew_base,
        path,
        json!({"node": "pc", "epoch": 0}),
        Some(signed(&sk, "POST", path, "skew-n1")),
    );
    assert_eq!(code, 401, "时钟偏差过大必须拒收");

    // 6. 断网（fail-after）：前两个请求正常，第三个 503
    let fail_port = base_port + 2;
    let fail_state = root.join("pool-fail.json");
    let mut fail = start_sim(fail_port, "secret", Some(&fail_state), Some(2), 0);
    let fail_base = format!("http://127.0.0.1:{fail_port}");
    // wait_ready 本身消耗第 1 个请求
    wait_ready(&fail_base)?;
    let (code, _) = post(
        &fail_base,
        "/pool/init",
        json!({"setup_token": "secret", "node": "pc", "public_key": pk}),
        None,
    );
    assert_eq!(code, 200);
    let (code, _) = get(&fail_base, "/health", None);
    assert_eq!(code, 503, "故障注入后应返回 503");

    // 7. 重启 coordinator：状态从文件恢复（模拟 DO 重启宽限）
    let _ = sim.kill();
    let _ = sim.wait();
    let mut restarted = start_sim(base_port, "secret", Some(&state), None, 0);
    wait_ready(&base)?;
    let (_, v) = get(&base, np, Some(signed(&sk, "GET", np, "nodes2")));
    assert_eq!(
        v["nodes"].as_array().unwrap().len(),
        2,
        "重启后名册应恢复: {v}"
    );

    for c in [&mut skew, &mut fail, &mut restarted] {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "M3 模拟 coordinator 端到端通过：引导/配对/签名续约/重放拒收/时钟偏移/断网 503/重启恢复"
    );
    Ok(())
}

fn hex64(ed: &[u8; 32], x: [u8; 32]) -> String {
    let mut raw = [0u8; 64];
    raw[..32].copy_from_slice(ed);
    raw[32..].copy_from_slice(&x);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

fn write_agent_setup(root: &Path, url: &str, sk: &[u8; 32]) -> Result<PathBuf> {
    let config_dir = root.join("config");
    std::fs::create_dir_all(&config_dir)?;
    let config_path = config_dir.join("coordinator.toml");
    std::fs::write(
        &config_path,
        format!("url = {url:?}\npool_id = \"\"\nnode_name = \"pc\"\n"),
    )?;
    std::fs::write(config_dir.join("node.key"), hex64(sk, [9u8; 32]))?;
    Ok(config_path)
}

fn run_agent(
    config_path: &Path,
    sessions: &Path,
    workspace: &Path,
    session: &str,
    steps: usize,
    step_delay_ms: u64,
    idempotency_key: &str,
) -> Result<std::process::Output> {
    let args = json!({
        "command": "git push origin main",
        "idempotency_key": idempotency_key,
    });
    Ok(Command::new(env!("CARGO_BIN_EXE_jita"))
        .args([
            "dev",
            "agent-run",
            "--session",
            session,
            "--dir",
            sessions.to_str().unwrap(),
            "--workspace",
            workspace.to_str().unwrap(),
            "--steps",
            &steps.to_string(),
            "--step-delay-ms",
            &step_delay_ms.to_string(),
        ])
        .env("JITA_COORDINATOR_CONFIG", config_path)
        // 名册里的 nas 没有 daemon：只用直连地址，不去查 n0 的地址服务
        .env("JITA_IROH_LOCAL", "1")
        .env_remove("JITA_COORDINATOR_URL")
        .env_remove("JITA_PERMISSION_UNATTENDED")
        .env("JITA_SCRIPTED_TOOL", "external_push")
        .env("JITA_SCRIPTED_ARGS", args.to_string())
        .output()?)
}

/// 文档 13 第 6 节：配置 coordinator 时 `dev agent-run` 必须使用真实租约。
/// 模拟器正常时外部操作执行；续约失败并越过隔离期后外部操作暂停，
/// 日志留下 `external_paused`，同一回合的内部步骤继续执行。
#[test]
fn m3_agent_run_uses_real_lease_and_pauses_external_when_coordinator_unavailable() -> Result<()> {
    let root = tmp();
    let sessions = root.join("sessions");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&sessions)?;
    std::fs::create_dir_all(&workspace)?;
    let state = root.join("pool-agent.json");
    // 与同文件另一个 m3 测试并行运行时避开它的端口段。
    let port = 20000 + (std::process::id() % 300) as u16 * 2;
    let base = format!("http://127.0.0.1:{port}");
    let sk = [7u8; 32];
    let pk = public_key_hex(&sk);
    let config_path = write_agent_setup(&root, &base, &sk)?;

    let mut sim = start_sim(port, "secret", Some(&state), None, 0);
    wait_ready(&base)?;
    let (code, v) = post(
        &base,
        "/pool/init",
        json!({"setup_token": "secret", "node": "pc", "public_key": pk}),
        None,
    );
    assert_eq!(code, 200, "初始化池失败：{v}");

    // 池里必须有另一个已批准节点，才会在 coordinator 失效后暂停外部操作。
    let (_, v) = post(
        &base,
        "/pool/join",
        json!({"node": "nas", "public_key": public_key_hex(&[8u8; 32])}),
        None,
    );
    let code = v["code"].as_str().expect("join 缺少配对码").to_owned();
    let approve_path = "/pool/approve";
    let (code, v) = post(
        &base,
        approve_path,
        json!({"code": code}),
        Some(signed(&sk, "POST", approve_path, "agent-approve")),
    );
    assert_eq!(code, 200, "批准 nas 失败：{v}");

    // 1. 模拟器正常：外部操作真实发生一次，内部步骤也继续。
    let healthy_key = "push:e2e:healthy";
    let healthy = run_agent(
        &config_path, &sessions, &workspace, "healthy", 2, 0, healthy_key,
    )?;
    anyhow::ensure!(
        healthy.status.success(),
        "健康 coordinator 下 agent-run 失败：stderr={}",
        String::from_utf8_lossy(&healthy.stderr)
    );
    let remote = jita_core::side_effect::RemoteState {
        path: sessions.join("remote.log"),
    };
    assert_eq!(
        remote.counts()?.get(healthy_key),
        Some(&1),
        "模拟器正常时外部操作应执行且只执行一次"
    );
    assert!(
        workspace.join("gdk-step-1.txt").exists(),
        "外部操作之后的内部步骤应继续执行"
    );

    // 2. 模拟器失效：先允许一次名册查询，再让续约返回 503。
    sim.kill()?;
    sim.wait()?;
    let state_json: Value = serde_json::from_slice(&std::fs::read(&state)?)?;
    let requests = state_json["requests"].as_u64().unwrap_or(0) as usize;
    let mut failing = start_sim(port, "secret", Some(&state), Some(requests + 2), 0);
    wait_ready(&base)?;

    let paused_key = "push:e2e:paused";
    // 隔离期 15 秒：外部调用排在 18 秒后，确保租约状态已经降级为暂停。
    let paused = run_agent(
        &config_path,
        &sessions,
        &workspace,
        "paused",
        2,
        18_000,
        paused_key,
    )?;
    anyhow::ensure!(
        paused.status.success(),
        "coordinator 失效时 agent-run 应正常收尾：stderr={}",
        String::from_utf8_lossy(&paused.stderr)
    );

    assert_eq!(
        remote.counts()?.get(paused_key),
        None,
        "租约失效后不得产生外部副作用"
    );
    let log = jita_core::session_log::replay(&jita_core::log_path(&sessions, "paused"))?;
    let paused_record = log
        .records
        .iter()
        .find(|r| {
            r.kind == RecordKind::ClientInstruction && r.payload.get("external_paused").is_some()
        })
        .expect("日志应记录结构化 external_paused");
    assert_eq!(
        paused_record.payload["external_paused"]["kind"], "external_paused",
        "应因 coordinator 降级暂停，而不是租约 epoch 失效：{}",
        paused_record.payload
    );
    assert!(
        !log.records.iter().any(|r| {
            r.kind == RecordKind::ToolIntent && r.payload["tool"] == "external_push"
        }),
        "暂停必须发生在写外部意图之前"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.join("gdk-step-1.txt"))?,
        "gdk step 1\n",
        "外部操作暂停后内部步骤应继续"
    );

    let _ = failing.kill();
    let _ = failing.wait();
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "W7 真实租约门槛通过：健康时外部操作执行，coordinator 失效并越过隔离期后 external_paused，内部步骤继续"
    );
    Ok(())
}
