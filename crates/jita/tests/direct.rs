//! M5 验收：客户端作为 iroh 节点直连 driver/热备，指令按 requestId 去重，
//! 并能拉取会话列表（所有节点离线时只能看到最后上报的 seq）。

use anyhow::Result;
use jita::link::{
    ClientCommand, CommandInbox, CommandKind, SessionSummary,
    node::{CLIENT_ALPN, ClientNode, serve_client},
};
use iroh::{Endpoint, endpoint::presets};
use std::sync::Arc;
use tokio::sync::Mutex;

fn command(id: &str, text: &str) -> ClientCommand {
    ClientCommand {
        request_id: id.into(),
        session_id: "s1".into(),
        kind: CommandKind::Message(text.into()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn m5_client_direct_iroh_link_deduplicates_commands() -> Result<()> {
    let driver = Endpoint::builder(presets::Minimal)
        .alpns(vec![CLIENT_ALPN.to_vec()])
        .bind()
        .await?;
    let client = ClientNode::bind().await?;
    let inbox = Arc::new(Mutex::new(CommandInbox::new()));
    let summaries = vec![SessionSummary {
        session_id: "s1".into(),
        last_seq: 42,
        driver: Some("pc".into()),
        epoch: 4,
    }];
    let serve = tokio::spawn({
        let ep = driver.clone();
        let inbox = inbox.clone();
        let summaries = summaries.clone();
        async move { serve_client(&ep, inbox, summaries, 4).await }
    });

    // 四次直连：两条新指令、一条重复 requestId、一次会话列表查询
    let first = client
        .send_command(driver.addr(), command("r1", "继续跑完"))
        .await?;
    let duplicate = client
        .send_command(driver.addr(), command("r1", "重发的继续跑完"))
        .await?;
    let second = client
        .send_command(driver.addr(), command("r2", "停止当前回合"))
        .await?;
    let sessions = client.sessions(driver.addr()).await?;

    assert!(first, "新指令应被接受");
    assert!(!duplicate, "重复 requestId 必须被 driver 丢弃");
    assert!(second, "不同 requestId 的新指令应被接受");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].last_seq, 42);
    assert_eq!(sessions[0].driver.as_deref(), Some("pc"));

    let received = serve.await??;
    assert_eq!(received.len(), 4, "四次请求都应经真实 iroh 到达");
    let pending = inbox.lock().await.take_pending();
    assert_eq!(pending.len(), 2, "收件箱里只应保留两条唯一指令");
    assert_eq!(pending[0].request_id, "r1");
    assert_eq!(pending[0].kind, CommandKind::Message("继续跑完".into()));
    assert_eq!(pending[1].request_id, "r2");

    driver.close().await;
    client.endpoint.close().await;
    eprintln!(
        "M5 客户端 iroh 直连验收通过：4 次真实 QUIC 请求，\
         重复 requestId 被拒，driver 收件箱保留 2 条唯一指令"
    );
    Ok(())
}
