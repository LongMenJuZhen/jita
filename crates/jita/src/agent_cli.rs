//! `jita agent list|show|tools|run`（文档 15 阶段 D）。
//! 与 GUI 的「多机」页一样复用 `jita-agent` 的注册表；不自己造状态。

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::cli::{AgentCommand, DevCommand, PermissionCommand, SubtaskCommand};
use jita_agent::definition::{AgentInfo, AgentRegistry};
use jita_agent::permission::{
    self, PermissionEffect, PermissionGate, PermissionRequest, PermissionRule, Reply,
};
use jita_agent::tools::Registry as ToolRegistry;
use jita_agent::hooks::{self, HookEvent};

fn load(project: &Path) -> AgentRegistry {
    // 文档 15 阶段 H：CLI 与运行时一致，应用 config.toml 的内联 agents /
    // 全局权限 / default_agent（否则 `list`/`show`/`tools` 看不到配置里的定义）。
    let cfg = jita_agent::config::AgentConfig::load(project);
    let mut reg = AgentRegistry::builtins();
    let _ = reg.load_default(project);
    if let Some(extra) = std::env::var_os("JITA_AGENT_ROOTS") {
        let mut roots = jita_agent::default_roots(project);
        for dir in std::env::split_paths(&extra) {
            roots.push(dir);
        }
        let _ = reg.load_paths(&roots, None);
    }
    for a in cfg.inline_agents() {
        if a.disabled {
            reg.agents.remove(&a.id);
        } else {
            reg.agents.insert(a.id.clone(), a);
        }
    }
    if let Some(id) = &cfg.default_agent {
        if reg.get(id).is_some_and(|a| a.is_selectable()) {
            reg.default_id = id.clone();
        }
    }
    // 全局权限叠加到每个 agent 的规则之后（last-match wins，与 AgentRuntime 一致）
    if let Some(global) = &cfg.permissions {
        for a in reg.agents.values_mut() {
            a.permissions.extend(global.clone());
        }
    }
    reg
}

/// 从会话日志读出消息文本（供 title / summary / compaction 使用）。
fn log_messages(dir: &std::path::Path, session: &str) -> Result<Vec<String>> {
    let path = jita_core::log_path(dir, session);
    let rp = jita_core::session_log::replay(&path)?;
    Ok(rp
        .records
        .iter()
        .map(|r| r.payload.to_string())
        .collect())
}


/// 文档 15 阶段 G：title / summary / compaction 的隐藏 agent 调真实模型
/// （对齐 opencode：这三个 agent 会把提示词发给 LLM 而不是只做确定性 fallback）。
/// 用 OpenAI 兼容端点，`ureq` 直连，不引入 goose 的 Message 构造依赖。
/// 未配置 / 网络失败时明确降级到确定性结果，并在输出里写 `source` / `error`。
struct Generated {
    text: String,
    source: &'static str,
    model: Option<String>,
    error: Option<String>,
}

fn generate(use_model: bool, prompt: &str, fallback: &str) -> Result<Generated> {
    if !use_model {
        return Ok(Generated {
            text: fallback.to_owned(),
            source: "fallback",
            model: None,
            error: None,
        });
    }
    let cfg = match jita_session::provider::ProviderConfig::from_env() {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Ok(Generated {
                text: fallback.to_owned(),
                source: "fallback",
                model: None,
                error: Some("未配置模型提供方（--model 需要 JITA_PROVIDER_BASE_URL 或凭据页）".into()),
            })
        }
        Err(e) => {
            return Ok(Generated {
                text: fallback.to_owned(),
                source: "fallback",
                model: None,
                error: Some(e.to_string()),
            })
        }
    };
    let model_name = cfg
        .small_model_name()
        .unwrap_or(cfg.model.as_str())
        .to_owned();
    match model_complete(&cfg, &model_name, prompt) {
        Ok(text) => Ok(Generated {
            text,
            source: "model",
            model: Some(model_name),
            error: None,
        }),
        Err(e) => Ok(Generated {
            text: fallback.to_owned(),
            source: "fallback",
            model: Some(model_name),
            error: Some(e.to_string()),
        }),
    }
}

fn model_complete(
    cfg: &jita_session::provider::ProviderConfig,
    model: &str,
    prompt: &str,
) -> Result<String> {
    let url = format!("{}/v1/chat/completions", cfg.base_url.trim_end_matches('/'));
    let body = json!({
        "model": model,
        "stream": false,
        "messages": [
            {"role": "system", "content": "Reply with only the requested output. No preamble, no markdown."},
            {"role": "user", "content": prompt}
        ]
    });
    let agent = ureq::Agent::new_with_config(
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .timeout_global(Some(std::time::Duration::from_secs(60)))
            .build(),
    );
    let mut req = agent
        .post(&url)
        .header("Content-Type", "application/json");
    if !cfg.api_key.is_empty() {
        req = req.header("Authorization", &format!("Bearer {}", cfg.api_key));
    }
    let mut resp = req.send_json(&body)?;
    let status = resp.status().as_u16();
    let v: serde_json::Value = resp.body_mut().read_json()?;
    if !(200..300).contains(&status) || v.get("error").is_some() {
        bail!("模型返回错误（HTTP {status}）：{}", v["error"]);
    }
    let text = v["choices"][0]["message"]["content"]
        .as_str()
        .context("模型响应缺少 choices[0].message.content")?
        .trim()
        .to_owned();
    Ok(text)
}

fn describe(reg: &AgentRegistry, id: &str) -> Result<serde_json::Value> {
    let agent: &AgentInfo = reg
        .get(id)
        .with_context(|| format!("未知 agent：{id}"))?;
    Ok(json!({
        "id": agent.id,
        "name": agent.name,
        "description": agent.description,
        "mode": agent.mode,
        "hidden": agent.hidden,
        "model": agent.model,
        "variant": agent.variant,
        "temperature": agent.temperature,
        "top_p": agent.top_p,
        "steps": agent.steps,
        "color": agent.color,
        "system": agent.system,
        "permissions": agent.permissions,
        "tools": agent.tools,
        "request_headers": agent.request_headers,
    }))
}

pub fn run(command: AgentCommand) -> Result<()> {
    match command {
        AgentCommand::List => {
            let project = std::env::current_dir()?;
            let reg = load(&project);
            let agents: Vec<serde_json::Value> = reg
                .all()
                .into_iter()
                .map(|a| json!({
                    "id": a.id,
                    "name": a.name,
                    "mode": a.mode,
                    "hidden": a.hidden,
                    "description": a.description,
                }))
                .collect();
            println!(
                "{}",
                json!({ "default": reg.default_id, "count": agents.len(), "agents": agents })
            );
            Ok(())
        }
        AgentCommand::Show { id } => {
            let project = std::env::current_dir()?;
            println!("{}", describe(&load(&project), &id)?);
            Ok(())
        }
        AgentCommand::Tools { agent } => {
            let project = std::env::current_dir()?;
            let reg = load(&project);
            let tools = ToolRegistry::all();
            let names: Vec<String> = match agent {
                Some(id) => {
                    let a = reg.get(&id).with_context(|| format!("未知 agent：{id}"))?;
                    tools
                        .allowed_descriptors(a)
                        .into_iter()
                        .map(|d| d.name)
                        .collect()
                }
                None => tools.names(),
            };
            // 文档 15 阶段 L：全量清单含命名空间子工具，另列主模型可见（direct）
            // 工具数与命名空间工具名，让 Policy.direct 分流在命令输出里可见。
            let namespaced = tools.namespaced_names();
            let model_visible = tools.model_descriptors_all().len();
            println!(
                "{}",
                json!({
                    "count": names.len(),
                    "tools": names,
                    "model_visible": model_visible,
                    "namespaced": namespaced,
                })
            );
            Ok(())
        }
        AgentCommand::Title { session, dir, model } => {
            let messages = log_messages(&dir, &session)?;
            let first = messages.first().map(String::as_str).unwrap_or("");
            let prompt = jita_agent::session::title_prompt(first);
            let g = generate(model, &prompt, &jita_agent::session::title_from(first))?;
            // 文档 15 阶段 O：标题生成是真实运行时动作，触发 TitleGenerated hook。
            let hk = hooks::fire_standalone(&HookEvent::TitleGenerated { title: g.text.clone() });
            println!(
                "{}",
                json!({
                    "session": session,
                    "title": g.text,
                    "source": g.source,
                    "model": g.model,
                    "error": g.error,
                    "prompt": prompt,
                    "hook_events": [hk.event],
                    "hook_domain": hk.domain,
                    "hook_feedback": hk.feedback,
                })
            );
            Ok(())
        }
        AgentCommand::Summary { session, dir, model } => {
            let messages = log_messages(&dir, &session)?;
            let prompt = jita_agent::session::summary_prompt(&messages);
            let g = generate(model, &prompt, &jita_agent::session::summary_from(&messages))?;
            // 文档 15 阶段 O：摘要生成触发 SummaryGenerated hook。
            let hk = hooks::fire_standalone(&HookEvent::SummaryGenerated {
                chars: g.text.chars().count(),
            });
            println!(
                "{}",
                json!({
                    "session": session,
                    "summary": g.text,
                    "source": g.source,
                    "model": g.model,
                    "error": g.error,
                    "prompt": prompt,
                    "hook_events": [hk.event],
                    "hook_domain": hk.domain,
                    "hook_feedback": hk.feedback,
                })
            );
            Ok(())
        }
        AgentCommand::Compact {
            session,
            dir,
            max_chars,
            model,
        } => {
            let messages = log_messages(&dir, &session)?;
            let prompt = jita_agent::session::compaction_prompt(&messages);
            let g = generate(model, &prompt, &jita_agent::session::compact(&messages, max_chars))?;
            // 文档 15 阶段 O：手动压缩也触发 Compacted hook（provider 运行时压缩已触发）。
            let hk = hooks::fire_standalone(&HookEvent::Compacted {
                chars: g.text.chars().count(),
            });
            println!(
                "{}",
                json!({
                    "session": session,
                    "compaction": g.text,
                    "source": g.source,
                    "model": g.model,
                    "error": g.error,
                    "prompt": prompt,
                    "hook_events": [hk.event],
                    "hook_domain": hk.domain,
                    "hook_feedback": hk.feedback,
                })
            );
            Ok(())
        }
        AgentCommand::Run {
            session,
            dir,
            workspace,
            steps,
            agent,
        } => {
            if let Some(id) = agent {
                // SAFETY: 在 `main` 分发阶段、尚未创建任何线程（GUI/tokio 运行时都还没启动）。
                // 会话服务在子进程/同进程内从 JITA_AGENT 读当前 agent。
                unsafe { std::env::set_var("JITA_AGENT", id) };
            }
            crate::dev::run(DevCommand::AgentRun {
                session,
                dir,
                workspace,
                steps,
                step_delay_ms: 0,
                checkpoints: false,
                container: false,
                browser: false,
                browser_seed: None,
                provider: false,
            })
        }
        AgentCommand::Permission { command } => run_permission(command),
        AgentCommand::Subtask { command } => run_subtask(command),
        AgentCommand::Share { session, dir, format, out } => {
            run_share(&session, &dir, &format, out)
        }
        AgentCommand::Config => {
            let project = std::env::current_dir()?;
            let cfg = jita_agent::config::AgentConfig::load(&project);
            let agent_ids: Vec<&String> = cfg.agents.keys().collect();
            let command_ids: Vec<&String> = cfg.commands.keys().collect();
            // 文档 15 阶段 Q：命令级 agent/model 覆盖 + 命名源 hidden/description 作可见证据。
            let command_overrides: Vec<Value> = cfg
                .inline_commands()
                .into_iter()
                .map(|c| {
                    json!({
                        "name": c.name,
                        "agent": c.agent,
                        "model": c.model,
                        "subagent": c.subagent,
                    })
                })
                .collect();
            let reference_catalog: Vec<Value> = cfg
                .reference_catalog()
                .into_iter()
                .map(|(n, d, h)| json!({ "name": n, "description": d, "hidden": h }))
                .collect();
            let reference_ids: Vec<&String> = cfg.references.keys().collect();
            // 文档 15 阶段 J：展示实际生效的 instructions（AGENTS.md 优先、
            // CLAUDE.md 回退、全局 ~/.claude/CLAUDE.md 回退），作为可见证据。
            let discovered: Vec<String> = jita_agent::instruction::discover(&project)
                .iter()
                .map(|f| f.path.display().to_string())
                .collect();
            println!(
                "{}",
                json!({
                    "paths": jita_agent::config::AgentConfig::paths(&project)
                        .iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                    "default_agent": cfg.default_agent,
                    "model": cfg.model,
                    "global_permissions": cfg.permissions.as_ref().map(|r| r.len()).unwrap_or(0),
                    "inline_agents": agent_ids,
                    "inline_commands": command_ids,
                    "command_overrides": command_overrides,
                    "reference_catalog": reference_catalog,
                    "instructions": cfg.instructions,
                    "discovered_instructions": discovered,
                    "skills": cfg.skills,
                    "references": reference_ids,
                    "formatter_enabled": cfg.formatter.as_ref().map(|f| f.enabled).unwrap_or(true),
                    "formatter_specs": cfg.formatter_specs().iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                    "declared": {
                        "lsp": cfg.lsp.is_some(),
                        "watcher": cfg.watcher.is_some(),
                        "plugins": cfg.plugins.is_some(),
                        "mcp": cfg.mcp.is_some(),
                        "compaction": cfg.compaction.is_some(),
                    },
                })
            );
            Ok(())
        }
    }
}

/// 文档 15 阶段 M：把会话日志导出成本地 HTML/JSON 文件（对齐 opencode 的 share，
/// 但只做**纯本地导出**，不上传云端——上传需要外部服务/凭据，属 C 类差异）。
/// 日志仍是唯一真相；导出只是把 `*.hlog` 的记录渲染成可读文件。
fn run_share(session: &str, dir: &Path, format: &str, out: Option<PathBuf>) -> Result<()> {
    anyhow::ensure!(
        matches!(format, "html" | "json"),
        "format 只能是 html 或 json，得到 {format}"
    );
    let path = jita_core::log_path(dir, session);
    let rp = jita_core::session_log::replay(&path)
        .with_context(|| format!("读取会话日志失败：{}", path.display()))?;
    let chain_valid = rp.truncated_at.is_none();
    let items: Vec<serde_json::Value> = rp
        .records
        .iter()
        .map(|r| {
            json!({
                "seq": r.seq,
                "epoch": r.epoch,
                "kind": format!("{:?}", r.kind),
                "ts_unix_ms": r.ts_unix_ms,
                "payload": r.payload,
                "intent_key": r.intent_key,
            })
        })
        .collect();
    let dest = out.unwrap_or_else(|| dir.join(format!("{session}.share.{format}")));
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let content = match format {
        "json" => serde_json::to_string_pretty(&json!({
            "session": session,
            "exported_by": "jita agent share",
            "chain_valid": chain_valid,
            "epoch": rp.epoch,
            "next_seq": rp.next_seq,
            "note": "纯本地导出（日志即真相），不上传云端",
            "records": items,
        }))?,
        _ => render_share_html(session, &items, chain_valid),
    };
    std::fs::write(&dest, &content)?;
    println!(
        "{}",
        json!({
            "session": session,
            "format": format,
            "path": dest.display().to_string(),
            "records": items.len(),
            "chain_valid": chain_valid,
            "bytes": content.len(),
            "note": "纯本地导出，不上传云端（cloud share 需要外部服务/凭据）",
        })
    );
    Ok(())
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// 自包含、深色的静态 HTML 时间线（与 GUI 风格一致），无需任何外部资源。
fn render_share_html(session: &str, items: &[serde_json::Value], chain_valid: bool) -> String {
    let rows: String = items
        .iter()
        .map(|r| {
            format!(
                "<tr><td class=\"seq\">{}</td><td>{}</td><td class=\"kind\">{}</td>\
                 <td><pre>{}</pre></td></tr>",
                r["seq"],
                r["epoch"],
                html_escape(r["kind"].as_str().unwrap_or("")),
                html_escape(&r["payload"].to_string()),
            )
        })
        .collect();
    format!(
        r#"<!doctype html>
<html lang="zh"><head><meta charset="utf-8"><title>jita · 会话 {s}</title>
<style>
body{{font-family:ui-monospace,monospace;background:#111318;color:#e6e6e6;margin:0;padding:2rem}}
h1{{font-size:1.2rem}} .meta{{color:#8a8f98;margin-bottom:1.5rem}}
table{{border-collapse:collapse;width:100%}}
td,th{{border:1px solid #2a2e37;padding:.5rem;text-align:left;vertical-align:top}}
th{{background:#1b1e26}} pre{{margin:0;white-space:pre-wrap;word-break:break-all;font-size:.8rem}}
.seq{{color:#7aa2f7}} .kind{{color:#e0af68}}
</style></head><body>
<h1>jita · 会话 {s}</h1>
<p class="meta">{n} 条记录 · 链完整：{chain} · 本地导出（日志即真相，未上传云端）</p>
<table><thead><tr><th>seq</th><th>epoch</th><th>kind</th><th>payload</th></tr></thead>
<tbody>{rows}</tbody></table></body></html>
"#,
        s = html_escape(session),
        n = items.len(),
        chain = if chain_valid { "是" } else { "否" },
        rows = rows,
    )
}

fn add_rule(path: &Path, action: String, resource: String, effect: PermissionEffect) -> Result<()> {
    let mut rules = permission::load_saved(path);
    rules.push(PermissionRule::new(action.clone(), resource.clone(), effect));
    permission::save_saved(path, &rules)?;
    println!(
        "{}",
        json!({ "saved": true, "action": action, "resource": resource, "effect": effect })
    );
    Ok(())
}

/// 文档 15 阶段 G：权限批准闭环。GUI/子进程的 Ask 请求落进会话日志，
/// 用户在这里回复 once / always / reject；always 会持久化到 saved_path()。
fn run_permission(command: PermissionCommand) -> Result<()> {
    let path = permission::saved_path();
    match command {
        PermissionCommand::List { session, dir } => {
            let saved = permission::load_saved(&path);
            let mut pending = Vec::new();
            if let (Some(s), Some(d)) = (session, dir) {
                let p = jita_core::log_path(&d, &s);
                if let Ok(rp) = jita_core::session_log::replay(&p) {
                    for r in &rp.records {
                        if let Some(perm) = r.payload.get("permission") {
                            pending.push(perm.clone());
                        }
                    }
                }
            }
            println!(
                "{}",
                json!({
                    "path": path.display().to_string(),
                    "saved": saved,
                    "pending_count": pending.len(),
                    "pending": pending,
                })
            );
            Ok(())
        }
        PermissionCommand::Allow { action, resource } => {
            add_rule(&path, action, resource, PermissionEffect::Allow)
        }
        PermissionCommand::Deny { action, resource } => {
            add_rule(&path, action, resource, PermissionEffect::Deny)
        }
        PermissionCommand::Remove { action, resource } => {
            let mut rules = permission::load_saved(&path);
            let before = rules.len();
            rules.retain(|r| !(r.action == action && r.resource == resource));
            permission::save_saved(&path, &rules)?;
            println!(
                "{}",
                json!({ "removed": before - rules.len(), "remaining": rules.len() })
            );
            Ok(())
        }
        PermissionCommand::Check {
            action,
            resource,
            more,
            unattended,
        } => {
            // 文档 15 阶段 P：只判定不询问，规则与运行时一致（agent 规则 +
            // config 全局权限 + 用户保存的 always 规则）。
            let project = std::env::current_dir()?;
            let reg = load(&project);
            let mut rules = reg
                .get(&reg.default_id)
                .map(|a| a.permissions.clone())
                .unwrap_or_else(permission::default_rules);
            let saved = permission::load_saved(&permission::saved_path());
            rules.extend(saved.clone());
            let gate = PermissionGate::with_saved(rules, Vec::new());
            let mut resources = vec![resource.clone()];
            resources.extend(more.clone());
            let effects = gate.effects_for(&action, &resources);
            let allows = gate.allows(&action, &resource);
            let blocked = gate.assert_not_denied(&action, &resources).err();
            let unattended_decision = unattended.as_deref().map(|u| {
                let ur = match u {
                    "allow" => vec![PermissionRule::new("*", "*", PermissionEffect::Allow)],
                    _ => Vec::new(), // deny：无规则能 settle → 拒绝
                };
                format!(
                    "{:?}",
                    gate.ask_with_unattended(&action, &resources, "?", Some(&ur))
                )
            });
            println!(
                "{}",
                json!({
                    "action": action,
                    "resources": resources,
                    "effects": effects,
                    "allows": allows,
                    "assert_not_denied_ok": blocked.is_none(),
                    "blocked": blocked.as_ref().map(|b| json!({
                        "action": b.action,
                        "resources": b.resources,
                        "rules": b.rules,
                        "reason": b.reason,
                    })),
                    "unattended": unattended,
                    "unattended_decision": unattended_decision,
                })
            );
            Ok(())
        }
        PermissionCommand::Reply {
            id,
            reply,
            session,
            dir,
        } => {
            let p = jita_core::log_path(&dir, &session);
            let rp = jita_core::session_log::replay(&p)?;
            let perm = rp
                .records
                .iter()
                .find_map(|r| r.payload.get("permission"))
                .filter(|v| v["id"].as_str() == Some(id.as_str()))
                .cloned()
                .with_context(|| format!("找不到待批准请求 {id}"))?;
            let req = PermissionRequest {
                id: perm["id"].as_str().unwrap_or(&id).to_owned(),
                action: perm["action"].as_str().unwrap_or("*").to_owned(),
                resources: perm["resources"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
                message: perm["message"].as_str().unwrap_or("").to_owned(),
            };
            let reply_label = reply.clone();
            let reply = match reply.as_str() {
                "once" => Reply::Once,
                "always" => Reply::Always,
                "reject" => Reply::Reject,
                _ => anyhow::bail!("reply 必须是 once / always / reject"),
            };
            let mut gate = PermissionGate::with_saved(vec![], permission::load_saved(&path));
            let decision = gate.reply_persist(&req, reply, &path)?;
            // 文档 15 阶段 O：权限回复触发 PermissionReplied hook。
            let hk = hooks::fire_standalone(&HookEvent::PermissionReplied {
                action: req.action.clone(),
                resource: req.resources.join(","),
                reply: reply_label.clone(),
            });
            println!(
                "{}",
                json!({
                    "id": id,
                    "reply": reply_label,
                    "decision": format!("{decision:?}"),
                    "hook_events": [hk.event],
                    "hook_domain": hk.domain,
                    "hook_feedback": hk.feedback,
                })
            );
            Ok(())
        }
    }
}

fn read_subtasks(path: &Path) -> Result<Vec<serde_json::Value>> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect())
}

/// 文档 15 阶段 G：task 工具登记的子任务在这里真正启动子会话
/// （复用 run_gdk：同一套会话日志、意图/完成记录与重做规则）。
fn run_subtask(command: SubtaskCommand) -> Result<()> {
    match command {
        SubtaskCommand::List { dir } => {
            let items = read_subtasks(&dir.join("subtasks.jsonl"))?;
            println!("{}", json!({ "count": items.len(), "subtasks": items }));
            Ok(())
        }
        SubtaskCommand::Run {
            dir,
            workspace,
            index,
            steps,
        } => {
            let items = read_subtasks(&dir.join("subtasks.jsonl"))?;
            let item = items
                .get(index)
                .with_context(|| format!("没有第 {index} 个子任务（共 {} 个）", items.len()))?;
            let agent = item["subagent"].as_str().unwrap_or("general").to_owned();
            let prompt = item["prompt"].as_str().unwrap_or("").to_owned();
            let session = format!("sub-{index}");
            // SAFETY: main 分发阶段，尚未创建线程；子会话从这些环境变量读 agent / kickoff。
            unsafe { std::env::set_var("JITA_AGENT", &agent) };
            unsafe { std::env::set_var("JITA_PROVIDER_PROMPT", &prompt) };
            // 直接跑 run_gdk 而不是 dev::run（后者会额外打印一行 report，
            // 破坏 CLI「一条命令一行 JSON」的约定）。
            let report = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(jita_session::gdk::run_gdk(&jita_session::M0Config {
                    dir: dir.clone(),
                    session_id: session.clone(),
                    workspace,
                    steps,
                    step_delay_ms: 0,
                    checkpoints: false,
                    container: false,
                    browser: false,
                    browser_seed: None,
                    provider: false,
                }))?;
            println!(
                "{}",
                json!({
                    "session": session,
                    "subagent": agent,
                    "started": true,
                    "tool_calls": report.tool_calls,
                    "final_seq": report.final_seq,
                })
            );
            Ok(())
        }
    }
}
