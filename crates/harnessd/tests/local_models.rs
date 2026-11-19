//! docs/06 M6 端侧模型服务验收：
//! - 模型文件按内容寻址、经真实 iroh 在节点间点对点拉取；
//! - 容器里的仿 OpenAI 本地接口分流到正确的推理端点；
//! - 装模型的节点掉线时换一台有能力的节点；
//! - 显存不足时请求排队；
//! - 推理请求经真实 iroh 转发到目标节点，输出写进工作区。

use anyhow::Result;
use harness_core::local_models::*;
use iroh::{Endpoint, endpoint::presets};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

fn tmp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "harness-m6-{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn free_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    addr
}

fn descriptor(id: &str, hash: &str, vram_mb: u64, kind: ModelKind) -> ModelDescriptor {
    ModelDescriptor {
        id: id.into(),
        kind,
        hash: hash.into(),
        size_bytes: 0,
        vram_mb,
        backend: "stub".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn content_addressed_model_sync_over_iroh() -> Result<()> {
    let root = tmp("sync");
    let provider_dir = root.join("provider-models");
    let requester_dir = root.join("requester-models");
    let mut provider = ModelRegistry::new(&provider_dir)?;
    let requester = ModelRegistry::new(&requester_dir)?;

    // 一个「几 GB 级」的大文件用较长字节串模拟，验证 QUIC 流式传输
    let bytes = b"jita-model-weights-v3;".repeat(200_000);
    let hash = content_hash(&bytes);
    provider.publish(&hash, &bytes)?;
    provider.register(NodeCapabilities {
        node: "pc".into(),
        gpu: Some("RTX 4070".into()),
        vram_mb: 12288,
        models: vec![descriptor("sdxl", &hash, 6000, ModelKind::ImageGeneration)],
    });

    let provider_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![MODEL_ALPN.to_vec()])
        .bind()
        .await?;
    let requester_ep = Endpoint::bind(presets::Minimal).await?;
    let serve = tokio::spawn({
        let ep = provider_ep.clone();
        async move { serve_models(&ep, &provider, 1).await }
    });

    let path = fetch_model(&requester_ep, provider_ep.addr(), &requester, &hash).await?;
    let served = serve.await??;
    assert_eq!(served, vec![hash.clone()]);
    assert!(path.exists());
    assert!(requester.verify_local(&hash)?, "拉取后内容 hash 必须匹配");
    assert_eq!(requester.read_local(&hash)?, bytes, "点对点拉取的字节必须完全一致");
    assert_eq!(requester.providers_for(&hash), Vec::<String>::new(), "请求方尚未声明该模型");

    provider_ep.close().await;
    requester_ep.close().await;
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("M6 模型内容寻址同步通过：{} 字节经真实 iroh 拉取，hash 一致", bytes.len());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_style_endpoint_fails_over_to_another_node() -> Result<()> {
    let root = tmp("endpoint");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let mut registry = ModelRegistry::new(&root.join("models"))?;
    let hash = content_hash(b"sdxl-weights");
    let model = descriptor("sdxl", &hash, 4000, ModelKind::ImageGeneration);
    for node in ["pc-1", "pc-2"] {
        registry.register(NodeCapabilities {
            node: node.into(),
            gpu: Some("RTX 4070".into()),
            vram_mb: 8000,
            models: vec![model.clone()],
        });
    }

    // pc-1「掉线」，只剩 pc-2 能接手（docs/06 换节点重试）
    let online: BTreeSet<String> = ["pc-2".to_owned()].into_iter().collect();
    let transport = Arc::new(StubTransport {
        workspace: workspace.clone(),
        online,
    });
    let gateway = Arc::new(Mutex::new(ModelGateway::new(
        registry,
        VramScheduler::new(8000, Duration::from_secs(60)),
        transport,
        &workspace,
    )));
    let addr = free_addr();
    let handle = LocalModelEndpoint {
        addr,
        gateway: gateway.clone(),
    }
    .spawn()
    .await?;

    // 统一接口：列模型
    let models = http_get_json(addr, "/v1/models").await?;
    assert_eq!(models["object"], "list");
    assert_eq!(models["data"].as_array().unwrap().len(), 1);
    assert_eq!(models["data"][0]["id"], "sdxl");

    // 三类端点分别对应三种模型类型（这里用绘图端点）
    let response = http_post_json(
        addr,
        "/v1/images/generations",
        &json!({"model": "sdxl", "prompt": "a cat on a roof"}),
    )
    .await?;
    assert_eq!(response["object"], "model.output");
    assert_eq!(response["node"], "pc-2", "pc-1 掉线后应换到 pc-2");
    assert_eq!(response["model"], hash);

    // 生成的输出写进工作区，随快照同步；内容 hash 可校验
    let output_path = response["output_path"].as_str().unwrap();
    let output = std::fs::read(workspace.join(output_path))?;
    assert!(String::from_utf8_lossy(&output).contains("a cat on a roof"));
    assert_eq!(content_hash(&output), response["output_hash"].as_str().unwrap());

    // 未知模型报错、不执行
    let bad = http_post_json(
        addr,
        "/v1/images/generations",
        &json!({"model": "unknown", "prompt": "x"}),
    )
    .await?;
    assert!(bad["error"].as_str().unwrap().contains("没有模型"));

    handle.abort();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn vram_exhaustion_queues_requests() -> Result<()> {
    let root = tmp("vram");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let mut registry = ModelRegistry::new(&root.join("models"))?;
    let models = [
        descriptor("sdxl", &content_hash(b"a"), 6000, ModelKind::ImageGeneration),
        descriptor("whisper", &content_hash(b"b"), 6000, ModelKind::SpeechToText),
    ];
    registry.register(NodeCapabilities {
        node: "pc".into(),
        gpu: Some("RTX 4070 8GB".into()),
        vram_mb: 8000,
        models: models.to_vec(),
    });
    let online: BTreeSet<String> = ["pc".to_owned()].into_iter().collect();
    let transport = Arc::new(StubTransport { workspace: workspace.clone(), online });
    let gateway = Arc::new(Mutex::new(ModelGateway::new(
        registry,
        VramScheduler::new(8000, Duration::from_secs(60)),
        transport,
        &workspace,
    )));
    let addr = free_addr();
    let handle = LocalModelEndpoint { addr, gateway }.spawn().await?;

    let first = http_post_json(
        addr,
        "/v1/images/generations",
        &json!({"model": "sdxl", "prompt": "first"}),
    )
    .await?;
    assert_eq!(first["object"], "model.output");

    // 第二个模型需要 6000MB，剩余显存不足 → 排队，不执行
    let second = http_post_json(
        addr,
        "/v1/audio/transcriptions",
        &json!({"model": "whisper", "input": "second"}),
    )
    .await?;
    assert_eq!(second["queued"], true, "显存不足必须排队");
    assert!(second["reason"].as_str().unwrap().contains("排队"));

    handle.abort();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn inference_request_is_forwarded_over_iroh() -> Result<()> {
    let root = tmp("infer");
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;

    let provider_ep = Endpoint::builder(presets::Minimal)
        .alpns(vec![INFER_ALPN.to_vec()])
        .bind()
        .await?;
    let requester_ep = Endpoint::bind(presets::Minimal).await?;
    let serve = tokio::spawn({
        let ep = provider_ep.clone();
        async move { serve_inference(&ep, 1).await }
    });

    let mut providers = BTreeMap::new();
    providers.insert("pc".to_owned(), provider_ep.addr());
    let transport = IrohModelTransport {
        endpoint: Arc::new(requester_ep),
        providers,
        online: ["pc".to_owned()].into_iter().collect(),
        workspace: workspace.clone(),
    };
    let request = ModelRequest {
        id: "req-42".into(),
        model_hash: content_hash(b"weights"),
        vram_mb: 4000,
        kind: ModelKind::TextToSpeech,
        prompt: "hello".into(),
    };
    let response = transport.infer("pc", &request).await?;
    assert_eq!(response.request_id, "req-42");
    assert_eq!(response.node, "provider");
    assert!(workspace.join(&response.output_path).exists());
    assert!(
        String::from_utf8_lossy(&std::fs::read(workspace.join(&response.output_path))?)
            .contains("forwarded via iroh"),
        "转发后的输出应写进请求方工作区"
    );

    let received = serve.await??;
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].id, "req-42");
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("M6 iroh 推理转发通过：请求经真实 QUIC 到 provider 节点，输出写回工作区");
    Ok(())
}
