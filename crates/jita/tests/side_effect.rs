//! docs/02 外部副作用验收：git/gh 薄包装经 unix socket 写意图/完成记录，
//! 替补后按幂等键核对，最多重做一次，且不重复 push / 不重复发消息。

use anyhow::{Context, Result};
use jita_protocol::{RecordKind, SideEffectClass};
use jita_core::{
    log_path,
    session_log::{self, SessionLog},
    side_effect::{
        GateClient, GateRequest, GateServer, LeaseGuard, LeaseView, RecoveryReport,
        RemoteState, SideEffectGate, recover_all,
    },
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_jita")
}

fn tmp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-side-{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn lcg(i: u64) -> u64 {
    i.wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
        >> 33
}

fn make_gate(dir: &Path, session: &str, epoch: u64, require_ack: bool) -> Result<(GateServer, Arc<Mutex<SessionLog>>, Arc<Mutex<LeaseView>>, PathBuf)> {
    std::fs::create_dir_all(dir)?;
    let (log, _) = SessionLog::open(&log_path(dir, session), session, epoch)?;
    let log = Arc::new(Mutex::new(log));
    let lease = Arc::new(Mutex::new(LeaseView::new(epoch)));
    let socket = dir.join("gate.sock");
    let server = SideEffectGate {
        socket_path: socket.clone(),
        session_id: session.to_owned(),
        log: log.clone(),
        lease: LeaseGuard::from_shared(lease.clone(), require_ack),
    }
    .spawn()?;
    Ok((server, log, lease, socket))
}

#[test]
fn m3_gate_rejects_stale_lease_and_missing_replica_ack() -> Result<()> {
    let root = tmp("lease");
    let dir = root.join("sessions");
    let (_server, _log, lease, socket) = make_gate(&dir, "s1", 3, true)?;
    let client = GateClient::new(&socket);

    // 副本未确认 → 拒绝
    lease.lock().unwrap().replica_acked = false;
    let reply = client.request_raw(&GateRequest::Begin {
        intent_key: "k1".into(),
        command: "git push origin main".into(),
        class: SideEffectClass::ExternalVerifiable,
        idempotency_key: "push:abc:main".into(),
        lease_epoch: 3,
    })?;
    assert!(!reply.ok, "没有热备确认时必须拒绝");
    assert!(reply.error.unwrap_or_default().contains("热备"));

    // 副本确认但 epoch 过期（旧 driver）→ 拒绝
    lease.lock().unwrap().replica_acked = true;
    let stale = client
        .request_raw(&GateRequest::Begin {
            intent_key: "k2".into(),
            command: "git push origin main".into(),
            class: SideEffectClass::ExternalVerifiable,
            idempotency_key: "push:def:main".into(),
            lease_epoch: 2,
        })
        ?;
    assert!(!stale.ok, "旧 epoch 的 driver 必须被拒");
    assert!(stale.error.unwrap_or_default().contains("租约"));

    // 当前 epoch → 放行
    let ok = client.request(&GateRequest::Begin {
        intent_key: "k3".into(),
        command: "git push origin main".into(),
        class: SideEffectClass::ExternalVerifiable,
        idempotency_key: "push:ghi:main".into(),
        lease_epoch: 3,
    })?;
    assert!(ok.ok);
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// 文档 00/13：coordinator 不可达且不能替补时，外部副作用暂停但内部工作照常；
/// 恢复可达后只执行一次，不写重复完成记录。
#[test]
fn m3_degraded_coordinator_pauses_external_but_allows_internal_work() -> Result<()> {
    let root = tmp("degraded");
    let dir = root.join("sessions");
    std::fs::create_dir_all(&dir)?;
    let (log, _) = SessionLog::open(&log_path(&dir, "s1"), "s1", 3)?;
    let log = Arc::new(Mutex::new(log));
    let view = Arc::new(Mutex::new(LeaseView {
        epoch: 3,
        is_driver: true,
        replica_acked: true,
        external_allowed: false,
        note: "coordinator 不可达 · 不能替补，外部操作暂停".into(),
    }));
    let socket = dir.join("gate.sock");
    let _server = SideEffectGate {
        socket_path: socket.clone(),
        session_id: "s1".into(),
        log: log.clone(),
        lease: LeaseGuard::from_shared(view.clone(), false),
    }
    .spawn()?;
    let client = GateClient::new(&socket);
    let remote = RemoteState { path: dir.join("remote.log") };
    let key = "push:degraded:main";

    // 外部操作被暂停：结构化 external_paused，未写意图/完成，也没有远端副作用。
    let paused = client.request_raw(&GateRequest::Begin {
        intent_key: "k-degraded".into(),
        command: "git push origin main".into(),
        class: SideEffectClass::ExternalVerifiable,
        idempotency_key: key.into(),
        lease_epoch: 3,
    })?;
    assert!(!paused.ok);
    let err = paused.error.unwrap_or_default();
    assert!(err.contains("external_paused"), "应是结构化暂停：{err}");
    assert!(err.contains("coordinator 不可达"), "应说明原因：{err}");
    assert!(!remote.already_done(key)?, "暂停时不得产生远端副作用");
    assert!(
        log.lock().unwrap().records().is_empty(),
        "暂停发生在写意图之前，保持干净可重做"
    );

    // 内部工作照常：写文件不依赖租约。
    let internal = dir.join("internal.txt");
    std::fs::write(&internal, "内部写文件继续\n")?;
    assert_eq!(std::fs::read_to_string(&internal)?, "内部写文件继续\n");

    // 恢复可达：同一操作此时才执行，且只执行一次。
    {
        let mut v = view.lock().unwrap();
        v.external_allowed = true;
        v.note = "coordinator 已恢复".into();
    }
    client.begin(
        "k-degraded",
        "git push origin main",
        SideEffectClass::ExternalVerifiable,
        key,
        3,
    )?;
    remote.execute("push", key)?;
    client.complete("k-degraded", serde_json::json!({"ok": true}))?;
    assert_eq!(remote.counts()?[key], 1);

    // 再恢复一次 / 再接管：已有完成记录，绝不重复执行。
    let report = recover_all(&mut log.lock().unwrap(), &dir, "s1")?;
    assert_eq!(report, RecoveryReport::default());
    assert_eq!(remote.counts()?[key], 1);
    let records = log.lock().unwrap().records().to_vec();
    assert_eq!(
        records.iter().filter(|r| r.kind == RecordKind::ToolResult).count(),
        1,
        "完成记录只能有一条"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn m3_git_wrapper_writes_intent_and_completion_over_unix_socket() -> Result<()> {
    let root = tmp("wrapper");
    let dir = root.join("sessions");
    let (_server, log, _lease, socket) = make_gate(&dir, "s1", 3, false)?;

    // 真实跑 assets/harness-wrapper.js（Node 薄包装），/bin/true 冒充真实 git
    let status = Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../core/assets/harness-wrapper.js"))
        .args(["push", "origin", "main"])
        .env("HARNESS_WRAP_AS", "git")
        .env("HARNESS_REAL_GIT", "/bin/true")
        .env("HARNESS_GATE_SOCK", &socket)
        .env("HARNESS_LEASE_EPOCH", "3")
        .status()?;
    assert!(status.success(), "包装脚本应成功执行");

    let records = log.lock().unwrap().records().to_vec();
    let intent = records
        .iter()
        .find(|r| r.kind == RecordKind::ToolIntent)
        .context("gate 应写入 ToolIntent")?;
    assert_eq!(intent.side_effect, Some(SideEffectClass::ExternalVerifiable));
    assert!(
        intent.payload["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("push:"),
        "push 的幂等键应基于 HEAD + ref"
    );
    assert!(
        records.iter().any(|r| r.kind == RecordKind::ToolResult),
        "包装应在命令成功后写完成记录"
    );

    // 内部子命令（git status）直接透传，不写意图记录
    let before = log.lock().unwrap().records().len();
    let _ = Command::new("node")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../core/assets/harness-wrapper.js"))
        .args(["status", "--short"])
        .env("HARNESS_WRAP_AS", "git")
        .env("HARNESS_REAL_GIT", "/bin/true")
        .env("HARNESS_GATE_SOCK", &socket)
        .env("HARNESS_LEASE_EPOCH", "3")
        .status()?;
    assert_eq!(
        log.lock().unwrap().records().len(),
        before,
        "内部子命令不应进闸门"
    );

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn m3_failover_never_duplicates_push_or_message() -> Result<()> {
    let root = tmp("failover");
    let dir = root.join("sessions");
    std::fs::create_dir_all(&dir)?;
    let session = "s1";
    let socket = dir.join("gate.sock");
    let remote_path = dir.join("remote.log");
    let (log, _) = SessionLog::open(&log_path(&dir, session), session, 3)?;
    let log = Arc::new(Mutex::new(log));
    let lease = Arc::new(Mutex::new(LeaseView::new(3)));
    let server = SideEffectGate {
        socket_path: socket.clone(),
        session_id: session.to_owned(),
        log: log.clone(),
        lease: LeaseGuard::from_shared(lease.clone(), false),
    }
    .spawn()?;

    let n = 24u64;
    for i in 0..n {
        let key = format!("op-{i}");
        let (op, class) = if i % 2 == 0 {
            ("push", "verifiable")
        } else {
            ("message", "unverifiable")
        };
        let mut child = Command::new(bin())
            .args([
                "dev", "external-op",
                "--socket",
                socket.to_str().unwrap(),
                "--remote",
                remote_path.to_str().unwrap(),
                "--key",
                &key,
                "--op",
                op,
                "--class",
                class,
                "--command",
                &format!("{op} {key}"),
                "--lease-epoch",
                "3",
                "--delay-ms",
                "20",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // 随机 kill：落在 begin 前 / 意图已写副作用未发生 / 副作用已发生完成未写
        let wait = lcg(i) % 40 + 8;
        std::thread::sleep(Duration::from_millis(wait));
        if i % 4 != 0 && child.try_wait()?.is_none() {
            child.kill()?; // SIGKILL，模拟 driver 掉线
        }
        child.wait()?;
    }

    // 显式补足「意图已写、副作用尚未发生」这一分支（kill 窗口较窄，
    // 用真实 gate 写几条只有 ToolIntent 的记录确保恢复规则被验证到）。
    {
        let client = GateClient::new(&socket);
        for i in 0..3 {
            let key = format!("pending-{i}");
            client.begin(
                &key,
                &format!("git push origin {key}"),
                SideEffectClass::ExternalVerifiable,
                &key,
                3,
            )?;
            // 故意不 execute、不 complete：模拟在副作用发生前被 kill
        }
    }
    drop(server); // driver 掉线，gate 停止；日志由本进程持有

    // 接管：pc 从副本集中恢复所有只有意图、没有完成记录的调用
    let report = {
        let mut l = log.lock().unwrap();
        recover_all(&mut l, &dir, session)?
    };
    assert!(
        report.redone_once > 0,
        "应覆盖「远端没做过、重做一次」的情形: {report:?}"
    );
    assert!(
        report.verified_done > 0,
        "应覆盖「远端已做、只补完成标记不重做」的情形: {report:?}"
    );
    assert!(
        report.awaiting_user > 0,
        "应覆盖「不可核对、不自动重做、通知客户端」的情形: {report:?}"
    );
    assert_eq!(report.internal_pending, 0);

    // 核心断言：任何幂等键在远端最多出现一次 → 不重复 push / 不重复发消息
    let remote = RemoteState { path: remote_path.clone() };
    let counts = remote.counts()?;
    for (key, count) in &counts {
        assert!(*count <= 1, "{key} 被重复执行 {count} 次");
    }

    // 日志里每个 intent_key 恰好一个终态记录（完成 或 待确认）
    let rp = session_log::replay(&log_path(&dir, session))?;
    assert!(rp.truncated_at.is_none());
    let mut terminal: BTreeMap<String, usize> = BTreeMap::new();
    for r in &rp.records {
        if matches!(r.kind, RecordKind::ToolResult | RecordKind::ClientInstruction) {
            if let Some(k) = &r.intent_key {
                *terminal.entry(k.clone()).or_default() += 1;
            }
        }
    }
    for (key, count) in &terminal {
        assert_eq!(*count, 1, "{key} 的终态记录不唯一（重复处理）");
    }
    let intents: BTreeMap<String, usize> = {
        let mut m = BTreeMap::new();
        for r in &rp.records {
            if r.kind == RecordKind::ToolIntent {
                if let Some(k) = &r.intent_key {
                    *m.entry(k.clone()).or_default() += 1;
                }
            }
        }
        m
    };
    for (key, count) in &intents {
        assert_eq!(*count, 1, "{key} 的意图记录不唯一");
        assert_eq!(terminal.get(key), Some(&1), "{key} 没有终态记录");
    }

    // 通知：不可核对操作必须通知客户端让人确认
    let notifications = std::fs::read_to_string(dir.join("notifications.jsonl"))?;
    assert_eq!(
        notifications.lines().count(),
        report.awaiting_user,
        "每个待确认操作恰好一条通知"
    );
    assert!(notifications.contains("ApprovalNeeded"));

    // 再接管一次（又一次重启）：不应再重做、再通知、再产生任何外部副作用
    let report2 = {
        let mut l = log.lock().unwrap();
        recover_all(&mut l, &dir, session)?
    };
    assert_eq!(report2, RecoveryReport::default(), "反复接管不能重复处理");
    assert_eq!(remote.counts()?, counts, "第二次接管不能产生新的外部副作用");

    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "docs/02 外部副作用验收通过：{} 次随机 SIGKILL，\
         verified_done={} redone_once={} awaiting_user={}，\
         remote 侧 {} 个幂等键全部 <=1 次，二次接管无新增副作用",
        n, report.verified_done, report.redone_once, report.awaiting_user, counts.len()
    );
    Ok(())
}
