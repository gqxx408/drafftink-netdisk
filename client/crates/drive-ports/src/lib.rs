//! 客户端端口层：DTO、trait 与稳定错误码，零 I/O。
//! 大文件字节不经过前端 IPC；这里只传相对路径、ID 与预签名 URL。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use drafftink_contracts::{EventEnvelope, FileRef};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type DriveResult<T> = Result<T, DriveError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{code}: {message}")]
pub struct DriveError {
    pub code: String,
    pub message: String,
}

impl DriveError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("E_DRIVE_INVALID_ARGUMENT", message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new("E_DRIVE_STORAGE", message)
    }

    pub fn network(message: impl Into<String>) -> Self {
        Self::new("E_DRIVE_NETWORK", message)
    }

    pub fn cancelled() -> Self {
        Self::new("E_DRIVE_CANCELLED", "操作已取消")
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new("E_DRIVE_CONFLICT", message)
    }

    /// 服务端 ErrorPayload 的 JSON 解析；不回显 token 或连接串。
    pub fn from_payload(code: &str, message: &str) -> Self {
        Self::new(code, message)
    }
}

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

    pub fn as_str(self) -> &'static str {
        match self {
            Self::L1 => "l1",
            Self::L2 => "l2",
            Self::L3 => "l3",
            Self::L4 => "l4",
        }
    }
}

/// 服务端下发的解密授权。Debug 脱敏，日志禁止输出 DEK。
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EncryptionGrant {
    pub algorithm: String,
    pub key_id: String,
    pub dek_b64: String,
    pub nonce_b64: String,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Dir,
    File,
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadIntent {
    pub upload_id: String,
    pub object_key: String,
    pub part_size: u64,
    pub part_count: u32,
    pub instant_file: Option<FileRef>,
    pub duplicate: bool,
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
pub struct DownloadLink {
    pub url: String,
    pub expires_at: DateTime<Utc>,
    pub file: FileRef,
    pub encryption: Option<EncryptionGrant>,
    pub reviewer_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileVersion {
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
pub struct EventPage {
    pub events: Vec<EventEnvelope>,
    pub next_cursor: Option<String>,
}

/// 服务端配额快照；`usedBytes` 为真实占用，`reservedBytes` 为在途未过期上传。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaView {
    pub school_id: String,
    pub owner_id: String,
    pub role: String,
    pub quota_bytes: u64,
    pub used_bytes: u64,
    pub reserved_bytes: u64,
    pub available_bytes: u64,
    pub file_count: u64,
    pub pending_upload_count: u64,
}

/// 永久删除结果统计；对象删除不可逆，前端必须先确认。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PurgeStats {
    pub purged_nodes: u64,
    pub deleted_objects: u64,
    pub freed_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CreateUploadRequest {
    pub name: String,
    pub size_bytes: u64,
    pub mime: String,
    pub content_hash: String,
    pub device_id: String,
    pub change_id: String,
    pub parent_id: Option<String>,
    pub version_of: Option<String>,
    pub sensitivity: Sensitivity,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum NodeMutation {
    Rename { name: String },
    Move { parent_id: Option<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareView {
    pub jti: String,
    pub capability_token: String,
    pub file_id: String,
    pub permission: String,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UploadStatus {
    Queued,
    Hashing,
    Uploading,
    Completing,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadPartState {
    pub part_number: u32,
    pub etag: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadTask {
    pub local_id: String,
    /// 相对路径，前端不传绝对路径给 Rust core 以外的层。
    pub relative_path: String,
    pub display_name: String,
    pub parent_id: Option<String>,
    pub content_hash: String,
    pub size_bytes: u64,
    pub mime: String,
    pub sensitivity: Sensitivity,
    pub version_of: Option<String>,
    pub device_id: String,
    pub change_id: String,
    pub upload_id: Option<String>,
    /// 断点续传必须持久化 grant，否则 L3+ 重连后无法加密剩余分片。
    pub encryption: Option<EncryptionGrant>,
    pub part_size: u64,
    pub part_count: u32,
    pub parts: Vec<UploadPartState>,
    pub status: UploadStatus,
    pub error_code: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PendingOpKind {
    Rename,
    Move,
    Delete,
    Restore,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PendingOp {
    pub id: String,
    pub kind: PendingOpKind,
    pub node_id: String,
    pub payload: serde_json::Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProgressEvent {
    pub task_id: String,
    pub status: UploadStatus,
    pub uploaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

/// 长活 token 只存在 Rust 层；前端仅在设置页写入一次，之后不再持有。
pub trait TokenProvider: Send + Sync {
    fn token(&self) -> Option<String>;
}

/// 本地 SQLite 仓储端口。实现必须只接受相对路径。
#[async_trait]
pub trait LocalRepo: Send + Sync {
    async fn upsert_nodes(&self, nodes: &[NodeView]) -> DriveResult<()>;
    async fn list_cached_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>>;
    async fn enqueue_upload(&self, task: &UploadTask) -> DriveResult<()>;
    async fn update_upload(&self, task: &UploadTask) -> DriveResult<()>;
    async fn get_upload(&self, local_id: &str) -> DriveResult<Option<UploadTask>>;
    async fn list_uploads(&self) -> DriveResult<Vec<UploadTask>>;
    /// task_id 是本地队列 ID（不是服务端 upload_id），确保断点续传能找回任务。
    async fn set_part_etag(&self, task_id: &str, part_number: u32, etag: &str) -> DriveResult<()>;
    async fn enqueue_op(&self, op: &PendingOp) -> DriveResult<()>;
    async fn list_ops(&self) -> DriveResult<Vec<PendingOp>>;
    async fn remove_op(&self, id: &str) -> DriveResult<()>;
}

/// HTTP 传输端口。token 由实现层从 TokenProvider 注入，不进入前端。
#[async_trait]
pub trait Transport: Send + Sync {
    async fn create_upload(&self, req: &CreateUploadRequest) -> DriveResult<UploadIntent>;
    async fn presign_parts(&self, upload_id: &str) -> DriveResult<Vec<PresignedPart>>;
    async fn complete_upload(&self, upload_id: &str, parts: &[PartEtag]) -> DriveResult<FileRef>;
    async fn cancel_upload(&self, upload_id: &str) -> DriveResult<()>;
    async fn download_url(
        &self,
        file_id: &str,
        version: Option<i64>,
        reviewer_token: Option<&str>,
    ) -> DriveResult<DownloadLink>;
    async fn list_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>>;
    async fn search_nodes(&self, query: &str, limit: i64) -> DriveResult<Vec<NodeView>>;
    async fn mutate_node(&self, node_id: &str, mutation: &NodeMutation) -> DriveResult<NodeView>;
    async fn delete_node(&self, node_id: &str) -> DriveResult<()>;
    async fn restore_node(&self, node_id: &str) -> DriveResult<()>;
    async fn purge_node(&self, node_id: &str) -> DriveResult<PurgeStats>;
    async fn create_share(
        &self,
        file_id: &str,
        permission: &str,
        ttl_secs: Option<i64>,
    ) -> DriveResult<ShareView>;
    async fn revoke_share(&self, jti: &str) -> DriveResult<()>;
    async fn list_versions(&self, file_id: &str) -> DriveResult<Vec<FileVersion>>;
    async fn events(&self, since: Option<&str>, limit: i64) -> DriveResult<EventPage>;
    async fn quota(&self) -> DriveResult<QuotaView>;
    async fn activate_version(&self, file_id: &str, version: i64) -> DriveResult<FileRef>;
    async fn fetch_bytes(&self, url: &str, headers: &[HeaderPair]) -> DriveResult<Vec<u8>>;
    /// 流式写入本地文件，字节不经过前端 IPC。
    async fn download_to(
        &self,
        url: &str,
        headers: &[HeaderPair],
        target: &Path,
    ) -> DriveResult<u64>;
    async fn put_bytes(
        &self,
        url: &str,
        headers: &[HeaderPair],
        bytes: Vec<u8>,
    ) -> DriveResult<String>;
}

/// 只发合并后的状态事件，不做逐分片事件轰炸。
pub trait ProgressSink: Send + Sync {
    fn emit(&self, event: &ProgressEvent);
}

/// 路径白名单：bridge 实现，core 只能通过它解析路径。
pub trait PathPolicy: Send + Sync {
    fn resolve_inbound(&self, relative: &str) -> DriveResult<PathBuf>;
    fn resolve_outbound(&self, relative: &str) -> DriveResult<PathBuf>;
    fn to_relative(&self, absolute: &Path) -> DriveResult<String>;
}

/// 客户端 L3+ 内容加解密。
pub trait ContentCipher: Send + Sync {
    fn encrypt(&self, grant: &EncryptionGrant, plaintext: &[u8]) -> DriveResult<Vec<u8>>;
    fn decrypt(&self, grant: &EncryptionGrant, ciphertext: &[u8]) -> DriveResult<Vec<u8>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_dek() {
        let grant = EncryptionGrant {
            algorithm: "AES-256-GCM".to_owned(),
            key_id: "k1".to_owned(),
            dek_b64: "SECRET-DEK".to_owned(),
            nonce_b64: "NONCE".to_owned(),
            aad: "drafftink-drive:v1:s:o:h".to_owned(),
        };
        let debug = format!("{grant:?}");
        assert!(debug.contains("<redacted>"));
        assert!(!debug.contains("SECRET-DEK"));
        assert!(!debug.contains("NONCE"));
    }

    #[test]
    fn error_codes_are_stable() {
        assert_eq!(DriveError::cancelled().code, "E_DRIVE_CANCELLED");
        assert_eq!(DriveError::invalid("x").code, "E_DRIVE_INVALID_ARGUMENT");
        assert_eq!(DriveError::conflict("x").code, "E_DRIVE_CONFLICT");
    }
}
