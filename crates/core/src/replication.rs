//! M2 节点间复制（文档 01/02）。
//!
//! 自定义复制协议：driver 把会话批次（原始日志帧 + 工作区快照）直接推给热备，
//! 顺序规则是「先推快照，再推引用它的批次」；热备按 seq 断点续传，重连后
//! 自动追平。验收门槛：热备在每个 seq 上与 driver 逐字节一致。
//!
//! 当前传输层用本地目录模拟点对点链路（可验证「重连后追平」），接 iroh QUIC
//! 时只需替换 `Batch` 的收发两端；协议与校验逻辑不变。快照用 `git archive`
//! 传内容，git tree hash 由内容决定，热备 `git add -A && write-tree` 会重建出
//! 与 driver 完全相同的 T（文档 02 的 `refs/harness/<session>/latest` 对象推送
//! 在接真实 git 协议时替换这一层）。

use anyhow::{Context, Result, bail};
use jita_protocol::{Epoch, MAGIC, Record, Seq, decode_frame};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::checkpoint::Checkpointer;
use crate::session_log;

/// 一个复制批次：恰好对应一条会话记录（seq 单调递增）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Batch {
    pub session_id: String,
    pub first_seq: Seq,
    pub last_seq: Seq,
    /// 发租约时 coordinator 分配的 epoch；热备拒收小于当前值的批次
    pub epoch: Epoch,
    /// 原始日志帧字节（长度前缀 + crc + json）。热备直接追加，
    /// 因此两边日志文件逐字节一致。
    pub frames: Vec<u8>,
    /// 该批次引用的工作区 tree；快照先于批次到达
    pub workspace_tree: Option<String>,
    /// `git archive <tree>` 的输出，用于把热备工作区还原到该检查点
    pub snapshot_tar: Option<Vec<u8>>,
    /// 该批次引用的浏览器检查点 B 的加密状态文件（`browser-state/<B>.age`）。
    /// 与快照同理先于批次落盘，热备接管后不用重新登录（文档 03）。
    #[serde(default)]
    pub browser_blob: Option<BrowserBlob>,
    /// driver 续跑这个会话所用的参数（steps、是否进容器等），热备接管时照此
    /// 启动 agent 循环。core 不解释其内容。
    #[serde(default)]
    pub run: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BrowserBlob {
    pub hash: String,
    pub encrypted: Vec<u8>,
}

/// 浏览器检查点文件在会话目录里的位置（与 `BrowserManager` 一致）。
pub fn browser_blob_path(dir: &Path, hash: &str) -> PathBuf {
    dir.join("browser-state").join(format!("{hash}.age"))
}

/// 热备应用一个批次的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// 已追加，`next` 是下一个期望的 seq
    Appended { next: Seq },
    /// 已有且逐字节相同（重连后 driver 重发），`next` 不变
    Duplicate { next: Seq },
    /// 缺口：driver 应从 `next` 重发
    Gap { next: Seq },
    /// 本地在该 seq 已有不同内容、且对方 epoch 更新：本地多出的部分已另存为
    /// 分叉会话，日志截到公共前缀后追加了新批次（文档 02「旧 driver 回来了」）
    Forked { fork_session: String, next: Seq },
}

pub fn batch_path(sync_dir: &Path, seq: Seq) -> PathBuf {
    sync_dir.join(format!("{seq:012}.batch"))
}

/// 把日志文件按帧切成 `(起始, 结束)` 偏移，供 driver 按 seq 取原始字节。
pub fn frame_ranges(log: &[u8]) -> Result<Vec<(usize, usize)>> {
    if log.len() < MAGIC.len() {
        return Ok(Vec::new());
    }
    if &log[..MAGIC.len()] != MAGIC {
        bail!("不是 harness 会话日志");
    }
    let mut off = MAGIC.len();
    let mut ranges = Vec::new();
    while off < log.len() {
        if off + 8 > log.len() {
            bail!("日志尾部有残缺帧");
        }
        let len = u32::from_le_bytes(log[off..off + 4].try_into().unwrap()) as usize;
        let end = off + 8 + len;
        if end > log.len() {
            bail!("日志尾部有残缺帧");
        }
        ranges.push((off, end));
        off = end;
    }
    Ok(ranges)
}

/// 从 driver 日志里按 seq 构造一个复制批次（本地目录传输与 iroh 传输共用）。
/// 快照用 `git archive` 内嵌进批次，保证「快照先于引用它的批次到达」。
pub fn build_batch(
    log_path: &Path,
    seq: Seq,
    session_id: &str,
    workspace: &Path,
) -> Result<Batch> {
    let bytes = std::fs::read(log_path).context("读取 driver 日志")?;
    let ranges = frame_ranges(&bytes)?;
    if seq as usize >= ranges.len() {
        bail!("seq {seq} 超出日志范围");
    }
    let (a, b) = ranges[seq as usize];
    let frame = bytes[a..b].to_vec();
    let record: Record = decode_frame(&frame)?;

    let (workspace_tree, snapshot_tar) = match &record.workspace {
        Some(tree) => {
            let out = Command::new("git")
                .args(["-C"])
                .arg(workspace)
                .args(["archive", tree])
                .output()
                .context("git archive")?;
            if !out.status.success() {
                bail!("git archive {tree} 失败: {}", String::from_utf8_lossy(&out.stderr));
            }
            (Some(tree.clone()), Some(out.stdout))
        }
        None => (None, None),
    };
    let browser_blob = match (&record.browser, log_path.parent()) {
        (Some(hash), Some(dir)) => {
            let path = browser_blob_path(dir, hash);
            let encrypted = std::fs::read(&path)
                .with_context(|| format!("读取浏览器检查点 {}", path.display()))?;
            Some(BrowserBlob { hash: hash.clone(), encrypted })
        }
        _ => None,
    };

    Ok(Batch {
        session_id: session_id.to_owned(),
        first_seq: seq,
        last_seq: seq,
        epoch: record.epoch,
        frames: frame,
        workspace_tree,
        snapshot_tar,
        browser_blob,
        run: None,
    })
}

/// driver 侧：把新记录导出成按 seq 编号的批次文件。
pub struct DriverReplicator {
    pub sync_dir: PathBuf,
    pub session_id: String,
    pub workspace: PathBuf,
    pub last_sent: Option<Seq>,
}

impl DriverReplicator {
    pub fn new(sync_dir: &Path, session_id: &str, workspace: &Path) -> Result<Self> {
        std::fs::create_dir_all(sync_dir)?;
        Ok(Self {
            sync_dir: sync_dir.to_owned(),
            session_id: session_id.to_owned(),
            workspace: workspace.to_owned(),
            last_sent: None,
        })
    }

    /// 推送到 `up_to_seq`（不含）为止，返回本次推送的批次数。
    pub fn push_up_to(&mut self, log_path: &Path, up_to_seq: Seq) -> Result<usize> {
        let ranges = frame_ranges(&std::fs::read(log_path).context("读取 driver 日志")?)?;
        let mut pushed = 0;
        loop {
            let seq = self.last_sent.map(|s| s + 1).unwrap_or(0);
            if seq >= up_to_seq || seq as usize >= ranges.len() {
                break;
            }
            let batch = build_batch(log_path, seq, &self.session_id, &self.workspace)?;
            // 「先推快照，再推引用它的批次」：快照已内嵌在同一个批次里，
            // 热备应用时严格按先解包、再追加日志帧的顺序。
            std::fs::write(batch_path(&self.sync_dir, seq), serde_json::to_vec(&batch)?)?;
            self.last_sent = Some(seq);
            pushed += 1;
        }
        Ok(pushed)
    }

    /// 一次性推送当前日志的全部新记录。
    pub fn push_all(&mut self, log_path: &Path) -> Result<usize> {
        let ranges = frame_ranges(&std::fs::read(log_path)?)?;
        self.push_up_to(log_path, ranges.len() as Seq)
    }
}

/// standby 侧：按 seq 顺序应用批次，缺批次时停下来等待（重连后自动追平）。
pub struct StandbyReplicator {
    pub sync_dir: PathBuf,
    pub session_id: String,
    pub log_path: PathBuf,
    pub workspace: PathBuf,
    pub checkpointer: Checkpointer,
    pub last_applied: Option<Seq>,
    /// 当前认可的 epoch；旧 driver 的批次一律拒收（文档 02「两道保险」）
    pub current_epoch: Epoch,
}

impl StandbyReplicator {
    pub fn new(sync_dir: &Path, session_id: &str, dir: &Path, workspace: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let checkpointer = Checkpointer::new(workspace, dir)?;
        let log_path = crate::log_path(dir, session_id);
        // 已应用进度从自己的日志推断，重连后从断点续传
        let rp = if log_path.exists() {
            session_log::replay(&log_path)?
        } else {
            session_log::Replay {
                records: Vec::new(),
                valid_len: 0,
                truncated_at: Some(0),
                next_seq: 0,
                epoch: 0,
            }
        };
        Ok(Self {
            sync_dir: sync_dir.to_owned(),
            session_id: session_id.to_owned(),
            log_path,
            workspace: workspace.to_owned(),
            checkpointer,
            last_applied: if rp.next_seq > 0 {
                Some(rp.next_seq - 1)
            } else {
                None
            },
            current_epoch: rp.epoch,
        })
    }

    pub fn last_seq(&self) -> Seq {
        self.last_applied.map(|s| s + 1).unwrap_or(0)
    }

    /// 接管：coordinator 发来新租约后，热备成为新 driver。
    /// 从自己的副本打开会话日志，写入 EpochBarrier，之后所有记录带新 epoch。
    pub fn promote(&mut self, new_epoch: Epoch) -> Result<crate::session_log::SessionLog> {
        self.promote_with(new_epoch, serde_json::Map::new())
    }

    /// 同 `promote`，EpochBarrier 里带上接管说明（新 driver、原 driver、从哪个 seq 继续）。
    pub fn promote_with(
        &mut self,
        new_epoch: Epoch,
        info: serde_json::Map<String, serde_json::Value>,
    ) -> Result<crate::session_log::SessionLog> {
        let (mut log, _) = crate::session_log::SessionLog::open(
            &self.log_path,
            &self.session_id,
            new_epoch,
        )?;
        log.set_epoch_with(new_epoch, info)?;
        self.current_epoch = new_epoch;
        Ok(log)
    }

    pub fn sync(&mut self) -> Result<Seq> {
        loop {
            let next = self.last_seq();
            let path = batch_path(&self.sync_dir, next);
            if !path.exists() {
                break; // 缺口：等 driver 补上，重连后自动追平
            }
            let batch: Batch = serde_json::from_slice(&std::fs::read(&path)?)?;
            if batch.first_seq != next || batch.last_seq != next {
                bail!("批次 seq 不连续: 期望 {next}，收到 {}..{}", batch.first_seq, batch.last_seq);
            }
            self.apply(&batch)?;
        }
        Ok(self.last_seq())
    }

    /// 应用一个批次（iroh 直推与本地目录传输共用）。顺序严格是：
    /// 校验 epoch → 还原快照 / 浏览器状态 → 追加日志帧 → 校验链与 seq。
    pub fn apply(&mut self, batch: &Batch) -> Result<Applied> {
        if batch.first_seq != batch.last_seq {
            bail!("只支持单条记录的批次：{}..{}", batch.first_seq, batch.last_seq);
        }
        let next = self.last_seq();
        let seq = batch.first_seq;
        if seq > next {
            return Ok(Applied::Gap { next });
        }
        // 已有且逐字节相同：与 epoch 无关，直接确认（追平时从头比对会经过旧 epoch 的公共历史）
        let existing = if seq < next {
            let bytes = std::fs::read(&self.log_path)?;
            let ranges = frame_ranges(&bytes)?;
            let (a, b) = ranges[seq as usize];
            if bytes[a..b] == batch.frames[..] {
                return Ok(Applied::Duplicate { next });
            }
            Some((bytes, a, b))
        } else {
            None
        };
        // 第一道保险：热备拒收旧 epoch 的批次（旧 driver 没死透时）
        if batch.epoch < self.current_epoch {
            bail!(
                "拒收旧 epoch 批次：{} < 当前 {}（session {}）",
                batch.epoch,
                self.current_epoch,
                batch.session_id
            );
        }
        let mut fork_session = None;
        if let Some((bytes, a, b)) = existing {
            let local: Record = decode_frame(&bytes[a..b])?;
            if local.epoch >= batch.epoch {
                bail!(
                    "seq {seq} 上内容不同但 epoch 未变（本地 {}，对方 {}），拒绝覆盖",
                    local.epoch,
                    batch.epoch
                );
            }
            // 同一 seq 内容不同：本节点是回来的旧 driver，持有对方没有的提交。
            // 新 epoch 的历史为准；本地多出的部分完整另存为分叉会话，不丢弃。
            let fork = format!("{}-fork{seq}", self.session_id);
            let fork_path = crate::log_path(
                self.log_path.parent().unwrap_or_else(|| Path::new(".")),
                &fork,
            );
            std::fs::copy(&self.log_path, &fork_path).context("另存分叉会话")?;
            let f = std::fs::OpenOptions::new().write(true).open(&self.log_path)?;
            f.set_len(a as u64)?;
            f.sync_all()?;
            self.last_applied = seq.checked_sub(1);
            fork_session = Some(fork);
        }
        if batch.epoch > self.current_epoch {
            self.current_epoch = batch.epoch; // 新 driver 接管
        }

        // 1) 先还原快照（快照对象永远比引用它的会话提交先到达）
        if let Some(tar) = &batch.snapshot_tar {
            self.apply_snapshot(tar, batch.workspace_tree.as_deref())?;
        }
        if let Some(blob) = &batch.browser_blob {
            let dir = self.log_path.parent().unwrap_or_else(|| Path::new("."));
            let path = browser_blob_path(dir, &blob.hash);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, &blob.encrypted)?;
        }
        // 2) 再追加引用它的批次
        self.append_frames(&batch.frames)?;
        // 3) 校验链完整、seq 对齐
        let rp = session_log::replay(&self.log_path)?;
        if rp.next_seq != seq + 1 {
            bail!("应用批次 {seq} 后 seq 不对齐: {}", rp.next_seq);
        }
        self.last_applied = Some(seq);
        let next = seq + 1;
        Ok(match fork_session {
            Some(fork_session) => Applied::Forked { fork_session, next },
            None => Applied::Appended { next },
        })
    }

    fn apply_snapshot(&self, tar: &[u8], expected_tree: Option<&str>) -> Result<()> {
        for entry in std::fs::read_dir(&self.workspace)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy() == ".git" {
                continue;
            }
            let p = entry.path();
            if p.is_dir() {
                std::fs::remove_dir_all(p)?;
            } else {
                std::fs::remove_file(p)?;
            }
        }
        let mut child = Command::new("tar")
            .args(["-x", "-C"])
            .arg(&self.workspace)
            .stdin(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .as_mut()
            .context("tar stdin")?
            .write_all(tar)?;
        if !child.wait()?.success() {
            bail!("tar 解包快照失败");
        }
        // 让本地 git 仓库重建出与 driver 相同的 tree（内容决定 hash）
        let rebuilt = self.checkpointer.snapshot()?;
        if let Some(expected) = expected_tree {
            if rebuilt != expected {
                bail!("快照重建的 tree 不一致: {rebuilt} != {expected}");
            }
        }
        Ok(())
    }

    fn append_frames(&self, frames: &[u8]) -> Result<()> {
        use std::fs::OpenOptions;
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)?;
        if f.metadata()?.len() < MAGIC.len() as u64 {
            f.write_all(MAGIC)?;
        }
        f.write_all(frames)?;
        f.sync_all()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_log::SessionLog;
    use jita_protocol::{RecordKind, SideEffectClass, encode_frame};
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "jita-repl-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn m2_replica_is_byte_identical_at_every_seq() {
        let root = tmp("seq");
        let driver_dir = root.join("driver");
        let standby_dir = root.join("standby");
        let sync_dir = root.join("sync");
        let driver_ws = root.join("driver-ws");
        let standby_ws = root.join("standby-ws");
        std::fs::create_dir_all(&driver_ws).unwrap();
        let cp = Checkpointer::new(&driver_ws, &driver_dir).unwrap();
        let driver_log = crate::log_path(&driver_dir, "s1");
        let (mut log, _) = SessionLog::open(&driver_log, "s1", 0).unwrap();

        let mut drv = DriverReplicator::new(&sync_dir, "s1", &driver_ws).unwrap();
        let mut stb =
            StandbyReplicator::new(&sync_dir, "s1", &standby_dir, &standby_ws).unwrap();

        // 边写边推：每个 seq 都 push + sync + 逐字节核对
        let total = 12;
        for i in 0..total {
            // 每隔几步打一个检查点，模拟工具结果 + workspace = T 同批次
            let tree = if i % 3 == 2 {
                std::fs::write(driver_ws.join(format!("f{i}.txt")), format!("v{i}\n")).unwrap();
                Some(cp.snapshot().unwrap())
            } else {
                None
            };
            log.append(
                if tree.is_some() {
                    RecordKind::ToolResult
                } else {
                    RecordKind::UserMessage
                },
                json!({"i": i}),
                |r| {
                    r.intent_key = Some(format!("k{i}"));
                    r.side_effect = Some(SideEffectClass::Internal);
                    r.workspace = tree;
                },
            )
            .unwrap();

            let seq = (i + 1) as Seq;
            drv.push_up_to(&driver_log, seq).unwrap();
            stb.sync().unwrap();
            assert_eq!(stb.last_seq(), seq);
            let a = std::fs::read(&driver_log).unwrap();
            let b = std::fs::read(&stb.log_path).unwrap();
            assert_eq!(a, b, "seq {seq} 上热备与 driver 逐字节不一致");
        }

        // 断线重连：driver 又推了新批次但热备暂时不 sync，之后一次追平
        log.append(RecordKind::UserMessage, json!({"after": "reconnect"}), |_| {})
            .unwrap();
        drv.push_all(&driver_log).unwrap();
        assert_eq!(stb.last_seq(), total as Seq, "断线期间不应凭空追平");
        stb.sync().unwrap();
        assert_eq!(
            std::fs::read(&driver_log).unwrap(),
            std::fs::read(&stb.log_path).unwrap(),
            "重连后应自动追平且逐字节一致"
        );

        // 快照还原：最后一个检查点对应的文件应出现在热备工作区
        let rp = session_log::replay(&stb.log_path).unwrap();
        let last_tree = rp
            .records
            .iter()
            .rev()
            .find_map(|r| r.workspace.clone())
            .unwrap();
        assert_eq!(cp.snapshot().unwrap().len(), 40);
        assert!(standby_ws.join("f11.txt").exists(), "热备应已还原检查点文件");
        let _ = std::fs::remove_dir_all(&root);
        println!("M2 逐 seq 一致 + 断线重连追平通过，最后检查点 {last_tree}");
    }

    /// 浏览器检查点 B 的加密状态文件随批次到达热备，接管后不用重新登录（文档 03）。
    #[test]
    fn m3_browser_state_blob_travels_with_its_batch() {
        let root = tmp("browser");
        let (ddir, sdir, dws, sws) =
            (root.join("d"), root.join("s"), root.join("dws"), root.join("sws"));
        std::fs::create_dir_all(&dws).unwrap();
        let driver_log = crate::log_path(&ddir, "s1");
        let (mut log, _) = SessionLog::open(&driver_log, "s1", 0).unwrap();
        let blob = browser_blob_path(&ddir, "b123");
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, b"age-encrypted-cookies").unwrap();
        log.append(RecordKind::Checkpoint, json!({}), |r| r.browser = Some("b123".into()))
            .unwrap();
        let batch = build_batch(&driver_log, 0, "s1", &dws).unwrap();
        assert_eq!(batch.browser_blob.as_ref().map(|b| b.hash.as_str()), Some("b123"));
        let mut stb = StandbyReplicator::new(&sdir, "s1", &sdir, &sws).unwrap();
        assert_eq!(stb.apply(&batch).unwrap(), Applied::Appended { next: 1 });
        assert_eq!(
            std::fs::read(browser_blob_path(&sdir, "b123")).unwrap(),
            b"age-encrypted-cookies"
        );
        // 重发同一批次：确认为重复，不改动副本
        assert_eq!(stb.apply(&batch).unwrap(), Applied::Duplicate { next: 1 });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn m2_standby_rejects_stale_epoch_batches_after_handover() {
        let root = tmp("epoch");
        let driver_dir = root.join("driver");
        let standby_dir = root.join("standby");
        let sync_dir = root.join("sync");
        let driver_ws = root.join("driver-ws");
        let standby_ws = root.join("standby-ws");
        std::fs::create_dir_all(&driver_ws).unwrap();
        let _cp = Checkpointer::new(&driver_ws, &driver_dir).unwrap();
        let driver_log = crate::log_path(&driver_dir, "s1");
        let (mut log, _) = SessionLog::open(&driver_log, "s1", 0).unwrap();

        // driver 持有 epoch 3 的租约
        log.set_epoch(3).unwrap();
        for i in 0..3 {
            log.append(RecordKind::UserMessage, json!({"i": i}), |_| {})
                .unwrap();
        }
        let mut drv = DriverReplicator::new(&sync_dir, "s1", &driver_ws).unwrap();
        let mut stb =
            StandbyReplicator::new(&sync_dir, "s1", &standby_dir, &standby_ws).unwrap();
        drv.push_all(&driver_log).unwrap();
        stb.sync().unwrap();
        assert_eq!(stb.current_epoch, 3);
        assert_eq!(
            std::fs::read(&driver_log).unwrap(),
            std::fs::read(&stb.log_path).unwrap()
        );

        // coordinator 交接：epoch 3 -> 4，热备成为新 driver
        stb.current_epoch = 4;

        // 旧 driver 没死透，继续推 epoch 3 的批次
        let next = stb.last_seq();
        let stale_frame = encode_frame(&jita_protocol::Record::new(
            next,
            3,
            "s1",
            0,
            RecordKind::UserMessage,
            json!({"stale": true}),
        ));
        let stale = Batch {
            session_id: "s1".into(),
            first_seq: next,
            last_seq: next,
            epoch: 3,
            frames: stale_frame,
            workspace_tree: None,
            snapshot_tar: None,
            browser_blob: None,
            run: None,
        };
        std::fs::write(batch_path(&sync_dir, next), serde_json::to_vec(&stale).unwrap()).unwrap();

        let before = std::fs::read(&stb.log_path).unwrap();
        let err = stb.sync().unwrap_err();
        assert!(err.to_string().contains("拒收旧 epoch"), "实际错误: {err}");
        assert_eq!(
            std::fs::read(&stb.log_path).unwrap(),
            before,
            "被拒收的批次不能污染副本"
        );
        let _ = std::fs::remove_dir_all(&root);
        println!("M3 拒收旧 epoch 批次通过");
    }
}
