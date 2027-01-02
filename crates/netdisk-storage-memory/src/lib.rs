//! 内存适配器：行为对齐生产适配器，但不持久化。
//! 仅用于 core 的确定性测试与本地演示；生产必须使用 netdisk-storage-pg / -s3。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use drafftink_contracts::{Actor, Capability, CapabilityClaims, EventEnvelope};
use netdisk_ports::{
    error::{NetError, NetResult},
    AuditEntry, CapabilityPort, DriveRepo, EncryptionRecord, FileRecord, FileVersionRecord,
    HeaderPair, NodeRecord, ObjectHead, ObjectStore, PartEtag, PartRecord, PresignedPart,
    QuotaUsage, RateDecision, RateLimitKey, RateLimiter, ShareRecord, UploadRecord, UploadStatus,
};
use uuid::Uuid;

#[derive(Default)]
struct RepoState {
    files: HashMap<String, FileRecord>,
    encryptions: HashMap<String, EncryptionRecord>,
    versions: HashMap<String, FileVersionRecord>,
    nodes: HashMap<String, NodeRecord>,
    uploads: HashMap<String, UploadRecord>,
    parts: HashMap<String, Vec<PartRecord>>,
    idempotency: HashMap<(String, String), String>,
    shares: HashMap<String, ShareRecord>,
    audits: Vec<AuditEntry>,
    events: Vec<EventEnvelope>,
}

#[derive(Default)]
pub struct MemoryRepo {
    state: Mutex<RepoState>,
}

impl MemoryRepo {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn audit_count(&self) -> usize {
        self.state.lock().expect("mutex poisoned").audits.len()
    }

    pub fn event_count(&self) -> usize {
        self.state.lock().expect("mutex poisoned").events.len()
    }
}

#[async_trait]
impl DriveRepo for MemoryRepo {
    async fn find_file_by_hash(
        &self,
        school_id: &str,
        hash: &str,
    ) -> NetResult<Option<FileRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .files
            .values()
            .find(|f| f.school_id == school_id && f.content_hash == hash)
            .cloned())
    }

    async fn get_file(&self, school_id: &str, file_id: &str) -> NetResult<Option<FileRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .files
            .get(file_id)
            .filter(|f| f.school_id == school_id)
            .cloned())
    }

    async fn insert_file(&self, file: &FileRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .files
            .insert(file.id.clone(), file.clone());
        Ok(())
    }

    async fn bump_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        let file = state
            .files
            .get_mut(file_id)
            .filter(|f| f.school_id == school_id)
            .ok_or(NetError::NotFound)?;
        file.ref_count += 1;
        Ok(())
    }

    async fn insert_encryption(&self, record: &EncryptionRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .encryptions
            .insert(record.file_id.clone(), record.clone());
        Ok(())
    }

    async fn get_encryption(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<EncryptionRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .encryptions
            .get(file_id)
            .filter(|e| e.school_id == school_id)
            .cloned())
    }

    async fn decrement_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        let file = state
            .files
            .get_mut(file_id)
            .filter(|f| f.school_id == school_id)
            .ok_or(NetError::NotFound)?;
        file.ref_count = file.ref_count.saturating_sub(1);
        Ok(())
    }

    async fn insert_version(&self, version: &FileVersionRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .versions
            .insert(version.id.clone(), version.clone());
        Ok(())
    }

    async fn get_version_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<FileVersionRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .versions
            .values()
            .find(|v| v.school_id == school_id && v.file_id == file_id)
            .cloned())
    }

    async fn get_version(
        &self,
        school_id: &str,
        chain_id: &str,
        version: i64,
    ) -> NetResult<Option<FileVersionRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .versions
            .values()
            .find(|v| v.school_id == school_id && v.chain_id == chain_id && v.version == version)
            .cloned())
    }

    async fn list_versions(
        &self,
        school_id: &str,
        chain_id: &str,
    ) -> NetResult<Vec<FileVersionRecord>> {
        let mut versions: Vec<FileVersionRecord> = self
            .state
            .lock()
            .expect("mutex poisoned")
            .versions
            .values()
            .filter(|v| v.school_id == school_id && v.chain_id == chain_id)
            .cloned()
            .collect();
        versions.sort_by_key(|v| v.version);
        Ok(versions)
    }

    async fn usage_bytes(&self, school_id: &str, owner_id: &str) -> NetResult<u64> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .files
            .values()
            .filter(|f| f.school_id == school_id && f.owner_id == owner_id)
            .map(|f| f.size_bytes)
            .sum())
    }

    async fn quota_usage(
        &self,
        school_id: &str,
        owner_id: &str,
        now: DateTime<Utc>,
    ) -> NetResult<QuotaUsage> {
        let state = self.state.lock().expect("mutex poisoned");
        let files: Vec<&FileRecord> = state
            .files
            .values()
            .filter(|f| f.school_id == school_id && f.owner_id == owner_id)
            .collect();
        let pending: Vec<&UploadRecord> = state
            .uploads
            .values()
            .filter(|u| {
                u.school_id == school_id
                    && u.owner_id == owner_id
                    && matches!(u.status, UploadStatus::Pending | UploadStatus::Uploading)
                    && u.expires_at > now
            })
            .collect();
        Ok(QuotaUsage {
            used_bytes: files.iter().map(|f| f.size_bytes).sum(),
            file_count: files.len() as u64,
            reserved_bytes: pending.iter().map(|u| u.size_bytes).sum(),
            pending_upload_count: pending.len() as u64,
        })
    }

    async fn get_node(&self, school_id: &str, node_id: &str) -> NetResult<Option<NodeRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .get(node_id)
            .filter(|n| n.school_id == school_id)
            .cloned())
    }

    async fn find_node_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<NodeRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .find(|n| n.school_id == school_id && n.file_id.as_deref() == Some(file_id))
            .cloned())
    }

    async fn find_node_by_name(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        name: &str,
    ) -> NetResult<Option<NodeRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .find(|n| {
                n.school_id == school_id
                    && n.parent_id.as_deref() == parent_id
                    && n.name == name
                    && n.deleted_at.is_none()
            })
            .cloned())
    }

    async fn list_nodes(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        owner_id: Option<&str>,
        include_deleted: bool,
        limit: i64,
        offset: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        let mut nodes: Vec<NodeRecord> = self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .filter(|n| {
                n.school_id == school_id
                    && n.parent_id.as_deref() == parent_id
                    && owner_id.is_none_or(|id| n.owner_id == id)
                    && (include_deleted || n.deleted_at.is_none())
            })
            .cloned()
            .collect();
        nodes.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        Ok(nodes
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .collect())
    }

    async fn insert_node(&self, node: &NodeRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .insert(node.id.clone(), node.clone());
        Ok(())
    }

    async fn update_node(&self, node: &NodeRecord) -> NetResult<()> {
        self.insert_node(node).await
    }

    async fn list_child_nodes(
        &self,
        school_id: &str,
        parent_id: &str,
    ) -> NetResult<Vec<NodeRecord>> {
        let mut nodes: Vec<NodeRecord> = self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .filter(|n| n.school_id == school_id && n.parent_id.as_deref() == Some(parent_id))
            .cloned()
            .collect();
        nodes.sort_by_key(|a| (a.created_at, a.id.clone()));
        Ok(nodes)
    }

    async fn delete_node_row(&self, school_id: &str, node_id: &str) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        match state.nodes.get(node_id) {
            Some(node) if node.school_id == school_id => {
                state.nodes.remove(node_id);
                Ok(())
            }
            _ => Err(NetError::NotFound),
        }
    }

    async fn delete_file(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        match state.files.get(file_id) {
            Some(file) if file.school_id == school_id => {
                state.files.remove(file_id);
                state.versions.retain(|_, v| v.file_id != file_id);
                state.encryptions.remove(file_id);
                Ok(())
            }
            _ => Err(NetError::NotFound),
        }
    }

    async fn list_trash_expired(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        let mut nodes: Vec<NodeRecord> = self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .filter(|n| n.deleted_at.is_some_and(|at| at <= cutoff))
            .cloned()
            .collect();
        nodes.sort_by_key(|a| (a.deleted_at, a.id.clone()));
        nodes.truncate(limit.max(0) as usize);
        Ok(nodes)
    }

    async fn search_nodes(
        &self,
        school_id: &str,
        owner_id: Option<&str>,
        query: &str,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        // 行为对齐 PG 的 ILIKE：大小写不敏感的子串匹配。
        let needle = query.to_lowercase();
        let mut nodes: Vec<NodeRecord> = self
            .state
            .lock()
            .expect("mutex poisoned")
            .nodes
            .values()
            .filter(|n| {
                n.school_id == school_id
                    && n.deleted_at.is_none()
                    && owner_id.is_none_or(|id| n.owner_id == id)
                    && n.name.to_lowercase().contains(&needle)
            })
            .cloned()
            .collect();
        nodes.sort_by_key(|a| (a.updated_at, a.id.clone()));
        nodes.truncate(limit.max(0) as usize);
        Ok(nodes)
    }

    async fn insert_upload(&self, upload: &UploadRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .uploads
            .insert(upload.id.clone(), upload.clone());
        Ok(())
    }

    async fn get_upload(&self, upload_id: &str) -> NetResult<Option<UploadRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .uploads
            .get(upload_id)
            .cloned())
    }

    async fn update_upload(&self, upload: &UploadRecord) -> NetResult<()> {
        self.insert_upload(upload).await
    }

    async fn insert_parts(&self, parts: &[PartRecord]) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        for part in parts {
            state
                .parts
                .entry(part.upload_id.clone())
                .or_default()
                .push(part.clone());
        }
        Ok(())
    }

    async fn list_parts(&self, upload_id: &str) -> NetResult<Vec<PartRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .parts
            .get(upload_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn idempotency_get(&self, device_id: &str, change_id: &str) -> NetResult<Option<String>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .idempotency
            .get(&(device_id.to_owned(), change_id.to_owned()))
            .cloned())
    }

    async fn idempotency_put(
        &self,
        device_id: &str,
        change_id: &str,
        result: &str,
    ) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .idempotency
            .insert(
                (device_id.to_owned(), change_id.to_owned()),
                result.to_owned(),
            );
        Ok(())
    }

    async fn insert_share(&self, share: &ShareRecord) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .shares
            .insert(share.capability_jti.clone(), share.clone());
        Ok(())
    }

    async fn get_share(&self, jti: &str) -> NetResult<Option<ShareRecord>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .shares
            .get(jti)
            .cloned())
    }

    async fn revoke_share(&self, jti: &str, at: DateTime<Utc>) -> NetResult<()> {
        let mut state = self.state.lock().expect("mutex poisoned");
        let share = state.shares.get_mut(jti).ok_or(NetError::NotFound)?;
        share.revoked_at = Some(at);
        Ok(())
    }

    async fn insert_audit(&self, entry: &AuditEntry) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .audits
            .push(entry.clone());
        Ok(())
    }

    async fn insert_event(&self, envelope: &EventEnvelope) -> NetResult<()> {
        self.state
            .lock()
            .expect("mutex poisoned")
            .events
            .push(envelope.clone());
        Ok(())
    }

    async fn list_events(
        &self,
        school_id: &str,
        actor_id: &str,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> NetResult<Vec<EventEnvelope>> {
        Ok(self
            .state
            .lock()
            .expect("mutex poisoned")
            .events
            .iter()
            .filter(|e| {
                e.actor.id == actor_id
                    && e.payload.school_id() == school_id
                    && since.is_none_or(|t| e.occurred_at > t)
            })
            .rev()
            .take(limit as usize)
            .cloned()
            .collect())
    }
}

/// 测试用固定窗口限流器，口径与 Redis 实现一致。
#[derive(Default)]
pub struct MemoryRateLimiter {
    counts: Mutex<HashMap<String, u64>>,
}

impl MemoryRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl RateLimiter for MemoryRateLimiter {
    async fn consume(
        &self,
        key: &RateLimitKey,
        limit: u64,
        window_secs: i64,
    ) -> NetResult<RateDecision> {
        let redis_key = key.redis_key(window_secs, Utc::now().timestamp());
        let count = {
            let mut counts = self.counts.lock().expect("mutex poisoned");
            let entry = counts.entry(redis_key).or_insert(0);
            *entry += 1;
            *entry
        };
        Ok(RateDecision {
            allowed: count <= limit,
            remaining: limit.saturating_sub(count),
            retry_after_secs: if count > limit { window_secs } else { 0 },
        })
    }
}

#[derive(Default)]
struct ObjectState {
    size_bytes: u64,
    content_hash: String,
    s3_upload_id: String,
    completed: bool,
    version_id: Option<String>,
}

#[derive(Default)]
pub struct MemoryObjectStore {
    objects: Mutex<HashMap<String, ObjectState>>,
}

impl MemoryObjectStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 测试用：断言对象是否仍存在（永久删除后应消失）。
    pub fn object_exists(&self, object_key: &str) -> bool {
        self.objects
            .lock()
            .expect("mutex poisoned")
            .contains_key(object_key)
    }

    /// 测试用：模拟 L3+ 客户端加密后密文比明文多出 16 字节 GCM tag。
    pub fn override_object_size(&self, object_key: &str, size_bytes: u64) {
        if let Some(obj) = self
            .objects
            .lock()
            .expect("mutex poisoned")
            .get_mut(object_key)
        {
            obj.size_bytes = size_bytes;
        }
    }

    pub fn override_object_hash(&self, object_key: &str, hash: &str) {
        if let Some(obj) = self
            .objects
            .lock()
            .expect("mutex poisoned")
            .get_mut(object_key)
        {
            obj.content_hash = hash.to_owned();
        }
    }
}

#[async_trait]
impl ObjectStore for MemoryObjectStore {
    async fn initiate_upload(
        &self,
        object_key: &str,
        content_hash: &str,
        size_bytes: u64,
    ) -> NetResult<String> {
        let upload_id = format!("s3-{}", Uuid::new_v4());
        self.objects.lock().expect("mutex poisoned").insert(
            object_key.to_owned(),
            ObjectState {
                size_bytes,
                content_hash: content_hash.to_owned(),
                s3_upload_id: upload_id.clone(),
                ..ObjectState::default()
            },
        );
        Ok(upload_id)
    }

    async fn presign_upload_part(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        part_number: u32,
        content_hash: &str,
        ttl_secs: i64,
    ) -> NetResult<PresignedPart> {
        let objects = self.objects.lock().expect("mutex poisoned");
        let state = objects.get(object_key).ok_or(NetError::NotFound)?;
        if state.s3_upload_id != s3_upload_id {
            return Err(NetError::Storage);
        }
        Ok(PresignedPart {
            part_number,
            url: format!(
                "https://silo.invalid/{object_key}?partNumber={part_number}&expires={ttl_secs}"
            ),
            headers: vec![HeaderPair {
                name: "x-amz-meta-content-sha256".to_owned(),
                value: content_hash.to_owned(),
            }],
        })
    }

    async fn presign_download(
        &self,
        object_key: &str,
        ttl_secs: i64,
    ) -> NetResult<(String, DateTime<Utc>)> {
        let exists = self
            .objects
            .lock()
            .expect("mutex poisoned")
            .contains_key(object_key);
        if !exists {
            return Err(NetError::NotFound);
        }
        Ok((
            format!("https://silo.invalid/{object_key}?download=1"),
            Utc::now() + Duration::seconds(ttl_secs),
        ))
    }

    async fn complete_multipart(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        parts: &[PartEtag],
    ) -> NetResult<Option<String>> {
        let mut objects = self.objects.lock().expect("mutex poisoned");
        let state = objects.get_mut(object_key).ok_or(NetError::NotFound)?;
        if state.s3_upload_id != s3_upload_id || parts.is_empty() {
            return Err(NetError::Storage);
        }
        state.completed = true;
        state.version_id = Some(format!("v-{}", parts.len()));
        Ok(state.version_id.clone())
    }

    async fn abort_upload(&self, object_key: &str, s3_upload_id: &str) -> NetResult<()> {
        let mut objects = self.objects.lock().expect("mutex poisoned");
        if objects
            .get(object_key)
            .is_some_and(|o| o.s3_upload_id == s3_upload_id)
        {
            objects.remove(object_key);
        }
        Ok(())
    }

    async fn head_object(&self, object_key: &str) -> NetResult<ObjectHead> {
        let objects = self.objects.lock().expect("mutex poisoned");
        let state = objects.get(object_key).ok_or(NetError::NotFound)?;
        Ok(ObjectHead {
            size_bytes: state.size_bytes,
            content_hash: Some(state.content_hash.clone()),
            version_id: state.version_id.clone(),
        })
    }

    async fn delete_object(&self, object_key: &str) -> NetResult<()> {
        // 与 S3 DELETE 对齐：对象不存在也算成功，天然幂等可重试。
        self.objects
            .lock()
            .expect("mutex poisoned")
            .remove(object_key);
        Ok(())
    }
}

#[derive(Default)]
pub struct MemoryCapabilities {
    issued: Mutex<HashMap<String, CapabilityClaims>>,
    revoked: Mutex<HashSet<String>>,
}

impl MemoryCapabilities {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl CapabilityPort for MemoryCapabilities {
    async fn issue_share(
        &self,
        actor: &Actor,
        file_id: &str,
        permission: Capability,
        ttl_secs: i64,
        _caller_token: &str,
    ) -> NetResult<(String, CapabilityClaims)> {
        let claims = CapabilityClaims {
            aud: "drive".to_owned(),
            sub: actor.id.clone(),
            jti: Uuid::new_v4().to_string(),
            exp: Utc::now() + Duration::seconds(ttl_secs),
            scope: actor.scope.clone(),
            permission,
            resource: Some(file_id.to_owned()),
        };
        self.issued
            .lock()
            .expect("mutex poisoned")
            .insert(claims.jti.clone(), claims.clone());
        Ok((format!("cap-{}", claims.jti), claims))
    }

    async fn verify_share(&self, token: &str, file_id: &str) -> NetResult<CapabilityClaims> {
        let jti = token
            .strip_prefix("cap-")
            .ok_or(NetError::CapabilityExpired)?;
        let claims = self
            .issued
            .lock()
            .expect("mutex poisoned")
            .get(jti)
            .cloned()
            .ok_or(NetError::CapabilityExpired)?;
        if self.revoked.lock().expect("mutex poisoned").contains(jti) {
            return Err(NetError::CapabilityExpired);
        }
        claims
            .validate_at(Utc::now(), "drive", Some(file_id))
            .map_err(NetError::from)?;
        Ok(claims)
    }

    async fn revoke_share(&self, jti: &str, _caller_token: &str) -> NetResult<()> {
        self.revoked
            .lock()
            .expect("mutex poisoned")
            .insert(jti.to_owned());
        Ok(())
    }
}
