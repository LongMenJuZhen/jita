//! M0 单机 agent 循环。
//!
//! 文档 01：agent 循环基于 goose-agent 的状态机，每步都从持久化的会话重新读状态，
//! 内存里不缓存 —— 另一台机器拿到同一份会话日志就能从同一个位置接着走。
//! M0 先用确定性的脚本化步骤代替模型推理（不需要 API key，便于做故障注入）；
//! GDK 的 `SessionLoader` / `EffectHandler` 适配层在 M0 验收通过后接入。

use anyhow::{Context, Result};
use harness_protocol::{Record, RecordKind, SideEffectClass};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

use harness_core::recovery::{self, RedoDecision};
use harness_core::session_log::SessionLog;
use harness_core::tools;

// 会话日志路径属于框架核心，重导出以保持 `harness_session::agent::log_path` 兼容。
pub use harness_core::log_path;

#[derive(Debug, Clone)]
pub struct M0Config {
    pub dir: PathBuf,
    pub session_id: String,
    pub workspace: PathBuf,
    pub steps: usize,
    pub step_delay_ms: u64,
    /// M1：每次工具调用后打 git tree 检查点，把 `workspace = T` 写进同一批次
    pub checkpoints: bool,
    /// M1：工具经 `podman exec` 在容器里执行
    pub container: bool,
    /// M1：经 CDP 导出浏览器登录状态，hash B 与 T 同批次写入
    pub browser: bool,
    /// 首次运行时导入的初始浏览器登录状态（验收用）
    pub browser_seed: Option<PathBuf>,
    /// 用 goose-providers 的真实模型调用替代脚本推理（配置从 JITA_PROVIDER_* 读）
    pub provider: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RunReport {
    pub recovered_records: usize,
    pub torn_tail: bool,
    pub redone: usize,
    pub executed: usize,
    pub final_seq: u64,
}

pub fn run_m0(cfg: &M0Config) -> Result<RunReport> {
    std::fs::create_dir_all(&cfg.workspace)?;
    // 单机本地仲裁：不配置 Cloudflare 也能跑，epoch 由内置仲裁者分配。
    let epoch = crate::single_device::local_epoch(&cfg.dir, &cfg.session_id)?;
    let (mut log, rp) = SessionLog::open(
        &log_path(&cfg.dir, &cfg.session_id),
        &cfg.session_id,
        epoch,
    )?;
    let plan = recovery::plan(&rp.records)?;
    // completed 会随本轮 redo / 执行实时更新；只用启动时的快照会让刚重做过的
    // 步骤再被写一遍（这正是 kill -9 验收要抓的「重复执行」）。
    let mut completed = plan.completed.clone();
    let mut report = RunReport {
        recovered_records: rp.records.len(),
        torn_tail: rp.truncated_at.is_some(),
        ..Default::default()
    };

    // 1) 接管：只有意图、没有完成记录的调用按重做规则处理。
    //    已有完成记录的意图不在 pending 里 —— 绝不重复执行。
    for intent in &plan.pending {
        match recovery::decide(intent) {
            RedoDecision::Redo => {
                redo_one(&mut log, intent, cfg)?;
                if let Some(k) = &intent.intent_key {
                    completed.insert(k.clone());
                }
                report.redone += 1;
            }
            RedoDecision::VerifyRemote | RedoDecision::AskUser => {
                // 文档 02：可核对的先查远端幂等键再决定；不可核对的不自动重做，
                // 写待确认指令并通知客户端让人决定。
                let remote = harness_core::side_effect::RemoteState::for_dir(&cfg.dir);
                let outcome = harness_core::side_effect::recover_external(
                    &mut log,
                    intent,
                    &remote,
                    &cfg.session_id,
                )?;
                if let Some(notification) = outcome.notification() {
                    harness_core::side_effect::append_notification(&cfg.dir, notification)?;
                }
                if let Some(k) = &intent.intent_key {
                    completed.insert(k.clone());
                }
                report.redone += 1;
            }
        }
    }

    // 2) 继续未完成的脚本化步骤。
    for step in 0..cfg.steps {
        let key = format!("step-{step}");
        if completed.contains(&key) {
            continue;
        }
        if cfg.step_delay_ms > 0 {
            std::thread::sleep(Duration::from_millis(cfg.step_delay_ms));
        }
        let args = json!({
            "path": format!("step-{step}.txt"),
            "content": format!("step {step} content\n"),
            "intent_key": key,
        });
        let intent = log.append(
            RecordKind::ToolIntent,
            json!({ "tool": "write_file", "args": args }),
            |r| {
                r.intent_key = Some(key.clone());
                r.side_effect = Some(SideEffectClass::Internal);
            },
        )?;
        redo_one(&mut log, &intent, cfg)?;
        completed.insert(key);
        report.executed += 1;
    }

    report.final_seq = log.next_seq();
    Ok(report)
}

/// 执行一个工具调用并把结果写进**同一个批次**的完成记录。
fn redo_one(log: &mut SessionLog, intent: &Record, cfg: &M0Config) -> Result<()> {
    let name = intent
        .payload
        .get("tool")
        .and_then(Value::as_str)
        .context("ToolIntent 缺少 `tool` 字段")?;
    let args = intent
        .payload
        .get("args")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let registry = tools::registry();
    let tool = registry
        .get(name)
        .with_context(|| format!("未知工具 `{name}`"))?;
    let out = tool.execute(&args, &cfg.workspace)?;
    log.append(RecordKind::ToolResult, json!({ "result": out }), |r| {
        r.intent_key = intent.intent_key.clone();
        // M0 不填 workspace hash；M1 换成 git tree hash T，与结果同批次落盘
        // （文档 02：快照对象永远比引用它的会话提交先到达热备）。
    })?;
    Ok(())
}
