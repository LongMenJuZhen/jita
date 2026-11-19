//! M5 客户端 iroh 直连（docs/05）。
//!
//! 客户端第一次配对拿到自己的密钥后，作为 iroh 节点直接连 driver / 热备：
//! 会话内容不上 Cloudflare，打洞失败才经 SessionDO 中继。指令带 `requestId`，
//! driver 侧用 `CommandInbox` 去重，重发不会重复执行。
//!
//! 这里实现直连的数据面（真实 iroh QUIC）；中继与窗口界面见 coordinator /
//! `ui.rs`。

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointAddr, endpoint::presets};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
// iroh 的 QUIC 流自带 read_to_end / write_all / finish，无需 tokio IO trait。
use tokio::sync::Mutex;

use super::{ClientCommand, CommandInbox, SessionSummary};

pub const CLIENT_ALPN: &[u8] = b"jita/client/1";
const MAX_MESSAGE: usize = 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientRequest {
    Command(ClientCommand),
    ListSessions,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClientReply {
    CommandAck { request_id: String, accepted: bool },
    Sessions { sessions: Vec<SessionSummary> },
}

/// 客户端节点：连一个在线节点（driver 或热备）。
pub struct ClientNode {
    pub endpoint: Endpoint,
}

impl ClientNode {
    pub async fn bind() -> Result<Self> {
        Ok(Self { endpoint: Endpoint::bind(presets::Minimal).await? })
    }

    pub async fn request(
        &self,
        addr: EndpointAddr,
        request: &ClientRequest,
    ) -> Result<ClientReply> {
        let conn = self.endpoint.connect(addr, CLIENT_ALPN).await?;
        let (mut send, mut recv) = conn.open_bi().await?;
        let bytes = serde_json::to_vec(request)?;
        send.write_all(&(bytes.len() as u64).to_le_bytes()).await?;
        send.write_all(&bytes).await?;
        send.finish()?;
        let data = recv.read_to_end(MAX_MESSAGE).await?;
        conn.close(0u32.into(), b"done");
        Ok(serde_json::from_slice(&data)?)
    }

    /// 发指令；返回 false 表示 requestId 重复、被 driver 丢弃。
    pub async fn send_command(
        &self,
        addr: EndpointAddr,
        command: ClientCommand,
    ) -> Result<bool> {
        match self
            .request(addr, &ClientRequest::Command(command))
            .await?
        {
            ClientReply::CommandAck { accepted, .. } => Ok(accepted),
            _ => bail!("driver 返回了意外的回复类型"),
        }
    }

    /// 所有节点都离线时，只能看到会话列表和各节点最后上报的 seq。
    pub async fn sessions(&self, addr: EndpointAddr) -> Result<Vec<SessionSummary>> {
        match self.request(addr, &ClientRequest::ListSessions).await? {
            ClientReply::Sessions { sessions } => Ok(sessions),
            _ => bail!("driver 返回了意外的回复类型"),
        }
    }
}

/// driver / 热备侧：接受客户端直连，指令进本地收件箱并按 requestId 去重。
pub async fn serve_client(
    endpoint: &Endpoint,
    inbox: Arc<Mutex<CommandInbox>>,
    summaries: Vec<SessionSummary>,
    count: usize,
) -> Result<Vec<ClientRequest>> {
    let mut received = Vec::new();
    for _ in 0..count {
        let incoming = endpoint.accept().await.context("iroh accept 结束")?;
        let conn = incoming.await?;
        let request = handle_connection(conn, &inbox, &summaries).await?;
        received.push(request);
    }
    Ok(received)
}

/// 一条客户端连接：读一个 `ClientRequest`，写一个 `ClientReply`。
/// daemon 的监听循环与测试共用这里的组帧语义。
pub async fn handle_connection(
    conn: iroh::endpoint::Connection,
    inbox: &Arc<Mutex<CommandInbox>>,
    summaries: &[SessionSummary],
) -> Result<ClientRequest> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let data = recv.read_to_end(MAX_MESSAGE).await?;
    if data.len() < 8 {
        bail!("客户端请求太短");
    }
    let len = u64::from_le_bytes(data[..8].try_into()?) as usize;
    let request: ClientRequest = serde_json::from_slice(&data[8..8 + len])?;
    let reply = match &request {
        ClientRequest::Command(command) => {
            let accepted = inbox.lock().await.submit(command.clone());
            ClientReply::CommandAck {
                request_id: command.request_id.clone(),
                accepted,
            }
        }
        ClientRequest::ListSessions => ClientReply::Sessions {
            sessions: summaries.to_vec(),
        },
    };
    let bytes = serde_json::to_vec(&reply)?;
    send.write_all(&bytes).await?;
    send.finish()?;
    conn.closed().await;
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{CommandKind, Notification, NotificationKind};

    fn command(id: &str, text: &str) -> ClientCommand {
        ClientCommand {
            request_id: id.into(),
            session_id: "s1".into(),
            kind: CommandKind::Message(text.into()),
        }
    }

    #[test]
    fn notification_body_has_no_session_content() {
        let n = Notification {
            session_id: "secret".into(),
            kind: NotificationKind::TaskDone,
        };
        assert_eq!(n.body(), "任务完成");
    }
}
