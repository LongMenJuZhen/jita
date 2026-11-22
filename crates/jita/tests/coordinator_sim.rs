//! 文档 13 阶段 4：本地模拟 coordinator 端到端门槛。
//!
//! 用真实 HTTP + 真实签名跑 `jita dev coordinator-sim`（不依赖 Cloudflare /
//! node / wrangler），覆盖：引导、配对、鉴权、重放、时钟偏移、断网、
//! 重启后状态恢复。测试名带 `m3_`，自动进入 M3 门槛。

use anyhow::Result;
use jita_protocol::coordinator::{AUTH_HEADER, Auth, public_key_hex, sign_auth};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-sim-e2e-{}-{}",
        std::process::id(),
        now_ms()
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
