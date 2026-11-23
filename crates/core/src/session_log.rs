//! 只追加会话日志：落盘、重放、残缺尾部截断。
//!
//! 文档 02「会话日志与工作区的一致性」要求：工具结果和 `workspace = T`
//! 写进同一个会话批次，一次落盘天然原子。这里的「一次落盘」就是一帧
//! `write_all` + `sync_all`；`kill -9` 打断到一半时，长度前缀与 crc 会
//! 让重放识别出残缺帧并截断，不会把半条记录当成已提交。

use anyhow::{Context, Result, bail};
use jita_protocol::{
    self as proto, Epoch, MAGIC, MAX_FRAME_BYTES, Record, RecordKind, Seq,
};
use serde_json::Value;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone)]
pub struct Replay {
    pub records: Vec<Record>,
    /// 有效日志的字节长度（含 8 字节 MAGIC）
    pub valid_len: u64,
    /// 残缺帧的起始偏移；`open` 会把文件截断到这里
    pub truncated_at: Option<u64>,
    pub next_seq: Seq,
    pub epoch: Epoch,
}

pub struct SessionLog {
    file: File,
    #[allow(dead_code)]
    path: PathBuf,
    session_id: String,
    next_seq: Seq,
    epoch: Epoch,
    /// 日志的内存镜像：每条记录都是「先落盘 fsync、再 push」。
    /// 重启时由 `replay` 从文件重建，所以持久化仍是唯一真相；
    /// 有了它，`SessionLoader::load` 不必每步全量反序列化（避免 O(n²)）。
    records: Vec<Record>,
}

/// 独立读一遍日志，校验每一帧与单写者不变量。
pub fn replay(path: &Path) -> Result<Replay> {
    let mut buf = Vec::new();
    File::open(path)
        .with_context(|| format!("open {}", path.display()))?
        .read_to_end(&mut buf)?;

    if buf.len() < MAGIC.len() {
        return Ok(Replay {
            records: Vec::new(),
            valid_len: 0,
            truncated_at: Some(0),
            next_seq: 0,
            epoch: 0,
        });
    }
    if &buf[..MAGIC.len()] != MAGIC {
        bail!("{}: bad magic (not a harness session log)", path.display());
    }

    let mut off = MAGIC.len();
    let mut records = Vec::new();
    let mut truncated_at = None;
    while off < buf.len() {
        if buf.len() - off < 8 {
            truncated_at = Some(off as u64);
            break;
        }
        let len = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if len > MAX_FRAME_BYTES || off + 8 + len > buf.len() {
            truncated_at = Some(off as u64);
            break;
        }
        match proto::decode_frame(&buf[off..off + 8 + len]) {
            Ok(r) => {
                records.push(r);
                off += 8 + len;
            }
            Err(_) => {
                truncated_at = Some(off as u64);
                break;
            }
        }
    }

    proto::validate_chain(&records).context("session log chain invariant violated")?;
    let next_seq = records.len() as Seq;
    let epoch = records.last().map(|r| r.epoch).unwrap_or(0);
    Ok(Replay {
        records,
        valid_len: off as u64,
        truncated_at,
        next_seq,
        epoch,
    })
}

impl SessionLog {
    /// 打开（或创建）会话日志，自动修复 `kill -9` 留下的残缺尾部。
    pub fn open(
        path: impl AsRef<Path>,
        session_id: &str,
        default_epoch: Epoch,
    ) -> Result<(Self, Replay)> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("open {}", path.display()))?;

        if file.metadata()?.len() < MAGIC.len() as u64 {
            file.set_len(0)?;
            file.write_all(MAGIC)?;
            file.sync_all()?;
        } else {
            let mut magic = [0u8; 8];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(&mut magic)?;
            if &magic != MAGIC {
                bail!("{}: bad magic", path.display());
            }
        }

        let mut rp = replay(&path)?;
        if let Some(off) = rp.truncated_at {
            file.set_len(off)?;
            file.sync_all()?;
            rp.valid_len = off;
        }
        file.seek(SeekFrom::End(0))?;

        let epoch = if rp.records.is_empty() {
            default_epoch
        } else {
            rp.epoch
        };
        let records = rp.records.clone();
        Ok((
            Self {
                file,
                path,
                session_id: session_id.to_owned(),
                next_seq: rp.next_seq,
                epoch,
                records,
            },
            rp,
        ))
    }

    pub fn next_seq(&self) -> Seq {
        self.next_seq
    }

    pub fn epoch(&self) -> Epoch {
        self.epoch
    }

    /// 接管后切到 coordinator 发来的新 epoch，并在日志里留下 EpochBarrier。
    /// 之后所有记录的 epoch 都是新值；旧 driver 的批次会被热备拒收。
    pub fn set_epoch(&mut self, epoch: Epoch) -> Result<()> {
        self.set_epoch_with(epoch, serde_json::Map::new())
    }

    /// 同 `set_epoch`，并在 EpochBarrier 里记下谁接手、从谁接管等说明
    /// （`driver` / `takeover_from` / `claimed_from` / `forked`），供客户端展示。
    pub fn set_epoch_with(
        &mut self,
        epoch: Epoch,
        mut info: serde_json::Map<String, serde_json::Value>,
    ) -> Result<()> {
        if epoch <= self.epoch {
            bail!("epoch 必须递增：{} -> {}", self.epoch, epoch);
        }
        self.epoch = epoch;
        info.insert("epoch".into(), epoch.into());
        self.append(RecordKind::EpochBarrier, serde_json::Value::Object(info), |_| {})?;
        Ok(())
    }

    /// 已提交记录的只读视图（与落盘内容一致）。
    pub fn records(&self) -> &[Record] {
        &self.records
    }

    /// 追加一条记录并返回它。`sync_all` 返回后才算已提交，`next_seq` 才前进。
    pub fn append(
        &mut self,
        kind: RecordKind,
        payload: Value,
        decorate: impl FnOnce(&mut Record),
    ) -> Result<Record> {
        let mut record = Record::new(
            self.next_seq,
            self.epoch,
            &self.session_id,
            now_ms(),
            kind,
            payload,
        );
        decorate(&mut record);
        let frame = proto::encode_frame(&record);
        self.file.seek(SeekFrom::End(0))?;
        self.file.write_all(&frame)?;
        self.file.sync_all()?;
        self.next_seq += 1;
        self.records.push(record.clone());
        Ok(record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jita_protocol::SideEffectClass;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "jita-log-{}-{}-{}",
            name,
            std::process::id(),
            now_ms()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn append_replay_roundtrip() {
        let p = tmp("roundtrip");
        let (mut log, rp) = SessionLog::open(&p, "s1", 0).unwrap();
        assert!(rp.records.is_empty());
        for i in 0..5u64 {
            log.append(
                RecordKind::ToolIntent,
                serde_json::json!({"i": i}),
                |r| {
                    r.intent_key = Some(format!("k{i}"));
                    r.side_effect = Some(SideEffectClass::Internal);
                },
            )
            .unwrap();
        }
        let rp = replay(&p).unwrap();
        assert_eq!(rp.records.len(), 5);
        assert_eq!(rp.next_seq, 5);
        assert!(rp.truncated_at.is_none());
        for (i, r) in rp.records.iter().enumerate() {
            assert_eq!(r.seq, i as Seq);
            assert_eq!(r.intent_key.as_deref(), Some(format!("k{i}").as_str()));
        }
    }

    #[test]
    fn torn_tail_is_detected_and_truncated() {
        let p = tmp("torn");
        {
            let (mut log, _) = SessionLog::open(&p, "s1", 0).unwrap();
            log.append(RecordKind::UserMessage, serde_json::json!({"hi": 1}), |_| {})
                .unwrap();
        }
        // 模拟 kill -9 写了一半：追加一个不完整的帧
        let good = proto::encode_frame(&Record::new(
            1,
            0,
            "s1",
            0,
            RecordKind::UserMessage,
            serde_json::json!({"partial": true}),
        ));
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(&good[..good.len() - 7]).unwrap();
        f.sync_all().unwrap();

        let rp = replay(&p).unwrap();
        assert_eq!(rp.records.len(), 1, "残缺帧不能被当成已提交记录");
        assert!(rp.truncated_at.is_some());

        // open 会自动截断残缺尾巴，之后可以正常续写
        let (mut log, rp2) = SessionLog::open(&p, "s1", 0).unwrap();
        assert_eq!(rp2.records.len(), 1);
        log.append(RecordKind::UserMessage, serde_json::json!({"ok": 1}), |_| {})
            .unwrap();
        let rp3 = replay(&p).unwrap();
        assert_eq!(rp3.records.len(), 2);
        assert!(rp3.truncated_at.is_none());
        assert_eq!(rp3.records[1].seq, 1, "seq 复用被截断记录的编号");
    }

    #[test]
    fn crc_corruption_is_not_accepted() {
        let p = tmp("crc");
        let (mut log, _) = SessionLog::open(&p, "s1", 0).unwrap();
        log.append(RecordKind::UserMessage, serde_json::json!({"hi": 1}), |_| {})
            .unwrap();
        let len = std::fs::metadata(&p).unwrap().len();
        let mut bytes = std::fs::read(&p).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&p, &bytes).unwrap();
        assert_eq!(std::fs::metadata(&p).unwrap().len(), len);
        let rp = replay(&p).unwrap();
        assert!(rp.records.is_empty(), "crc 坏掉的帧必须被丢弃");
        assert!(rp.truncated_at.is_some());
    }
}
