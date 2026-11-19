//! M4 验收（docs/04）：真实密钥学。
//!
//! - ed25519 节点身份与签名验证、公钥指纹核对；
//! - X25519 + HKDF + ChaCha20Poly1305 包装 DEK，只有目标节点能解开；
//! - **未批准节点拿不到密钥**（即使拿到点对点快照也解不开别人的 DEK 副本）；
//! - 凭据逐条经 age 用 DEK 加密、按版本点对点同步；
//! - **吊销后旧 DEK 立即失效**（新 DEK 只为剩余节点重包装、凭据重新加密）。

use anyhow::Result;
use jita_arbiter::PoolRegistry;
use jita_core::crypto::{NodeIdentity, PoolKeyring};

#[test]
fn m4_node_identity_signs_and_verifies_certificate() -> Result<()> {
    let node = NodeIdentity::generate("pc");
    let message = b"certificate: pc, 90 days, secrets=[GITHUB_TOKEN]";
    let signature = node.sign(message);

    NodeIdentity::verify(&node.ed25519_public, message, &signature)?;
    assert!(
        NodeIdentity::verify(&node.ed25519_public, b"tampered certificate", &signature)
            .is_err(),
        "篡改后的证书必须验签失败"
    );
    assert_eq!(node.fingerprint().len(), 16, "指纹是 8 字节 hex");
    assert_eq!(node.fingerprint(), node.fingerprint(), "同一把密钥指纹稳定");
    Ok(())
}

#[test]
fn m4_fingerprint_is_stable_per_key_and_differs_between_nodes() {
    let a = NodeIdentity::generate("pc");
    let b = NodeIdentity::generate("nas");
    assert_eq!(a.fingerprint().len(), 16);
    assert_ne!(a.fingerprint(), b.fingerprint(), "不同节点指纹应不同");
}

#[test]
fn m4_unapproved_node_cannot_obtain_dek() -> Result<()> {
    let pc = NodeIdentity::generate("pc");
    let stranger = NodeIdentity::generate("stranger");
    let mut keyring = PoolKeyring::new(&pc)?;

    // coordinator 侧只登记公钥指纹与配对码，接触不到明文 DEK
    let mut registry = PoolRegistry::new();
    let coordinator_code = registry.request_join("stranger", &stranger.fingerprint());
    assert_eq!(
        registry.pending["stranger"].fingerprint,
        stranger.fingerprint(),
        "coordinator 名册里应是真实 ed25519 公钥指纹"
    );
    assert!(registry.dek_for("stranger").is_err(), "未批准节点拿不到密钥");

    let keyring_code = keyring.request_join(&stranger);
    assert!(
        keyring.dek_for("stranger").is_err(),
        "批准前不存在为 stranger 包装的 DEK"
    );

    // 即使把点对点快照整个拿走，stranger 也解不开 pc 的那份 DEK
    let snapshot = keyring.snapshot();
    assert!(!snapshot.members.contains_key("stranger"));
    let pc_wrapped = &snapshot.members["pc"].wrapped_dek;
    assert!(
        stranger.unwrap_dek(pc_wrapped).is_err(),
        "未批准节点不能用自己的 X25519 私钥解开别人的 DEK 副本"
    );

    // 客户端核对配对码与指纹后批准；在线老成员用 stranger 的公钥重包装 DEK
    assert_eq!(keyring.pending_fingerprint("stranger").as_deref(), Some(stranger.fingerprint().as_str()));
    keyring.approve(&keyring_code)?;
    registry.approve(&coordinator_code)?;
    assert_eq!(registry.dek_for("stranger")?, 1);

    let wrapped = keyring.dek_for("stranger")?;
    let dek = stranger.unwrap_dek(wrapped)?;
    assert_eq!(dek, keyring.dek, "批准后新节点能解出真正的 DEK");
    assert_eq!(wrapped.version, keyring.version);
    Ok(())
}

#[test]
fn m4_credentials_are_age_encrypted_and_synced_peer_to_peer() -> Result<()> {
    let pc = NodeIdentity::generate("pc");
    let nas = NodeIdentity::generate("nas");
    let mut keyring = PoolKeyring::new(&pc)?;
    let code = keyring.request_join(&nas);
    keyring.approve(&code)?;

    keyring.put_credential("GITHUB_TOKEN", "ghp_real_secret_value")?;
    let credential = keyring.credential("GITHUB_TOKEN")?;
    assert_eq!(credential.version, 1);
    assert!(
        !String::from_utf8_lossy(&credential.ciphertext).contains("ghp_real_secret_value"),
        "凭据密文里不能出现明文"
    );
    assert!(
        credential.decrypt(&[0u8; 32]).is_err(),
        "错误的 DEK 解不开凭据"
    );

    let nas_dek = nas.unwrap_dek(keyring.dek_for("nas")?)?;
    assert_eq!(credential.decrypt(&nas_dek)?, "ghp_real_secret_value");

    // 点对点快照：新节点从在线成员拉取，不含明文 DEK
    let snapshot = keyring.snapshot();
    let serialized = serde_json::to_vec(&snapshot)?;
    assert!(
        !String::from_utf8_lossy(&serialized).contains("ghp_real_secret_value"),
        "同步的快照里不能出现凭据明文"
    );
    let synced_dek = PoolKeyring::apply_snapshot(&snapshot, &nas)?;
    assert_eq!(synced_dek, nas_dek, "从快照同步后解出同一个 DEK");
    Ok(())
}

#[test]
fn m4_revocation_rotates_dek_and_invalidates_old_one() -> Result<()> {
    let pc = NodeIdentity::generate("pc");
    let nas = NodeIdentity::generate("nas");
    let mut keyring = PoolKeyring::new(&pc)?;
    let code = keyring.request_join(&nas);
    keyring.approve(&code)?;
    keyring.put_credential("GITHUB_TOKEN", "ghp_real_secret_value")?;
    keyring.put_credential("ANTHROPIC_API_KEY", "sk-ant-real")?;

    let old_dek = nas.unwrap_dek(keyring.dek_for("nas")?)?;
    assert_eq!(keyring.version, 1);

    let exposed = keyring.revoke("nas")?;
    assert!(
        exposed.iter().any(|s| s.contains("GITHUB_TOKEN")),
        "应提醒上游换掉该节点接触过的凭据"
    );
    assert!(!keyring.is_member("nas"), "吊销后不在名册");
    assert!(keyring.dek_for("nas").is_err(), "被吊销节点拿不到 DEK");
    assert_eq!(keyring.version, 2, "DEK 版本必须递增");
    assert_ne!(keyring.dek, old_dek, "必须换一把新的 DEK");

    // 旧 DEK 解不开重新加密后的凭据（真实验收点）
    let new_credential = keyring.credential("GITHUB_TOKEN")?;
    assert!(
        new_credential.decrypt(&old_dek).is_err(),
        "吊销后旧 DEK 必须立即失效"
    );
    assert_eq!(new_credential.version, 2);

    // 剩余节点 pc 用新包装解出新 DEK，凭据仍可正常读取
    let pc_new_dek = pc.unwrap_dek(keyring.dek_for("pc")?)?;
    assert_eq!(pc_new_dek, keyring.dek);
    assert_eq!(new_credential.decrypt(&pc_new_dek)?, "ghp_real_secret_value");
    assert_eq!(
        keyring.credential("ANTHROPIC_API_KEY")?.decrypt(&pc_new_dek)?,
        "sk-ant-real",
        "整个凭据库都要用新 DEK 重新加密"
    );
    assert!(
        !keyring.snapshot().members.contains_key("nas"),
        "同步快照里也不能再有被吊销节点的 DEK 副本"
    );
    Ok(())
}
