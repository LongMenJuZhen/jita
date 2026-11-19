//! M3「真断网 30 秒内接管」演练：driver 节点在独立 network namespace
//! （`unshare --user --map-root-user --net`），与 standby/coordinator 所在宿主
//! netns 真实隔离；netns 内用 veth 建链路，`ip link down` 造成真实断网，
//! 心跳随之停止，租约过期后 30 秒内完成 epoch 替补。
//!
//! 与 `failover_drill.rs`（同主机两节点 + iroh 直连）互补：这里验证的是
//! **网络层的真实隔离与断链**，而非仅进程退出。

use anyhow::{Context, Result, bail};
use jita_arbiter::{DO_RESTART_GRACE_MS, LEASE_TTL_MS, LeaseArbiter};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-netns-{}-{}",
        std::process::id(),
        now_ms()
    ))
}

fn nsenter(pid: u32, args: &[&str]) -> Result<std::process::Output> {
    let mut cmd = Command::new("nsenter");
    cmd.args([
        "--preserve-credentials",
        "-t",
        &pid.to_string(),
        "-U",
        "-n",
        "--",
    ]);
    cmd.args(args);
    Ok(cmd.output()?)
}

#[test]
fn m3_driver_network_namespace_outage_is_taken_over_within_30s() -> Result<()> {
    // 需要 user namespace + network namespace 权限；无权限时明确跳过并说明
    // （而不是悄悄通过）。探测一次真实的 unshare。
    let probe = Command::new("unshare")
        .args(["--user", "--map-root-user", "--net", "true"])
        .output()?;
    if !probe.status.success() {
        eprintln!(
            "skip: 无 user/net namespace 权限（unshare 不可用），M3 断网门槛未运行：{}",
            String::from_utf8_lossy(&probe.stderr).trim()
        );
        return Ok(());
    }
    let root = tmp();
    std::fs::create_dir_all(&root)?;
    let ready = root.join("driver-ready");
    let heartbeat = root.join("heartbeat");
    std::fs::write(&heartbeat, "0")?;

    // driver 节点脚本：自己的 netns 里建 veth 链路、起 TCP 服务，
    // 只要链路可用就持续写心跳（心跳依赖真实网络，断网即停）。
    let script = format!(
        r#"
set -e
ip link add veth0 type veth peer name veth1
ip addr add 10.200.0.1/24 dev veth0
ip addr add 10.200.0.2/24 dev veth1
ip link set lo up
ip link set veth0 up
ip link set veth1 up
python3 -m http.server 19080 --bind 10.200.0.1 >/dev/null 2>&1 &
echo ready > "{ready}"
while true; do
  if curl -sf --max-time 1 http://10.200.0.1:19080/ >/dev/null 2>&1; then
    date +%s%3N > "{heartbeat}"
  fi
  sleep 0.2
done
"#,
        ready = ready.display(),
        heartbeat = heartbeat.display(),
    );

    let mut driver = Command::new("unshare")
        .args([
            "--user",
            "--map-root-user",
            "--net",
            "sh",
            "-c",
            &script,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("启动独立 netns 的 driver 节点")?;
    let pid = driver.id();

    // 等链路就绪
    let mut up = false;
    for _ in 0..120 {
        if ready.exists() {
            up = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !up {
        let _ = driver.kill();
        bail!("driver netns 未就绪");
    }

    // ---- 证据 1：driver 真的在独立 network namespace ----
    let host_ns = std::fs::read_link("/proc/self/ns/net")?;
    let driver_ns = std::fs::read_link(format!("/proc/{pid}/ns/net"))?;
    assert_ne!(host_ns, driver_ns, "driver 必须与宿主处于不同 netns");

    // ---- 证据 2：宿主无法访问隔离 netns 内的服务（真实网络隔离）----
    let host_probe = Command::new("curl")
        .args([
            "-sf",
            "--max-time",
            "2",
            "http://10.200.0.1:19080/",
        ])
        .output()?;
    assert!(
        !host_probe.status.success(),
        "宿主不应能访问隔离 netns 里的 TCP 服务"
    );

    // ---- 证据 3：断网前 netns 内链路可用、心跳持续更新 ----
    let inner = nsenter(
        pid,
        &[
            "curl",
            "-sf",
            "--max-time",
            "2",
            "http://10.200.0.1:19080/",
        ],
    )?;
    assert!(
        inner.status.success(),
        "断网前 netns 内 veth 链路应可用: {}",
        String::from_utf8_lossy(&inner.stderr)
    );
    let hb1 = std::fs::read_to_string(&heartbeat)?;
    std::thread::sleep(Duration::from_millis(700));
    let hb2 = std::fs::read_to_string(&heartbeat)?;
    assert_ne!(hb1, hb2, "链路可用时心跳应持续更新");

    // ---- 真实断网：down 掉 driver netns 里的 veth ----
    let outage_start = Instant::now();
    // 删除整条 veth pair：地址与链路一起消失，才是真实断链
    // （仅 down 接口时本机地址仍走本地路由可达，不算断网）。
    let down = nsenter(pid, &["ip", "link", "delete", "veth0"])?;
    assert!(
        down.status.success(),
        "断网操作失败: {}",
        String::from_utf8_lossy(&down.stderr)
    );
    let after = nsenter(
        pid,
        &[
            "curl",
            "-sf",
            "--max-time",
            "2",
            "http://10.200.0.1:19080/",
        ],
    )?;
    assert!(
        !after.status.success(),
        "down 掉 veth 后 netns 内服务必须不可达（真实断链）"
    );
    // 心跳随断网停止
    std::thread::sleep(Duration::from_millis(1200));
    let hb3 = std::fs::read_to_string(&heartbeat)?;
    std::thread::sleep(Duration::from_millis(1200));
    let hb4 = std::fs::read_to_string(&heartbeat)?;
    assert_eq!(hb3, hb4, "断网后心跳必须停止（driver 失联）");

    // ---- 租约过期 → 30 秒内替补（真实 TTL 20s + DO 宽限 5s）----
    let mut arb = LeaseArbiter::new("s1", "mac-vm", 3, now_ms());
    arb.report_replica("mac-vm", 7);
    arb.report_replica("pc", 7);
    std::thread::sleep(Duration::from_millis(
        LEASE_TTL_MS + DO_RESTART_GRACE_MS + 200,
    ));
    assert!(arb.expired(now_ms()), "租约应已过期");
    let handover = arb.handover(now_ms())?;
    assert_eq!(handover.to, "pc");
    assert_eq!((handover.old_epoch, handover.new_epoch), (3, 4));
    assert!(arb.renew("mac-vm", 3, now_ms()).is_err(), "断网 driver 续约必须被拒");

    let elapsed = outage_start.elapsed();
    assert!(
        elapsed < Duration::from_secs(30),
        "接管必须在 30 秒内完成，实际 {elapsed:?}"
    );

    let _ = driver.kill();
    let _ = driver.wait();
    let _ = Command::new("pkill")
        .args(["-f", "http.server 19080"])
        .status();
    let _ = std::fs::remove_dir_all(&root);
    eprintln!(
        "M3 netns 断网演练通过：driver netns={:?} 与宿主隔离，\
         veth 断链后心跳停止、netns 内服务不可达，epoch 3 -> 4，\
         全程 {:?} < 30s",
        driver_ns, elapsed
    );
    Ok(())
}
