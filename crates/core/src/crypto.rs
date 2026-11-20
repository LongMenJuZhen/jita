//! M4 真实密钥学（文档 04「节点入池与凭据同步」）。
//!
//! - 每个节点生成一对 ed25519 签名密钥 + 一对 X25519 加密密钥；
//! - 配对批准时由**在线老成员**（持有明文 DEK）用新节点的 X25519 公钥
//!   把 DEK 重新包一份；coordinator 全程只接触公钥指纹，拿不到明文 DEK；
//! - DEK 包装用 X25519 ECDH + HKDF-SHA256 + ChaCha20Poly1305（认证加密）；
//! - 凭据逐条用 DEK 经 **age 格式**加密，按 DEK 版本号在节点间点对点同步；
//! - 移除节点时生成新 DEK、只为剩余节点重包装、用新 DEK 重新加密整个
//!   凭据库，旧 DEK 立即失效。

use age::secrecy::SecretString;
use anyhow::{Context, Result, bail};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit},
};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use x25519_dalek::{EphemeralSecret, PublicKey, StaticSecret};

pub type Dek = [u8; 32];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    OsRng.fill_bytes(&mut b);
    b
}

fn derive_key(shared_secret: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(b"jita-x25519-dek-wrap-salt"), shared_secret);
    let mut okm = [0u8; 32];
    hk.expand(b"jita-dek-wrap-v1", &mut okm)
        .expect("32 bytes is a valid HKDF output length");
    okm
}

/// 节点身份：ed25519 签名 + X25519 加密（文档 04「身份」）。
pub struct NodeIdentity {
    pub name: String,
    signing: SigningKey,
    x25519_secret: StaticSecret,
    pub x25519_public: [u8; 32],
    pub ed25519_public: [u8; 32],
}

impl NodeIdentity {
    /// 从持久化的两把私钥重建（文档 13 阶段 5：节点身份只存本机）。
    pub fn from_secret_bytes(name: &str, ed25519: [u8; 32], x25519: [u8; 32]) -> Self {
        let signing = SigningKey::from_bytes(&ed25519);
        let x25519_secret = StaticSecret::from(x25519);
        let x25519_public = PublicKey::from(&x25519_secret).to_bytes();
        let ed25519_public = signing.verifying_key().to_bytes();
        Self {
            name: name.to_owned(),
            signing,
            x25519_secret,
            x25519_public,
            ed25519_public,
        }
    }

    pub fn ed25519_secret_bytes(&self) -> [u8; 32] {
        self.signing.to_bytes()
    }

    pub fn x25519_secret_bytes(&self) -> [u8; 32] {
        self.x25519_secret.to_bytes()
    }

    pub fn generate(name: &str) -> Self {
        let signing = SigningKey::generate(&mut OsRng);
        let x25519_secret = StaticSecret::random_from_rng(OsRng);
        let x25519_public = PublicKey::from(&x25519_secret).to_bytes();
        let ed25519_public = signing.verifying_key().to_bytes();
        Self {
            name: name.to_owned(),
            signing,
            x25519_secret,
            x25519_public,
            ed25519_public,
        }
    }

    /// 公钥指纹：客户端批准配对时核对的就是这个（SHA-256 前 8 字节）。
    pub fn fingerprint(&self) -> String {
        hex(&Sha256::digest(self.ed25519_public)[..8])
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }

    pub fn verify(public: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> Result<()> {
        let key = VerifyingKey::from_bytes(public)?;
        let sig = Signature::from_bytes(signature);
        key.verify(message, &sig)?;
        Ok(())
    }

    /// 用本节点的 X25519 私钥解开属于自己的那份 DEK。
    pub fn unwrap_dek(&self, wrapped: &WrappedDek) -> Result<Dek> {
        unwrap_dek(wrapped, &self.x25519_secret)
    }
}

/// 用接收方 X25519 公钥包装 DEK（每次用新的临时密钥 + 随机 nonce）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WrappedDek {
    pub version: u64,
    pub ephemeral_public: [u8; 32],
    pub nonce: [u8; 12],
    pub ciphertext: Vec<u8>,
}

fn wrap_dek(dek: &Dek, recipient: &[u8; 32], version: u64) -> Result<WrappedDek> {
    let ephemeral = EphemeralSecret::random_from_rng(OsRng);
    let ephemeral_public = PublicKey::from(&ephemeral);
    let shared = ephemeral.diffie_hellman(&PublicKey::from(*recipient));
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&derive_key(shared.as_bytes())));
    let nonce: [u8; 12] = random_bytes();
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), dek.as_slice())
        .map_err(|e| anyhow::anyhow!("DEK 包装加密失败: {e}"))?;
    Ok(WrappedDek {
        version,
        ephemeral_public: ephemeral_public.to_bytes(),
        nonce,
        ciphertext,
    })
}

fn unwrap_dek(wrapped: &WrappedDek, secret: &StaticSecret) -> Result<Dek> {
    let shared = secret.diffie_hellman(&PublicKey::from(wrapped.ephemeral_public));
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&derive_key(shared.as_bytes())));
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&wrapped.nonce),
            wrapped.ciphertext.as_ref(),
        )
        .map_err(|_| anyhow::anyhow!("DEK 解包失败：这份 DEK 不是用本节点公钥包装的"))?;
    if plain.len() != 32 {
        bail!("解出的 DEK 长度不对: {}", plain.len());
    }
    let mut dek = [0u8; 32];
    dek.copy_from_slice(&plain);
    Ok(dek)
}

/// 逐条用 DEK 经 age 加密的凭据（文档 04「凭据库」）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedCredential {
    pub name: String,
    /// 加密时使用的 DEK 版本；版本不符必须拒绝同步
    pub version: u64,
    pub ciphertext: Vec<u8>,
}

impl EncryptedCredential {
    fn passphrase(dek: &Dek) -> SecretString {
        SecretString::from(hex(dek))
    }

    pub fn encrypt(name: &str, value: &str, dek: &Dek, version: u64) -> Result<Self> {
        let encryptor = age::Encryptor::with_user_passphrase(Self::passphrase(dek));
        let mut ciphertext = Vec::new();
        let mut writer = encryptor.wrap_output(&mut ciphertext)?;
        writer.write_all(value.as_bytes())?;
        writer.finish()?;
        Ok(Self {
            name: name.to_owned(),
            version,
            ciphertext,
        })
    }

    pub fn decrypt(&self, dek: &Dek) -> Result<String> {
        if self.version == 0 {
            bail!("凭据缺少 DEK 版本");
        }
        let decryptor = age::Decryptor::new(&self.ciphertext[..])?;
        let identity = age::scrypt::Identity::new(Self::passphrase(dek));
        let mut reader = decryptor.decrypt(std::iter::once(&identity as _))?;
        let mut plain = Vec::new();
        reader.read_to_end(&mut plain)?;
        String::from_utf8(plain).context("凭据不是 UTF-8")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    pub fingerprint: String,
    pub x25519_public: [u8; 32],
    pub ed25519_public: [u8; 32],
    /// 只有本人能解开的 DEK 副本
    pub wrapped_dek: WrappedDek,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PendingJoin {
    code: String,
    fingerprint: String,
    x25519_public: [u8; 32],
    ed25519_public: [u8; 32],
}

/// 节点之间点对点同步的快照：**不含明文 DEK**，
/// coordinator 永远接触不到 DEK（文档 04）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PoolSnapshot {
    pub version: u64,
    pub members: BTreeMap<String, Member>,
    pub vault: BTreeMap<String, EncryptedCredential>,
}

/// 池密钥环，由一个在线成员持有；它就是「用新节点公钥重包装 DEK」的那一方。
pub struct PoolKeyring {
    pub dek: Dek,
    pub version: u64,
    members: BTreeMap<String, Member>,
    pending: BTreeMap<String, PendingJoin>,
    vault: BTreeMap<String, EncryptedCredential>,
    /// 每个节点接触过的凭据（吊销时提醒上游换掉）
    exposed: BTreeMap<String, BTreeSet<String>>,
    next_code: u64,
}

impl PoolKeyring {
    pub fn new(initial: &NodeIdentity) -> Result<Self> {
        let dek: Dek = random_bytes();
        let version = 1;
        let wrapped = wrap_dek(&dek, &initial.x25519_public, version)?;
        let mut members = BTreeMap::new();
        members.insert(
            initial.name.clone(),
            Member {
                fingerprint: initial.fingerprint(),
                x25519_public: initial.x25519_public,
                ed25519_public: initial.ed25519_public,
                wrapped_dek: wrapped,
            },
        );
        Ok(Self {
            dek,
            version,
            members,
            pending: BTreeMap::new(),
            vault: BTreeMap::new(),
            exposed: BTreeMap::new(),
            next_code: 482_731,
        })
    }

    /// `harnessd join`：返回 6 位配对码，客户端核对指纹后批准。
    pub fn request_join(&mut self, identity: &NodeIdentity) -> String {
        let code = format!("{:06}", self.next_code % 1_000_000);
        self.next_code += 1;
        self.pending.insert(
            identity.name.clone(),
            PendingJoin {
                code: code.clone(),
                fingerprint: identity.fingerprint(),
                x25519_public: identity.x25519_public,
                ed25519_public: identity.ed25519_public,
            },
        );
        code
    }

    pub fn pending_fingerprint(&self, name: &str) -> Option<String> {
        self.pending.get(name).map(|p| p.fingerprint.clone())
    }

    /// 客户端核对配对码后批准：由在线老成员用新节点 X25519 公钥重包装 DEK。
    /// 这一步之前，新节点拿不到任何可用密钥。
    pub fn approve(&mut self, code: &str) -> Result<String> {
        let name = self
            .pending
            .iter()
            .find(|(_, p)| p.code == code)
            .map(|(n, _)| n.clone())
            .context("配对码不存在或已批准")?;
        let p = self.pending.remove(&name).context("配对请求丢失")?;
        let wrapped = wrap_dek(&self.dek, &p.x25519_public, self.version)?;
        self.members.insert(
            name.clone(),
            Member {
                fingerprint: p.fingerprint,
                x25519_public: p.x25519_public,
                ed25519_public: p.ed25519_public,
                wrapped_dek: wrapped,
            },
        );
        Ok(name)
    }

    /// 未批准节点拿不到密钥。
    pub fn dek_for(&self, name: &str) -> Result<&WrappedDek> {
        let member = self
            .members
            .get(name)
            .with_context(|| format!("节点 {name} 未批准或不在名册，拿不到 DEK"))?;
        Ok(&member.wrapped_dek)
    }

    pub fn is_member(&self, name: &str) -> bool {
        self.members.contains_key(name)
    }

    pub fn member_fingerprint(&self, name: &str) -> Option<String> {
        self.members.get(name).map(|m| m.fingerprint.clone())
    }

    pub fn put_credential(&mut self, name: &str, value: &str) -> Result<()> {
        let entry = EncryptedCredential::encrypt(name, value, &self.dek, self.version)?;
        self.vault.insert(name.to_owned(), entry);
        // 所有当前成员都能解密这条凭据，吊销时要按泄露处理
        for m in self.members.keys() {
            self.exposed
                .entry(m.clone())
                .or_default()
                .insert(format!("凭据 {name}"));
        }
        Ok(())
    }

    pub fn credential(&self, name: &str) -> Result<&EncryptedCredential> {
        self.vault.get(name).with_context(|| format!("凭据 {name} 不存在"))
    }

    pub fn snapshot(&self) -> PoolSnapshot {
        PoolSnapshot {
            version: self.version,
            members: self.members.clone(),
            vault: self.vault.clone(),
        }
    }

    /// 新节点入池后从任意在线成员拉取快照（点对点，不经 Cloudflare）。
    pub fn apply_snapshot(snapshot: &PoolSnapshot, identity: &NodeIdentity) -> Result<Dek> {
        let member = snapshot
            .members
            .get(&identity.name)
            .with_context(|| format!("快照里没有 {} 的 DEK 副本", identity.name))?;
        if member.fingerprint != identity.fingerprint() {
            bail!("公钥指纹不匹配，拒绝同步");
        }
        identity.unwrap_dek(&member.wrapped_dek)
    }

    /// 移除节点：吊销证书、生成新 DEK、只为剩余节点重包装、
    /// 用新 DEK 重新加密整个凭据库；返回该节点接触过的凭据清单。
    pub fn revoke(&mut self, name: &str) -> Result<Vec<String>> {
        if !self.members.contains_key(name) {
            bail!("节点 {name} 不在名册");
        }
        let exposed: Vec<String> = self
            .exposed
            .remove(name)
            .map(|s| s.into_iter().collect())
            .unwrap_or_default();
        self.members.remove(name);
        self.pending.remove(name);

        let old_dek = self.dek;
        // 用旧 DEK 解出所有明文，再用新 DEK 重新加密
        let mut plaintexts = Vec::new();
        for (k, c) in &self.vault {
            plaintexts.push((k.clone(), c.decrypt(&old_dek)?));
        }
        self.dek = random_bytes();
        self.version += 1;
        for member in self.members.values_mut() {
            member.wrapped_dek = wrap_dek(&self.dek, &member.x25519_public, self.version)?;
        }
        let mut new_vault = BTreeMap::new();
        for (k, plain) in plaintexts {
            new_vault.insert(
                k.clone(),
                EncryptedCredential::encrypt(&k, &plain, &self.dek, self.version)?,
            );
        }
        self.vault = new_vault;
        Ok(exposed)
    }
}
