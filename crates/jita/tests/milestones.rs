//! docs/07 里程碑门槛的自动化索引（文档 11 阶段 6）：
//! 门槛按测试函数名前缀 m0_ / m1_ / … 分组，`scripts/verify-milestones.sh`
//! 用 `cargo test --workspace <前缀>` 过滤，不硬编码文件名。
//! 这里静态检查：脚本里每个前缀命令存在，且仓库里真的有对应前缀的测试。

use anyhow::Result;
use std::path::Path;

#[test]
fn docs07_milestone_gates_are_all_automatable() -> Result<()> {
    let doc = include_str!("../../../docs/07-milestones.md");
    let ui_doc = include_str!("../../../docs/09-ui.md");
    let script = include_str!("../../../scripts/verify-milestones.sh");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    // 新设计的关键约束必须在文档里（对齐 origin/main 的新设计）
    for phrase in [
        "完整可用的单机版",
        "本机的 Ollama",
        "框架核心和 agent 会话服务分成不同 crate",
        "不配置 Cloudflare、拔掉网线时",
        "MVP 之后",
    ] {
        assert!(doc.contains(phrase), "docs/07 缺少新设计约束：{phrase}");
    }
    // 「凭据」配置页的设计与实现同步进 docs/09-ui.md
    assert!(
        ui_doc.contains("配置页（凭据）") && ui_doc.contains("JITA_PROVIDER_CONFIG"),
        "docs/09-ui.md 缺少配置页说明"
    );

    // 每个里程碑：前缀过滤命令在脚本里 + 仓库里有该前缀的测试函数
    for (gate, prefix) in [
        ("M0", "m0_"),
        ("M1", "m1_"),
        ("M2", "m2_"),
        ("M3", "m3_"),
        ("M4", "m4_"),
        ("M5", "m5_"),
    ] {
        assert!(doc.contains(gate), "docs/07 缺少里程碑 {gate}");
        assert!(
            script.contains(&format!("--workspace {prefix}")),
            "verify-milestones.sh 缺少前缀 {prefix} 的过滤命令"
        );
        let mut found = 0;
        for dir in ["crates/jita/tests", "crates/core/tests", "crates/svc-local-models/tests",
                    "crates/jita/src", "crates/core/src", "crates/svc-local-models/src"] {
            let d = root.join(dir);
            if !d.exists() {
                continue;
            }
            for entry in std::fs::read_dir(&d)? {
                let p = entry?.path();
                if p.extension().and_then(|e| e.to_str()) != Some("rs") {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(&p) {
                    if text.contains(&format!("fn {prefix}")) {
                        found += 1;
                    }
                }
            }
        }
        assert!(
            found > 0,
            "仓库里没有任何 {prefix}* 测试函数：门槛 {gate} 没有可运行的验收"
        );
    }

    // M6 不再是 MVP 里程碑（统一模型服务在 MVP 之后）
    assert!(
        !script.contains("[M6]="),
        "新设计把统一模型服务放到 MVP 之后，不应再有 M6 门槛"
    );
    // 需要权限的故障注入组：跳过时必须打印原因（防「悄悄通过」）
    assert!(
        root.join("crates/core/tests/netns_failover.rs").exists()
            && std::fs::read_to_string(root.join("crates/core/tests/netns_failover.rs"))?
                .contains("skip: 无 user/net namespace 权限"),
        "netns 门槛应支持无权限时明确跳过"
    );

    eprintln!(
        "docs/07 门槛索引通过：M0-M5 按测试名前缀分组，入口 scripts/verify-milestones.sh（list | <gate> | all）"
    );
    Ok(())
}
