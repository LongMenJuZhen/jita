//! docs/07 里程碑门槛的自动化索引：确认每个门槛都有可运行的验收命令，
//! 且命令指向的测试文件真实存在。`scripts/verify-milestones.sh` 是入口。
//!
//! 新设计（PR #4）：MVP 只有 M0-M5；统一模型服务/显存调度在「MVP 之后」，
//! 因此脚本不再单列 M6 门槛。M0 新增「本地小模型跑通简单任务」和「凭据配置闭环」，
//! M1 新增「单机版：不配置 Cloudflare + 断网仍可用」。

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

    // 每个里程碑：脚本里有命令 + 验收测试文件真实存在
    let gates = [
        ("M0", "crates/harnessd/tests/failover.rs"),
        ("M0", "crates/harnessd/tests/local_llm.rs"),
        ("M0", "crates/harnessd/tests/provider_config.rs"),
        ("M1", "crates/harnessd/tests/checkpoint.rs"),
        ("M1", "crates/harnessd/tests/single_device.rs"),
        ("M2", "crates/harnessd/tests/local_models.rs"),
        ("M3", "crates/harnessd/tests/netns_failover.rs"),
        ("M4", "crates/harnessd/tests/m4_credentials.rs"),
        ("M5", "crates/client/tests/window.rs"),
    ];
    for (gate, test_file) in gates {
        assert!(doc.contains(gate), "docs/07 缺少里程碑 {gate}");
        assert!(
            script.contains(&format!("[{gate}]=")),
            "verify-milestones.sh 缺少 {gate} 的可运行命令"
        );
        assert!(
            root.join(test_file).exists(),
            "{gate} 的验收测试文件 {test_file} 不存在"
        );
    }

    // 新门槛必须真的挂到脚本命令上（不是只写在 DESC 里）
    for probe in [
        "--test local_llm",
        "--test single_device",
        "--test provider_config",
    ] {
        assert!(script.contains(probe), "脚本缺少新门槛命令 {probe}");
    }
    // 「凭据」配置页的设计与实现同步进 docs/09-ui.md
    assert!(
        ui_doc.contains("配置页（凭据）") && ui_doc.contains("JITA_PROVIDER_CONFIG"),
        "docs/09-ui.md 缺少配置页说明"
    );
    assert!(
        root.join("docs/ui/mockups/04-settings.html").exists(),
        "配置页界面稿 04-settings.html 不存在"
    );
    // 分层后框架核心的单元测试改由 harness-core 跑（不能还是 harnessd --lib）
    assert!(
        script.contains("-p harness-core --lib replication")
            && script.contains("-p harness-core --lib iroh_repl"),
        "M2 复制/iroh 单元测试应指向 harness-core（框架核心已剥离）"
    );
    // 新设计里 M6 不再是 MVP 里程碑
    assert!(
        !script.contains("[M6]="),
        "新设计把统一模型服务放到 MVP 之后，不应再有 M6 门槛"
    );

    // M3 的三条硬门槛在脚本里都对应到真实演练
    for probe in ["netns_failover", "failover_drill", "handover", "side_effect"] {
        assert!(
            script.contains(probe),
            "M3 门槛缺少 {probe} 验收"
        );
    }
    // M5 原生窗口与客户端直连都在
    for probe in ["--test window", "--test direct"] {
        assert!(script.contains(probe), "M5 门槛缺少 {probe}");
    }

    eprintln!(
        "docs/07 门槛索引通过：M0-M5 各有可自动运行的验收命令（含新设计的单机断网/本地小模型门槛），\
         入口 scripts/verify-milestones.sh（list | <gate> | all）"
    );
    Ok(())
}
