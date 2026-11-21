//! 节点通路：UI 不持有 agent 状态，只扫描会话目录、重放日志、起停子进程。
//! 日志是唯一真相（文档 13 原则 1）。

use anyhow::Result;
use jita_core::log_path;
use jita_core::session_log;
use jita_protocol::RecordKind;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::link::SessionSummary;
use crate::node::scan::scan_sessions;

/// 时间线里的一行：直接由日志记录投影而来。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineRow {
    User(String),
    Agent(String),
    Tool {
        seq: u64,
        name: String,
        args: String,
        result: String,
        external: bool,
    },
    Checkpoint {
        seq: u64,
        workspace: String,
    },
    Epoch {
        seq: u64,
        epoch: u64,
    },
    Instruction(String),
    Notice(String),
    /// 文档 15 阶段 F：权限询问 / 拒绝（从 ClientInstruction 解析）
    Permission {
        status: String,
        action: String,
        resource: String,
    },
    /// todo 看板（从 todo / todowrite 工具调用解析）
    Todo(Vec<(String, String)>),
    /// hooks 反馈（JITA_AGENT_HOOKS=1 时落盘的 ClientInstruction）
    Hook(String),
}

pub struct NodeHandle {
    pub dir: PathBuf,
    pub child: Option<Child>,
    pub running_session: Option<String>,
}

impl NodeHandle {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            child: None,
            running_session: None,
        }
    }

    pub fn sessions(&self) -> Vec<SessionSummary> {
        scan_sessions(&self.dir).unwrap_or_default()
    }

    pub fn timeline(&self, session: &str) -> Vec<TimelineRow> {
        let replay = match session_log::replay(&log_path(&self.dir, session)) {
            Ok(rp) => rp,
            Err(_) => return Vec::new(),
        };
        let mut rows = Vec::new();
        for r in &replay.records {
            match r.kind {
                RecordKind::UserMessage => {
                    let t = first_text(&r.payload);
                    // goose 把工具结果也记为 UserMessage(toolResponse)，文本为空；
                    // 结果已在工具行里显示，不再渲染一个空气泡。
                    if !t.is_empty() {
                        rows.push(TimelineRow::User(t));
                    }
                }
                RecordKind::AssistantMessage => {
                    let t = first_text(&r.payload);
                    if !t.is_empty() {
                        rows.push(TimelineRow::Agent(t));
                    }
                }
                RecordKind::ToolIntent => {
                    let v = &r.payload;
                    let name = v["tool"].as_str().unwrap_or("tool").to_owned();
                    // 时间线只显示一眼能读的参数，完整记录在日志里（点开才看）
                    let args = v["args"]["path"]
                        .as_str()
                        .or_else(|| v["args"]["content"].as_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| compact(&v["args"].to_string()));
                    let external = v["external"].as_bool().unwrap_or(false);
                    rows.push(TimelineRow::Tool {
                        seq: r.seq,
                        name,
                        args,
                        result: "…".into(),
                        external,
                    });
                    // 文档 15 阶段 F：todo 看板（从工具调用参数解析当前清单）
                    if matches!(v["tool"].as_str().unwrap_or(""), "todo" | "todowrite") {
                        if let Some(arr) = v["args"]["todos"].as_array() {
                            let items: Vec<(String, String)> = arr
                                .iter()
                                .map(|t| {
                                    (
                                        t["status"].as_str().unwrap_or("pending").to_owned(),
                                        t["content"].as_str().unwrap_or("").to_owned(),
                                    )
                                })
                                .collect();
                            rows.push(TimelineRow::Todo(items));
                        }
                    }
                }
                RecordKind::ToolResult => {
                    let v = &r.payload;
                    let summary = if let Some(bytes) = v["result"]["bytes"].as_u64() {
                        format!("{bytes} bytes")
                    } else if let Some(path) = v["result"]["path"].as_str() {
                        format!("ok · {path}")
                    } else {
                        "完成".into()
                    };
                    if let Some(TimelineRow::Tool { result, .. }) = rows
                        .iter_mut()
                        .rev()
                        .find(|row| matches!(row, TimelineRow::Tool { .. }))
                    {
                        *result = summary;
                    }
                }
                RecordKind::Checkpoint => {
                    rows.push(TimelineRow::Checkpoint {
                        seq: r.seq,
                        workspace: r.workspace.clone().unwrap_or_default(),
                    });
                }
                RecordKind::EpochBarrier => rows.push(TimelineRow::Epoch {
                    seq: r.seq,
                    epoch: r.epoch,
                }),
                RecordKind::ClientInstruction => {
                    // 文档 15 阶段 F：权限卡片 / hooks 反馈优先；其余是普通指令。
                    let v = &r.payload;
                    if let Some(perm) = v.get("permission") {
                        let resource = perm["resources"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            })
                            .unwrap_or_else(|| "*".into());
                        rows.push(TimelineRow::Permission {
                            status: "待批准".into(),
                            action: perm["action"].as_str().unwrap_or("*").to_owned(),
                            resource,
                        });
                        if let Some(fb) = v.get("hook_feedback").and_then(|x| x.as_array()) {
                            rows.push(TimelineRow::Hook(join_feedback(fb)));
                        }
                    } else if let Some(den) = v.get("permission_denied") {
                        rows.push(TimelineRow::Permission {
                            status: "已拒绝".into(),
                            action: den["action"].as_str().unwrap_or("*").to_owned(),
                            resource: den["resource"].as_str().unwrap_or("*").to_owned(),
                        });
                    } else if let Some(hook) = v.get("hook") {
                        let fb = hook["feedback"]
                            .as_array()
                            .map(|a| join_feedback(a.as_slice()))
                            .unwrap_or_default();
                        rows.push(TimelineRow::Hook(fb));
                    } else {
                        rows.push(TimelineRow::Instruction(compact(&r.payload.to_string())));
                    }
                }
            }
        }
        rows
    }

    /// 起一个 `jita dev agent-run` 子进程跑会话（脚本模式或真实模型），不阻塞 UI。
    /// 用户任务经 `JITA_PROVIDER_PROMPT` 进入日志的 UserMessage（GDK kickoff），
    /// 界面随后只重放日志，不自己造状态。
    pub fn start(
        &mut self,
        session: &str,
        workspace: &std::path::Path,
        steps: usize,
        provider: bool,
        task: &str,
        agent_id: &str,
        // 文档 15 阶段 Q：命令级 `model` 覆盖（opencode switchModel）。
        model_override: Option<&str>,
    ) -> Result<()> {
        self.stop();
        std::fs::create_dir_all(&self.dir)?;
        std::fs::create_dir_all(workspace)?;
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.args([
            "dev",
            "agent-run",
            "--session",
            session,
            "--dir",
            self.dir.to_str().unwrap_or_default(),
            "--workspace",
            workspace.to_str().unwrap_or_default(),
            "--steps",
            &steps.to_string(),
            "--step-delay-ms",
            "180",
        ])
        .env("JITA_PROVIDER_PROMPT", task)
        .env("JITA_AGENT", agent_id)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if let Some(m) = model_override {
            cmd.env("JITA_PROVIDER_MODEL", m);
        }
        if provider {
            cmd.arg("--provider");
        }
        self.child = Some(cmd.spawn()?);
        self.running_session = Some(session.to_owned());
        Ok(())
    }

    /// Ctrl+. 停止：kill 子进程；日志已提交的步骤不重复。
    pub fn stop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.child = None;
        self.running_session = None;
    }

    /// 子进程是否已退出（Tick 时调用）。
    pub fn poll_exited(&mut self) -> bool {
        let done = match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(Some(_))),
            None => false,
        };
        if done {
            self.child = None;
            self.running_session = None;
        }
        done
    }
}

fn first_text(payload: &serde_json::Value) -> String {
    // goose 的 Message 内容在 content 数组里；脚本模式下是简单文本
    if let Some(s) = payload.as_str() {
        return s.to_owned();
    }
    if let Some(arr) = payload["content"].as_array() {
        for c in arr {
            if let Some(t) = c["text"].as_str().or_else(|| c["Text"]["text"].as_str()) {
                if !t.is_empty() {
                    return t.to_owned();
                }
            }
        }
    }
    String::new()
}

fn compact(s: &str) -> String {
    let flat = s.replace('\n', " ");
    if flat.chars().count() > 96 {
        let mut out: String = flat.chars().take(96).collect();
        out.push('…');
        out
    } else {
        flat
    }
}

/// 文档 15 阶段 F：把 hooks 反馈数组拼成一行可读文本。
fn join_feedback(arr: &[serde_json::Value]) -> String {
    arr.iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}
