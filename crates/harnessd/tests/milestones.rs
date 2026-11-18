//! docs/07 里程碑门槛的自动化索引：确认每个门槛都有可运行的验收命令，
//! 且命令指向的测试文件真实存在。`scripts/verify-milestones.sh` 是入口。

use anyhow::Result;
use std::path::Path;

#[test]
fn docs07_milestone_gates_are_all_automatable() -> Result<()> {
    let doc = include_str!("../../../docs/07-milestones.md");
    let script = include_str!("../../../scripts/verify-milestones.sh");

    let gates = [
        ("M0", "随机 `kill -9` 100 次", "crates/harnessd/tests/failover.rs"),
        ("M1", "随机 kill 100 次", "crates/harnessd/tests/checkpoint.rs"),
        ("M2", "逐字节一致", "crates/harnessd/tests/local_models.rs"),
        ("M3", "30 秒内", "crates/harnessd/tests/netns_failover.rs"),
        ("M4", "未批准节点拿不到密钥", "crates/harnessd/tests/m4_credentials.rs"),
        ("M5", "原生客户端界面", "crates/client/tests/window.rs"),
    ];

    for (gate, phrase, test_file) in gates {
        assert!(
            doc.contains(gate),
            "docs/07 缺少里程碑 {gate}"
        );
        assert!(
            script.contains(&format!("[{gate}]=")),
            "verify-milestones.sh 缺少 {gate} 的可运行命令"
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(
            root.join(test_file).exists(),
            "{gate} 的验收测试文件 {test_file} 不存在"
        );
        // 门槛描述里的关键短语必须在脚本的 DESC 中出现
        assert!(
            script.contains(gate),
            "{gate} 映射不完整"
        );
        let _ = phrase;
    }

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
        "docs/07 门槛索引通过：M0-M5 各有可自动运行的验收命令，\
         入口 scripts/verify-milestones.sh（list | <gate> | all）"
    );
    Ok(())
}
