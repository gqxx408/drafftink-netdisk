//! 服务端内部 DTO 与持久化记录。跨产品引用一律复用 contracts 的 FileRef。

use chrono::{DateTime, Utc};
use drafftink_contracts::{ActorRole, Capability, EventEnvelope, FileRef};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PART_SIZE: u64 = 8 * 1024 * 1024;

/// L1–L4 敏感分级。L3+ 必须加密、不得公开分享、下载需双人复核。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    #[default]
    L1,
    L2,
    L3,
    L4,
}

impl Sensitivity {
    pub fn requires_encryption(self) -> bool {
        matches!(self, Self::L3 | Self::L4)
    }

    pub fn allows_public_share(self) -> bool {
        !self.requires_encryption()
    }

    pub fn requires_dual_review(self) -> bool {
        self.requires_encryption()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "l1",
            Self::L2 => "l2",
            Self::L3 => "l3",
            Self::L4 => "l4",
        }
    }
}

/// 下发给客户端 core 的短期解密授权。Debug 必须脱敏，防止日志泄露 DEK。
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionGrant {
    pub algorithm: String,
    pub key_id: String,
    pub dek_b64: String,
    pub nonce_b64: String,
    /// AEAD associated data，客户端加解密必须使用同一上下文串。
    pub aad: String,
}

impl std::fmt::Debug for EncryptionGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptionGrant")
            .field("algorithm", &self.algorithm)
            .field("key_id", &self.key_id)
            .field("dek_b64", &"<redacted>")
            .field("nonce_b64", &"<redacted>")
            .finish()
    }
}

/// 落库封装态：只有服务端独立密钥环可解封，PostgreSQL 中不出现明文 DEK。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WrappedDek {
    pub key_id: String,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub aad: String,
}

/// 上传阶段落库的服务端加密参数（不含明文 DEK）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionStored {
    pub algorithm: String,
    pub key_id: String,
    pub nonce_b64: String,
    pub wrapped: WrappedDek,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionRecord {
    pub file_id: String,
    pub school_id: String,
    pub sensitivity: Sensitivity,
    pub key_id: String,
    pub algorithm: String,
    /// 文件内容 AEAD nonce，与封装 DEK 的 nonce 分开。
    pub nonce_b64: String,
    pub wrapped: WrappedDek,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Dir,
    File,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UploadStatus {
    Pending,
    Uploading,
    Completed,
    Cancelled,
    Expired,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileRecord {
    pub id: String,
    pub school_id: String,
    pub content_hash: String,
    pub object_key: String,
    pub size_bytes: u64,
    pub mime: String,
    pub version_id: Option<String>,
    pub sensitivity: Sensitivity,
    pub ref_count: i64,
    pub owner_id: String,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

/// 应用层版本链记录。Silo 的 x-amz-version-id 只作为可选元数据记录，绝不作为版本口径。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileVersionRecord {
    pub id: String,
    /// 版本链稳定 ID（等于首版文件 ID）。
    pub chain_id: String,
    pub version: i64,
    pub file_id: String,
    pub school_id: String,
    pub sensitivity: Sensitivity,
    pub content_hash: String,
    pub object_key: String,
    pub size_bytes: u64,
    pub mime: String,
    pub s3_version_id: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileVersionView {
    pub chain_id: String,
    pub version: i64,
    pub file_id: String,
    pub sensitivity: Sensitivity,
    pub content_hash: String,
    pub size_bytes: u64,
    pub mime: String,
    pub s3_version_id: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeRecord {
    pub id: String,
    pub school_id: String,
    pub parent_id: Option<String>,
    pub kind: NodeKind,
    pub name: String,
    pub owner_id: String,
    pub file_id: Option<String>,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadRecord {
    pub id: String,
    pub school_id: String,
    pub owner_id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub content_hash: String,
    pub object_key: String,
    pub size_bytes: u64,
    pub mime: String,
    /// S3 multipart upload id；秒传或单 PUT 时为 None。
    pub s3_upload_id: Option<String>,
    pub device_id: String,
    pub change_id: String,
    pub version_of: Option<String>,
    pub sensitivity: Sensitivity,
    /// WrappedDek 的 JSON；明文 DEK 只在授权响应中出现。
    pub encryption_json: Option<String>,
    pub status: UploadStatus,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PartRecord {
    pub upload_id: String,
    pub part_number: u32,
    pub size_bytes: u64,
    pub etag: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareRecord {
    pub id: String,
    pub school_id: String,
    pub file_id: String,
    pub capability_jti: String,
    pub scope: String,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: String,
    pub actor_id: String,
    pub action: String,
    pub resource_id: String,
    pub outcome: String,
    /// 只存摘要，不存文件名、内容或凭据。
    pub detail_hash: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CreateUploadRequest {
    pub parent_id: Option<String>,
    pub name: String,
    pub size_bytes: u64,
    pub mime: String,
    pub content_hash: String,
    pub device_id: String,
    pub change_id: String,
    /// 续写已有文件的版本链；None 表示新文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_of: Option<String>,
    /// 默认 L1；L3+ 必须由服务端加密并双人复核下载。
    #[serde(default)]
    pub sensitivity: Sensitivity,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadIntent {
    pub upload_id: String,
    pub object_key: String,
    pub part_size: u64,
    pub part_count: u32,
    /// 秒传时直接返回文件引用；非秒传为 None。
    pub instant_file: Option<FileRef>,
    /// 同一 device_id + change_id 的重放返回同一意图。
    pub duplicate: bool,
    /// L3+ 的加密授权：客户端 core 先加密字节再 PUT 到预签名 URL。
    pub encryption: Option<EncryptionGrant>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HeaderPair {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PresignedPart {
    pub part_number: u32,
    pub url: String,
    pub headers: Vec<HeaderPair>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PartEtag {
    pub part_number: u32,
    pub etag: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectHead {
    pub size_bytes: u64,
    pub content_hash: Option<String>,
    pub version_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DownloadLink {
    pub url: String,
    pub expires_at: DateTime<Utc>,
    pub file: FileRef,
    pub encryption: Option<EncryptionGrant>,
    pub reviewer_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeView {
    pub id: String,
    pub parent_id: Option<String>,
    pub kind: NodeKind,
    pub name: String,
    pub owner_id: String,
    pub file: Option<FileRef>,
    pub sensitivity: Sensitivity,
    pub deleted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeAction {
    CreateDir,
    Rename,
    Move,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NodeMutation {
    pub action: NodeAction,
    pub name: Option<String>,
    pub parent_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareRequest {
    pub file_id: String,
    pub permission: Capability,
    pub ttl_seconds: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareView {
    pub jti: String,
    pub file_id: String,
    pub capability_token: String,
    pub permission: Capability,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EventPage {
    pub events: Vec<EventEnvelope>,
    pub next_cursor: Option<String>,
}

/// 配额口径（角色 → 字节）。默认拒绝：未列出的角色为 0。
pub fn quota_bytes(role: ActorRole) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    match role {
        ActorRole::Student => 2 * GIB,
        ActorRole::Teacher => 10 * GIB,
        ActorRole::ClassTeacher | ActorRole::Dean => 20 * GIB,
        ActorRole::SchoolAdmin | ActorRole::AssetAdmin => 50 * GIB,
        ActorRole::Parent => 512 * 1024 * 1024,
        _ => 0,
    }
}

/// 仓储层的真实占用快照。
///
/// - `used_bytes`：按 `drive_file.owner_id` 归属的所有文件行（含历史版本对象）字节和；
///   秒传复用已有对象，不为新引用重复计字节。
/// - `reserved_bytes`：`pending` / `uploading` 且尚未过期的在途上传字节和，
///   防止并发上传同时通过预检而突破配额。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuotaUsage {
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub file_count: u64,
    pub pending_upload_count: u64,
}

impl QuotaUsage {
    /// 已占用与在途预留之和，使用饱和加法避免整数溢出绕过配额。
    pub fn committed_bytes(&self) -> u64 {
        self.used_bytes.saturating_add(self.reserved_bytes)
    }
}

/// `GET /api/drive/quota` 的响应；只暴露本主体的配额快照，不暴露他人数据。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaView {
    pub school_id: String,
    pub owner_id: String,
    pub role: ActorRole,
    pub quota_bytes: u64,
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub available_bytes: u64,
    pub file_count: u64,
    pub pending_upload_count: u64,
}

/// 永久删除（purge）结果统计。对象删除是真实不可逆动作，统计只含计数与字节数。
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PurgeReport {
    /// 实际删除的节点行数（含目录与其子树）。
    pub purged_nodes: u64,
    /// 最后一个引用被释放的文件数；对应 Silo 对象删除与元数据行清理。
    pub deleted_objects: u64,
    /// 释放的真实存储字节（按被删除的 drive_file.size_bytes 累计）。
    pub freed_bytes: u64,
}
