//! 文档 13 阶段 7：迁移 / 退回的纯逻辑与命令验收。

use anyhow::Result;
use jita::cloud::migration::{
    any_paused, disconnect, merge_epoch, pause, resume, upgrade_plan,
};
use jita::link::SessionSummary;
use jita_arbiter::local::{LocalArbiter, peek_epoch};
use std::path::PathBuf;

fn tmp() -> PathBuf {
    std::env::temp_dir().join(format!(
        "jita-migrate-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn sessions() -> Vec<SessionSummary> {
    vec![
        SessionSummary {
            session_id: "s1".into(),
            last_seq: 42,
            driver: Some("local".into()),
            epoch: 3,
        },
        SessionSummary {
            session_id: "s2".into(),
            last_seq: 7,
            driver: None,
            epoch: 1,
        },
    ]
}

#[test]
fn merged_epoch_never_goes_backwards() {
    assert_eq!(merge_epoch(3, 7), 7);
    assert_eq!(merge_epoch(9, 2), 9);
    assert_eq!(merge_epoch(4, 4), 4);
}

#[test]
fn pause_marks_sessions_and_resume_cleans_even_after_a_mid_migration_kill() -> Result<()> {
    let dir = tmp();
    let ss = sessions();
    let paths = pause(&dir, &ss)?;
    assert_eq!(paths.len(), 2);
    assert!(any_paused(&dir, &ss));
    // 模拟迁移中途 kill：标记仍在；重启后 resume 清理
    for p in &paths {
        assert!(p.exists());
    }
    resume(&dir, &ss)?;
    assert!(!any_paused(&dir, &ss));
    // 幂等：再 resume 不报错
    resume(&dir, &ss)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn upgrade_plan_reads_epochs_from_session_summaries() {
    let plan = upgrade_plan(&sessions());
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0], ("s1".into(), 3, 42));
}

#[test]
fn disconnect_imports_remote_epochs_and_removes_the_config() -> Result<()> {
    let dir = tmp();
    std::fs::create_dir_all(&dir)?;
    let config = dir.join("coordinator.toml");
    std::fs::write(&config, "url = \"https://example.workers.dev\"\n")?;
    let db = dir.join("arbiter.db");
    {
        let mut arb = LocalArbiter::open(&db, "local")?;
        arb.lease("s1")?;
        arb.lease("s2")?;
    }
    let report = disconnect(&config, &dir, &[("s1".into(), 7), ("s2".into(), 2)])?;
    assert_eq!(report.len(), 2);
    let s1 = report.iter().find(|(id, _, _)| id == "s1").unwrap();
    assert_eq!(s1.2, 7, "coordinator epoch 更大时应导回");
    assert!(!config.exists(), "配置应删除");
    assert_eq!(peek_epoch(&db, "s1")?, 7);
    let s2 = peek_epoch(&db, "s2")?;
    assert!(s2 >= 2, "本地 epoch 不应倒退: {s2}");
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn disconnect_rejects_when_not_configured() {
    let dir = tmp();
    let err = disconnect(&dir.join("none.toml"), &dir, &[]).unwrap_err();
    assert!(err.to_string().contains("本来就是单机"));
}
