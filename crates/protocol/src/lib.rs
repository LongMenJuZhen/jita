//! 会话日志的外层格式与帧编解码。
//!
//! 设计文档 `docs/01-overview.md` / `docs/02-session-and-failover.md`：
//! - 会话是一条只追加的日志，seq 单调递增，单调直线，不需要 CRDT 或合并。
//! - seq 由当前 driver 每条记录 +1；epoch 由 coordinator 每次换写者 +1。
//! - 外层格式自己定义，goose 的 `Message` 只是 `payload` 里的内容；
//!   升级或换掉 GDK 都不用迁移日志。
//! - `workspace = T` / 浏览器状态 hash `B` 与工具结果写进同一个批次。
//!
//! 这个 crate 不依赖 tokio 或任何原生运行时，coordinator 编译到 WASM 时可直接复用。

use serde::{Deserialize, Serialize};

pub mod coordinator;
pub mod ops;

/// 客户端通知（文档 05）：正文只写事件类型，不带会话内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    AgentQuestion,
    ApprovalNeeded,
    TaskDone,
    TaskFailed,
    Failover { from: String, to: String },
    JoinRequest,
    BrowserLoginNeeded,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub session_id: String,
    pub kind: NotificationKind,
}

impl Notification {
    pub fn body(&self) -> &'static str {
        match self.kind {
            NotificationKind::AgentQuestion => "agent 提问",
            NotificationKind::ApprovalNeeded => "等待批准",
            NotificationKind::TaskDone => "任务完成",
            NotificationKind::TaskFailed => "任务失败",
            NotificationKind::Failover { .. } => "发生替补",
            NotificationKind::JoinRequest => "有新节点申请入池",
            NotificationKind::BrowserLoginNeeded => "浏览器需要人工登录",
        }
    }
}

// ------------------------------------------------- 模型提供方配置（共享契约）

/// 客户端「凭据」配置页写入、harnessd 读取的本机模型提供方配置（文档 06 / 09）。
///
/// 只存本机文件，不经 Cloudflare；节点之间的凭据同步走文档 04 的点对点机制。
/// 环境变量 `JITA_PROVIDER_*` 优先级高于这份文件。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ProviderSettings {
    /// 关闭时 harnessd 仍按 `JITA_PROVIDER_*` 环境变量 / 脚本推理运行。
    pub enabled: bool,
    /// OpenAI 兼容端点的纯 origin，如 `https://api.openai.com`、`http://127.0.0.1:11434`。
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub system_prompt: String,
    /// GDK 回合起点的用户消息（对应 `JITA_PROVIDER_PROMPT`）。
    pub kickoff_prompt: String,
    /// 主端点不可用时的降级端点。留空时仅在探测到本机 Ollama 可达后启用默认端点。
    pub fallback_base_url: String,
    pub fallback_api_key: String,
    /// 降级模型；留空时使用 `small_model`，再回退到本机 Ollama 默认小模型。
    pub fallback_model: String,
    /// 起标题、摘要、压缩等杂活优先使用的模型（同一主端点）。
    pub small_model: String,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            system_prompt: String::new(),
            kickoff_prompt: String::new(),
            fallback_base_url: String::new(),
            fallback_api_key: String::new(),
            fallback_model: String::new(),
            small_model: String::new(),
        }
    }
}

/// 直接指定配置文件路径的环境变量。
pub const PROVIDER_CONFIG_PATH_ENV: &str = "JITA_PROVIDER_CONFIG";
/// 改配置文件所在目录的环境变量。
pub const PROVIDER_CONFIG_DIR_ENV: &str = "JITA_CONFIG_DIR";
pub const PROVIDER_CONFIG_FILENAME: &str = "provider.toml";

/// 配置文件的本机路径：`JITA_PROVIDER_CONFIG` 直接指定 > `JITA_CONFIG_DIR` >
/// 默认 `$HOME/.config/jita/provider.toml`。WASM coordinator 没有本机文件，
/// 这个函数只在 native 目标编译。
#[cfg(not(target_arch = "wasm32"))]
pub fn provider_config_path() -> std::path::PathBuf {
    if let Some(p) = std::env::var_os(PROVIDER_CONFIG_PATH_ENV) {
        return std::path::PathBuf::from(p);
    }
    let dir = std::env::var_os(PROVIDER_CONFIG_DIR_ENV)
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|h| std::path::PathBuf::from(h).join(".config").join("jita"))
        })
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    dir.join(PROVIDER_CONFIG_FILENAME)
}

pub const MAGIC: &[u8; 8] = b"HARNESS1";
pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

pub type Seq = u64;
pub type Epoch = u64;

/// 一个回合的可衡量指标（文档 00「速度」）。
///
/// 通过 `Record::metrics` 以 `#[serde(default)]` 挂在已有日志记录上：旧日志
/// 没有这个字段也能正常解析，新增字段又不改变记录条数与 seq。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskMetrics {
    /// 模型往返次数：发往模型端点的 HTTP 请求次数（含失败响应与 goose
    /// 内部重试）。端点可达时与它实际收到的请求数一致。
    pub model_round_trips: u64,
    /// 所有模型请求（含失败与降级）的累计耗时。
    pub model_duration_ms: u64,
    /// 成功提交结果记录的工具调用次数。
    pub tool_calls: u64,
    /// 工具执行累计耗时。
    pub tool_duration_ms: u64,
    /// 从首条用户消息到本快照的耗时。
    pub task_duration_ms: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    UserMessage,
    AssistantMessage,
    /// 外部副作用执行前的意图记录（幂等键 + 命令）
    ToolIntent,
    /// 工具结果 / 完成记录
    ToolResult,
    /// 检查点（携带 workspace hash T）
    Checkpoint,
    /// 换写者时的 epoch 屏障
    EpochBarrier,
    /// 客户端指令（带 requestId 去重）
    ClientInstruction,
}

/// 文档 02「外部副作用与重做」的三类。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SideEffectClass {
    /// 改文件、编译、跑测试、调端侧模型：直接重做
    Internal,
    /// git push / 开 PR / 发评论：先去远端核对再决定
    ExternalVerifiable,
    /// 发消息、第三方 API、浏览器点击提交：不自动重做，交给人确认
    ExternalUnverifiable,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    pub seq: Seq,
    pub epoch: Epoch,
    pub session_id: String,
    /// 父会话 id；MVP 只记录父子关系，不做并行调度。
    /// 旧日志没有该字段时按 `None` 读取，已有记录格式不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    pub ts_unix_ms: u64,
    pub kind: RecordKind,
    pub payload: serde_json::Value,
    /// 工作区快照 hash T；和工具结果写进同一个批次，一次落盘天然原子
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// 浏览器状态文件 hash B
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// 幂等键：ToolResult 用它配对 ToolIntent
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_key: Option<String>,
    /// 仅 ToolIntent 携带，决定恢复时怎么重做
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_effect: Option<SideEffectClass>,
    /// 回合指标快照；旧日志缺省为 None。最后一条带快照的消息/结果即当前指标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<TaskMetrics>,
}

impl Record {
    pub fn new(
        seq: Seq,
        epoch: Epoch,
        session_id: &str,
        ts_unix_ms: u64,
        kind: RecordKind,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            seq,
            epoch,
            session_id: session_id.to_owned(),
            parent: None,
            ts_unix_ms,
            kind,
            payload,
            workspace: None,
            browser: None,
            intent_key: None,
            side_effect: None,
            metrics: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame is too short: {0} bytes")]
    TooShort(usize),
    #[error("frame length {0} exceeds limit {MAX_FRAME_BYTES}")]
    TooLarge(usize),
    #[error("frame crc32 mismatch (stored {stored:08x}, computed {computed:08x})")]
    CrcMismatch { stored: u32, computed: u32 },
    #[error("frame payload is not valid utf-8")]
    InvalidUtf8,
    #[error("frame payload is not a valid Record: {0}")]
    InvalidJson(serde_json::Error),
}

/// 一帧 = `[len u32 LE][crc32 u32 LE][json bytes]`。
///
/// 长度前缀 + 校验和让 `kill -9` 写了一半的尾巴可被识别并截断；
/// 只有整帧写完且 crc 正确的记录才算「已提交」。
pub fn encode_frame(record: &Record) -> Vec<u8> {
    let json = serde_json::to_vec(record).expect("Record is always serializable");
    let len = json.len() as u32;
    let crc = crc32fast::hash(&json);
    let mut frame = Vec::with_capacity(8 + json.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&crc.to_le_bytes());
    frame.extend_from_slice(&json);
    frame
}

/// 解码一整帧（不含文件头）。`bytes` 必须恰好是一帧。
pub fn decode_frame(bytes: &[u8]) -> Result<Record, FrameError> {
    if bytes.len() < 8 {
        return Err(FrameError::TooShort(bytes.len()));
    }
    let len = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
    let stored_crc = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge(len));
    }
    if bytes.len() < 8 + len {
        return Err(FrameError::TooShort(bytes.len()));
    }
    let json = &bytes[8..8 + len];
    let computed_crc = crc32fast::hash(json);
    if computed_crc != stored_crc {
        return Err(FrameError::CrcMismatch {
            stored: stored_crc,
            computed: computed_crc,
        });
    }
    let text = std::str::from_utf8(json).map_err(|_| FrameError::InvalidUtf8)?;
    serde_json::from_str(text).map_err(FrameError::InvalidJson)
}

#[derive(Debug, thiserror::Error)]
pub enum ChainError {
    #[error("seq must be contiguous: expected {expected}, got {got}")]
    SeqJump { expected: Seq, got: Seq },
    #[error("epoch must not decrease: {from} -> {to}")]
    EpochRegression { from: Epoch, to: Epoch },
    #[error("session id changed within one log: {from} -> {to}")]
    SessionMismatch { from: String, to: String },
    #[error("first record must have seq 0, got {0}")]
    BadStart(Seq),
}

/// 单写者模型的不变量：seq 连续、epoch 非递减、session 一致。
pub fn validate_chain(records: &[Record]) -> Result<(), ChainError> {
    for (i, r) in records.iter().enumerate() {
        if r.seq != i as Seq {
            return Err(ChainError::SeqJump {
                expected: i as Seq,
                got: r.seq,
            });
        }
        if i > 0 {
            let prev = &records[i - 1];
            if r.epoch < prev.epoch {
                return Err(ChainError::EpochRegression {
                    from: prev.epoch,
                    to: r.epoch,
                });
            }
            if r.session_id != prev.session_id {
                return Err(ChainError::SessionMismatch {
                    from: prev.session_id.clone(),
                    to: r.session_id.clone(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seq: Seq, epoch: Epoch) -> Record {
        Record::new(
            seq,
            epoch,
            "s1",
            1_700_000_000_000,
            RecordKind::ToolIntent,
            serde_json::json!({"tool": "write_file", "path": "a.txt"}),
        )
    }

    #[test]
    fn frame_roundtrip() {
        let r = sample(0, 3);
        let frame = encode_frame(&r);
        assert_eq!(decode_frame(&frame).unwrap(), r);
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let frame = encode_frame(&sample(0, 0));
        for cut in 0..frame.len() {
            assert!(decode_frame(&frame[..cut]).is_err(), "cut={cut}");
        }
    }

    #[test]
    fn corrupted_crc_is_rejected() {
        let mut frame = encode_frame(&sample(0, 0));
        let last = frame.len() - 1;
        frame[last] ^= 0x01;
        assert!(matches!(
            decode_frame(&frame),
            Err(FrameError::CrcMismatch { .. }) | Err(FrameError::InvalidJson(_))
        ));
    }

    #[test]
    fn chain_checks_seq_and_epoch() {
        assert!(validate_chain(&[sample(0, 1), sample(1, 1), sample(2, 2)]).is_ok());
        assert!(matches!(
            validate_chain(&[sample(0, 1), sample(2, 1)]),
            Err(ChainError::SeqJump { .. })
        ));
        assert!(matches!(
            validate_chain(&[sample(0, 2), sample(1, 1)]),
            Err(ChainError::EpochRegression { .. })
        ));
        let mut other = sample(1, 1);
        other.session_id = "s2".into();
        assert!(matches!(
            validate_chain(&[sample(0, 1), other]),
            Err(ChainError::SessionMismatch { .. })
        ));
    }
}
