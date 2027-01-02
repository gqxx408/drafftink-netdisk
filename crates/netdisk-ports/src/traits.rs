//! I/O 边界。core 只依赖这些 trait，不依赖 axum / sqlx / 对象存储 SDK。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use drafftink_contracts::{Actor, Capability, CapabilityClaims, EventEnvelope};
use serde::{Deserialize, Serialize};

use crate::{
    dto::{
        AuditEntry, EncryptionRecord, FileRecord, FileVersionRecord, NodeRecord, ObjectHead,
        PartEtag, PartRecord, PresignedPart, QuotaUsage, ShareRecord, UploadRecord,
    },
    error::NetResult,
};

/// 元数据仓储。实现方必须在所有查询中强制 school_id 过滤。
#[async_trait]
pub trait DriveRepo: Send + Sync {
    async fn find_file_by_hash(
        &self,
        school_id: &str,
        content_hash: &str,
    ) -> NetResult<Option<FileRecord>>;
    async fn get_file(&self, school_id: &str, file_id: &str) -> NetResult<Option<FileRecord>>;
    async fn insert_file(&self, file: &FileRecord) -> NetResult<()>;
    async fn insert_encryption(&self, record: &EncryptionRecord) -> NetResult<()>;
    async fn get_encryption(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<EncryptionRecord>>;

    async fn bump_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()>;
    async fn decrement_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()>;
    async fn usage_bytes(&self, school_id: &str, owner_id: &str) -> NetResult<u64>;
    /// 返回指定主体在给定时刻的真实占用与在途预留，供配额查询与上传预检共用同一口径。
    async fn quota_usage(
        &self,
        school_id: &str,
        owner_id: &str,
        now: DateTime<Utc>,
    ) -> NetResult<QuotaUsage>;

    async fn insert_version(&self, version: &FileVersionRecord) -> NetResult<()>;
    async fn get_version_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<FileVersionRecord>>;
    async fn get_version(
        &self,
        school_id: &str,
        chain_id: &str,
        version: i64,
    ) -> NetResult<Option<FileVersionRecord>>;
    async fn list_versions(
        &self,
        school_id: &str,
        chain_id: &str,
    ) -> NetResult<Vec<FileVersionRecord>>;

    async fn get_node(&self, school_id: &str, node_id: &str) -> NetResult<Option<NodeRecord>>;
    async fn find_node_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<NodeRecord>>;
    async fn find_node_by_name(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        name: &str,
    ) -> NetResult<Option<NodeRecord>>;
    async fn list_nodes(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        owner_id: Option<&str>,
        include_deleted: bool,
        limit: i64,
        offset: i64,
    ) -> NetResult<Vec<NodeRecord>>;
    async fn insert_node(&self, node: &NodeRecord) -> NetResult<()>;
    async fn update_node(&self, node: &NodeRecord) -> NetResult<()>;
    /// 列出直接子节点（含已删除），供永久删除递归整棵子树；不分页，目录深度与宽度有限。
    async fn list_child_nodes(
        &self,
        school_id: &str,
        parent_id: &str,
    ) -> NetResult<Vec<NodeRecord>>;
    /// 删除节点行（不递归）。调用方负责先删除子节点。
    async fn delete_node_row(&self, school_id: &str, node_id: &str) -> NetResult<()>;
    /// 删除文件及其版本链与加密记录；调用方必须已确认 ref_count 归零并删除对象字节。
    async fn delete_file(&self, school_id: &str, file_id: &str) -> NetResult<()>;
    /// 回收站保留期清理专用：列出 `deleted_at <= cutoff` 的节点（跨学校）。
    /// 仅限服务端定时任务调用；删除动作仍按记录自身 school_id 处理，不做跨租户读写。
    async fn list_trash_expired(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>>;
    /// 全库名称搜索：活跃节点、按主体可见性过滤；大小写不敏感子串匹配。
    async fn search_nodes(
        &self,
        school_id: &str,
        owner_id: Option<&str>,
        query: &str,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>>;

    async fn insert_upload(&self, upload: &UploadRecord) -> NetResult<()>;
    async fn get_upload(&self, upload_id: &str) -> NetResult<Option<UploadRecord>>;
    async fn update_upload(&self, upload: &UploadRecord) -> NetResult<()>;
    async fn insert_parts(&self, parts: &[PartRecord]) -> NetResult<()>;
    async fn list_parts(&self, upload_id: &str) -> NetResult<Vec<PartRecord>>;

    async fn idempotency_get(&self, device_id: &str, change_id: &str) -> NetResult<Option<String>>;
    async fn idempotency_put(
        &self,
        device_id: &str,
        change_id: &str,
        result: &str,
    ) -> NetResult<()>;

    async fn insert_share(&self, share: &ShareRecord) -> NetResult<()>;
    async fn get_share(&self, jti: &str) -> NetResult<Option<ShareRecord>>;
    async fn revoke_share(&self, jti: &str, at: DateTime<Utc>) -> NetResult<()>;

    async fn insert_audit(&self, entry: &AuditEntry) -> NetResult<()>;
    async fn insert_event(&self, envelope: &EventEnvelope) -> NetResult<()>;
    async fn list_events(
        &self,
        school_id: &str,
        actor_id: &str,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> NetResult<Vec<EventEnvelope>>;
}

/// 幂等键。必须绑定主体，否则不同用户复用 device/change_id 会串号。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdempotencyKey {
    pub device_id: String,
    pub actor_id: String,
    pub change_id: String,
}

impl IdempotencyKey {
    pub fn new(
        device_id: impl Into<String>,
        actor_id: impl Into<String>,
        change_id: impl Into<String>,
    ) -> Self {
        Self {
            device_id: device_id.into(),
            actor_id: actor_id.into(),
            change_id: change_id.into(),
        }
    }

    /// Redis 键。设备、主体、变更号三段都参与，前缀便于扫描与清理。
    pub fn redis_key(&self) -> String {
        format!(
            "drive:idem:{}:{}:{}",
            self.device_id, self.actor_id, self.change_id
        )
    }

    /// 持久层复合键沿用既有口径：device_id + (actor_id:change_id)。
    pub fn durable_key(&self) -> String {
        format!("{}:{}", self.actor_id, self.change_id)
    }
}

/// 幂等存储端口。Redis 是快路径，PG 是持久层；两者都不参与业务逻辑。
#[async_trait]
pub trait IdempotencyStore: Send + Sync {
    async fn get(&self, key: &IdempotencyKey) -> NetResult<Option<String>>;
    /// 原子写入；false 表示已有其他请求胜出。
    async fn set_nx(&self, key: &IdempotencyKey, value: &str, ttl_secs: i64) -> NetResult<bool>;
}

/// 对象存储抽象。Silo 只是当前适配器，后续可换其他 S3 兼容实现。
#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn initiate_upload(
        &self,
        object_key: &str,
        content_hash: &str,
        size_bytes: u64,
    ) -> NetResult<String>;
    async fn presign_upload_part(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        part_number: u32,
        content_hash: &str,
        ttl_secs: i64,
    ) -> NetResult<PresignedPart>;
    async fn presign_download(
        &self,
        object_key: &str,
        ttl_secs: i64,
    ) -> NetResult<(String, DateTime<Utc>)>;
    async fn complete_multipart(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        parts: &[PartEtag],
    ) -> NetResult<Option<String>>;
    async fn abort_upload(&self, object_key: &str, s3_upload_id: &str) -> NetResult<()>;
    async fn head_object(&self, object_key: &str) -> NetResult<ObjectHead>;
    /// 永久删除对象字节。S3 DELETE 对不存在的 Key 也返回成功，天然可重试。
    async fn delete_object(&self, object_key: &str) -> NetResult<()>;
}

/// 能力卡券端口。生产实现由 API 层经 drafftink-id HTTP 接口完成签发/验签/撤销，
/// 撤销真相源在身份服务；core 不直接依赖身份服务，便于测试与跨端复用。
/// `caller_token` 为发起请求者的 Bearer token，身份服务据此审计与授权。
#[async_trait]
pub trait CapabilityPort: Send + Sync {
    async fn issue_share(
        &self,
        actor: &Actor,
        file_id: &str,
        permission: Capability,
        ttl_secs: i64,
        caller_token: &str,
    ) -> NetResult<(String, CapabilityClaims)>;
    async fn verify_share(&self, token: &str, file_id: &str) -> NetResult<CapabilityClaims>;
    async fn revoke_share(&self, jti: &str, caller_token: &str) -> NetResult<()>;
}

/// 限流维度。设计文档要求按主体与 IP 双维度，任一超限即拒绝。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RateDimension {
    Subject,
    Ip,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitKey {
    pub action: String,
    pub dimension: RateDimension,
    pub subject: String,
}

impl RateLimitKey {
    pub fn new(
        action: impl Into<String>,
        dimension: RateDimension,
        subject: impl Into<String>,
    ) -> Self {
        Self {
            action: action.into(),
            dimension,
            subject: subject.into(),
        }
    }

    /// 固定窗口键。now 由调用方注入，保持端口层零时钟依赖。
    pub fn redis_key(&self, window_secs: i64, now: i64) -> String {
        let bucket = now.div_euclid(window_secs.max(1));
        format!(
            "drive:rl:{}:{}:{}:{}",
            self.action,
            match self.dimension {
                RateDimension::Subject => "sub",
                RateDimension::Ip => "ip",
            },
            self.subject,
            bucket
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RateDecision {
    pub allowed: bool,
    pub remaining: u64,
    pub retry_after_secs: i64,
}

/// 限流端口。Redis 故障时由调用方决定放行或拒绝（fail-open / fail-closed）。
#[async_trait]
pub trait RateLimiter: Send + Sync {
    async fn consume(
        &self,
        key: &RateLimitKey,
        limit: u64,
        window_secs: i64,
    ) -> NetResult<RateDecision>;
}

/// 加密端口。DEK 只在授权响应中出现，数据库只存封装态；实现拿独立密钥环。
pub trait EncryptionPort: Send + Sync {
    /// 生成每文件 DEK 与 nonce，返回明文授权和落库封装态。
    fn issue_grant(
        &self,
        school_id: &str,
        owner_id: &str,
        content_hash: &str,
        sensitivity: crate::dto::Sensitivity,
    ) -> NetResult<(crate::dto::EncryptionGrant, crate::dto::WrappedDek)>;

    /// 用服务端独立 KEK 解封已授权的 DEK。
    fn open_grant(
        &self,
        wrapped: &crate::dto::WrappedDek,
        school_id: &str,
        owner_id: &str,
        content_hash: &str,
        content_nonce_b64: &str,
    ) -> NetResult<crate::dto::EncryptionGrant>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_key_separates_dimensions_and_windows() {
        let subject = RateLimitKey::new("upload", RateDimension::Subject, "teacher-1");
        let ip = RateLimitKey::new("upload", RateDimension::Ip, "127.0.0.1");
        assert!(subject.redis_key(60, 0).contains(":sub:"));
        assert!(ip.redis_key(60, 0).contains(":ip:"));
        assert_ne!(ip.redis_key(60, 0), ip.redis_key(60, 60));
        assert_eq!(ip.redis_key(60, 59), ip.redis_key(60, 0));
    }

    #[test]
    fn idempotency_key_binds_device_actor_and_change() {
        let key = IdempotencyKey::new("dev-1", "teacher-1", "change-1");
        assert_eq!(key.redis_key(), "drive:idem:dev-1:teacher-1:change-1");
        assert_eq!(key.durable_key(), "teacher-1:change-1");
        assert_ne!(
            key.redis_key(),
            IdempotencyKey::new("dev-1", "student-1", "change-1").redis_key()
        );
    }
}
