//! M2/M3 门槛：两个真实 `jita` 节点的多机接力（文档 02、07）。
//!
//! 一个模拟 coordinator（带 alarm，与 SessionDO 同一份仲裁代码）+ 两个节点
//! （mac、pc），各自独立的配置目录与节点身份，iroh 本机直连：
//!
//! 1. mac 驱动会话，pc 的 daemon 做热备，边跑边收批次；
//! 2. `kill -9` mac 的 agent-run 和 daemon（整台机器没了），30 秒内 pc 被授予
//!    租约并从副本续跑，任务做完；每个步骤恰好一个完成记录，最多重做 1 次；
//!    pc 副本在接管点之前与 mac 日志逐字节一致；
//! 3. mac 回来开始新回合：先从 pc 追平（未推送的旧提交另存为分叉会话），
//!    接手空闲会话（epoch 加 1），做完后 pc 的副本与 mac 逐字节一致。

use anyhow::{Context, Result};
use jita_protocol::RecordKind;
use jita_protocol::coordinator::{AUTH_HEADER, public_key_hex, sign_auth};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn http() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(10)))
            .build(),
    )
}

fn call(base: &str, method: &str, path: &str, body: Option<Value>, sk: Option<(&str, &[u8; 32])>) -> Value {
    let url = format!("{base}{path}");
    let auth = sk.map(|(node, sk)| {
        serde_json::to_string(&sign_auth(sk, node, method, path, now_ms(), &format!("n{}", now_ms())))
            .unwrap()
    });
    let resp = if method == "GET" {
        let mut r = http().get(&url);
        if let Some(a) = &auth {
            r = r.header(AUTH_HEADER, a);
        }
        r.call()
    } else {
        let mut r = http().post(&url);
        if let Some(a) = &auth {
            r = r.header(AUTH_HEADER, a);
        }
        r.send_json(body.unwrap_or(json!({})))
    };
    match resp {
        Ok(mut r) => serde_json::from_str(&r.body_mut().read_to_string().unwrap_or_default())
            .unwrap_or(json!({})),
        Err(_) => json!({}),
    }
}

struct Node {
    sk: [u8; 32],
    config: PathBuf,
    sessions: PathBuf,
    home: PathBuf,
}

impl Node {
    fn new(root: &Path, name: &'static str, seed: u8, base: &str) -> Result<Self> {
        let cfg_dir = root.join(name).join("config");
        std::fs::create_dir_all(&cfg_dir)?;
        let sk = [seed; 32];
        let config = cfg_dir.join("coordinator.toml");
        std::fs::write(&config, format!("url = {base:?}\npool_id = \"\"\nnode_name = {name:?}\n"))?;
        let mut raw = [seed; 64];
        raw[32..].copy_from_slice(&[seed.wrapping_add(100); 32]);
        std::fs::write(cfg_dir.join("node.key"), raw.iter().map(|b| format!("{b:02x}")).collect::<String>())?;
        let sessions = root.join(name).join("sessions");
        let home = root.join(name).join("home");
        std::fs::create_dir_all(&sessions)?;
        std::fs::create_dir_all(&home)?;
        Ok(Self { sk, config, sessions, home })
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(bin());
        c.env("JITA_COORDINATOR_CONFIG", &self.config)
            .env("JITA_IROH_LOCAL", "1")
            .env("HOME", &self.home)
            .env_remove("JITA_COORDINATOR_URL")
            .env_remove("JITA_PERMISSION_UNATTENDED")
            .env_remove("JITA_SCRIPTED_TOOL");
        c
    }

    /// 启动 daemon，返回子进程、它的 iroh 地址和 stdout 行的接收端。
    fn daemon(&self) -> Result<(Child, Value, mpsc::Receiver<String>)> {
        let mut child = self
            .cmd()
            .args(["daemon", "--dir"])
            .arg(&self.sessions)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let out = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let first = rx.recv_timeout(Duration::from_secs(20)).context("daemon 没有打印启动行")?;
        let v: Value = serde_json::from_str(&first)?;
        anyhow::ensure!(v["multi"] == true, "daemon 应处于多机模式：{v}");
        Ok((child, v["endpoint_addr"].clone(), rx))
    }

    fn agent_run(&self, ws: &Path, steps: usize, delay: u64) -> Command {
        let mut c = self.cmd();
        c.args(["dev", "agent-run", "--session", "relay", "--checkpoints", "--dir"])
            .arg(&self.sessions)
            .arg("--workspace")
            .arg(ws)
            .args(["--steps", &steps.to_string(), "--step-delay-ms", &delay.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        c
    }

    fn log(&self) -> PathBuf {
        jita_core::log_path(&self.sessions, "relay")
    }
}

fn write_peer(of: &Node, name: &str, addr: &Value) -> Result<()> {
    let path = of.config.parent().unwrap().join("peers.json");
    std::fs::write(path, serde_json::to_vec(&json!({ name: addr }))?)?;
    Ok(())
}

fn results(path: &Path) -> usize {
    jita_core::session_log::replay(path)
        .map(|r| r.records.iter().filter(|r| r.kind == RecordKind::ToolResult).count())
        .unwrap_or(0)
}

fn frame_end(bytes: &[u8], count: usize) -> usize {
    let ranges = jita_core::replication::frame_ranges(bytes).unwrap();
    if count == 0 { jita_protocol::MAGIC.len() } else { ranges[count - 1].1 }
}

fn wait<T>(what: &str, timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Result<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = f() {
            return Ok(v);
        }
        anyhow::ensure!(start.elapsed() < timeout, "等待超时：{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn m3_two_real_nodes_relay_after_kill_9_and_old_driver_returns() -> Result<()> {
    let root = std::env::temp_dir().join(format!("jita-relay-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&root)?;
    let port = 21000 + (std::process::id() % 300) as u16 * 2;
    let base = format!("http://127.0.0.1:{port}");
    let mut sim = Command::new(bin())
        .args(["dev", "coordinator-sim", "--alarm", "--port", &port.to_string(), "--setup-token", "tok"])
        .arg("--state")
        .arg(root.join("sim.json"))
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()?;
    wait("模拟 coordinator 就绪", Duration::from_secs(10), || {
        (call(&base, "GET", "/health", None, None)["ok"] == true).then_some(())
    })?;

    let mac = Node::new(&root, "mac", 31, &base)?;
    let pc = Node::new(&root, "pc", 32, &base)?;
    let v = call(&base, "POST", "/pool/init", Some(json!({
        "setup_token": "tok", "node": "mac", "public_key": public_key_hex(&mac.sk),
    })), None);
    anyhow::ensure!(v["ok"] == true, "初始化池失败：{v}");
    let code = call(&base, "POST", "/pool/join", Some(json!({"node": "pc", "public_key": public_key_hex(&pc.sk)})), None)
        ["code"].as_str().context("join 缺少配对码")?.to_owned();
    let v = call(&base, "POST", "/pool/approve", Some(json!({"code": code})), Some(("mac", &mac.sk)));
    anyhow::ensure!(v["ok"] == true, "批准 pc 失败：{v}");

    let (mut pc_daemon, pc_addr, pc_lines) = pc.daemon()?;
    let (mut mac_daemon, mac_addr, _mac_lines) = mac.daemon()?;
    write_peer(&mac, "pc", &pc_addr)?;
    write_peer(&pc, "mac", &mac_addr)?;

    // ---- 1. mac 驱动，pc 热备
    let mac_ws = root.join("mac").join("ws");
    let mut mac_run = mac.agent_run(&mac_ws, 10, 700).spawn()?;
    let pc_log = pc.log();
    wait("pc 副本收到 4 个工具结果", Duration::from_secs(40), || (results(&pc_log) >= 4).then_some(()))?;

    // ---- 2. mac 整台没了
    mac_run.kill()?;
    mac_daemon.kill()?;
    let _ = mac_run.wait();
    let _ = mac_daemon.wait();
    let killed_at = Instant::now();
    let mac_after_kill = std::fs::read(mac.log())?;

    let takeover = wait("pc 接管", Duration::from_secs(45), || {
        while let Ok(line) = pc_lines.try_recv() {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v.get("takeover").is_some() {
                    return Some(v);
                }
            }
        }
        None
    })?;
    let took = killed_at.elapsed();
    assert!(took < Duration::from_secs(30), "替补用时 {took:?}，超过 30 秒");
    assert_eq!(takeover["takeover"], "relay");
    assert_eq!(takeover["from"], "mac");

    wait("pc 续跑完 10 步并释放租约", Duration::from_secs(60), || {
        let st = call(&base, "GET", "/s/relay/status", None, Some(("pc", &pc.sk)));
        (results(&pc_log) >= 10 && st["active"] == false).then_some(())
    })?;
    let st = call(&base, "GET", "/s/relay/status", None, Some(("pc", &pc.sk)));
    assert_eq!((st["holder"].as_str(), st["epoch"].as_u64()), (Some("pc"), Some(1)), "{st}");

    let rp = jita_core::session_log::replay(&pc_log)?;
    let mut intents: BTreeMap<String, usize> = BTreeMap::new();
    let mut done: BTreeMap<String, usize> = BTreeMap::new();
    for r in &rp.records {
        let key = r.intent_key.clone().unwrap_or_default();
        match r.kind {
            RecordKind::ToolIntent => *intents.entry(key).or_default() += 1,
            RecordKind::ToolResult => *done.entry(key).or_default() += 1,
            _ => {}
        }
    }
    assert_eq!(done.len(), 10, "应有 10 个步骤：{done:?}");
    assert!(done.values().all(|n| *n == 1), "每个步骤恰好一个完成记录：{done:?}");
    let redone = intents.values().filter(|n| **n > 1).count();
    assert!(redone <= 1, "最多重做 1 次调用，实际 {redone}：{intents:?}");
    let pc_ws = pc.sessions.join("replicas").join("relay");
    for i in 0..10 {
        assert!(pc_ws.join(format!("gdk-step-{i}.txt")).exists(), "pc 工作区缺少 gdk-step-{i}.txt");
    }
    // 接管点 k 之前与 mac 逐字节一致；mac 至多多出没推出去的 1 条
    let k = rp.records.iter().position(|r| r.epoch == 1).context("pc 日志里没有新 epoch")?;
    let pc_bytes = std::fs::read(&pc_log)?;
    let mac_records = jita_core::replication::frame_ranges(&mac_after_kill)?.len();
    assert!(
        pc_bytes[..frame_end(&pc_bytes, k)] == mac_after_kill[..frame_end(&mac_after_kill, k)],
        "接管点之前副本应与 mac 逐字节一致"
    );
    assert!(mac_records <= k + 1, "mac 只可能丢没推出去的 1 条：mac {mac_records}，k {k}");
    eprintln!("接管用时 {took:?}，接管点 seq {k}，重做 {redone} 次");

    // ---- 3. mac 回来，开始新回合（再跑 2 步）
    let (mut mac_daemon, mac_addr, _l) = mac.daemon()?;
    write_peer(&pc, "mac", &mac_addr)?;
    // pc daemon 每 15 秒刷新一次名册；地址簿只在推送时读，这里不需要等
    let out = mac.agent_run(&mac_ws, 12, 0).output()?;
    anyhow::ensure!(out.status.success(), "mac 新回合失败");
    let st = call(&base, "GET", "/s/relay/status", None, Some(("mac", &mac.sk)));
    assert_eq!((st["holder"].as_str(), st["epoch"].as_u64(), st["active"].as_bool()), (Some("mac"), Some(2), Some(false)), "{st}");
    assert_eq!(results(&mac.log()), 12, "mac 应在追平后的历史上继续");
    for i in 0..12 {
        assert!(mac_ws.join(format!("gdk-step-{i}.txt")).exists(), "mac 工作区缺少 gdk-step-{i}.txt");
    }
    let fork = jita_core::log_path(&mac.sessions, &format!("relay-fork{k}"));
    assert_eq!(fork.exists(), mac_records > k, "有未推送的旧提交时才拆分叉会话");
    wait("pc 副本追平 mac", Duration::from_secs(10), || {
        (std::fs::read(&pc_log).ok()? == std::fs::read(mac.log()).ok()?).then_some(())
    })?;

    let _ = mac_daemon.kill();
    let _ = pc_daemon.kill();
    let _ = sim.kill();
    let _ = mac_daemon.wait();
    let _ = pc_daemon.wait();
    let _ = sim.wait();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
