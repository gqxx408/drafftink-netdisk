//! # netdisk-core
//!
//! 业务编排唯一真源：上传意图、秒传、预签名分片、完成/取消、下载 URL、
//! 文件树、分享卡券、审计与事件。不依赖 FFI / axum / 具体数据库与对象存储。

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, Utc};
use drafftink_contracts::{Actor, ActorRole, EventEnvelope, EventPayload, FileRef, SCHEMA_VERSION};
use netdisk_domain::{
    assert_dual_review, assert_school_scope, audit_detail_hash, can_download, can_mutate_node,
    can_share, can_upload, can_upload_sensitivity, ensure_quota, is_content_hash, is_valid_mime,
    is_valid_node_name, object_key, part_plan, version_label, visible_owner,
};
use netdisk_ports::{
    error::{NetError, NetResult},
    quota_bytes, AuditEntry, CapabilityPort, CreateUploadRequest, DownloadLink, DriveRepo,
    EncryptionPort, EncryptionRecord, EncryptionStored, EventPage, FileRecord, FileVersionRecord,
    FileVersionView, IdempotencyKey, IdempotencyStore, NodeAction, NodeKind, NodeMutation,
    NodeRecord, NodeView, ObjectStore, PartEtag, PartRecord, PresignedPart, PurgeReport, QuotaView,
    ShareRecord, ShareRequest, ShareView, UploadIntent, UploadRecord, UploadStatus,
};
use uuid::Uuid;

/// 上传意图 TTL（未完成上传的清理窗口）、预签名 TTL 与分享 TTL。
#[derive(Clone, Copy, Debug)]
pub struct TtlConfig {
    pub upload_secs: i64,
    pub presign_secs: i64,
    pub download_secs: i64,
    pub share_secs: i64,
    /// 幂等记录保留窗口；离线重放在此窗口内有效。
    pub idempotency_secs: i64,
    /// 回收站保留窗口；超过后由 `purge_expired_trash` 彻底清理。
    pub trash_retention_secs: i64,
}

impl Default for TtlConfig {
    fn default() -> Self {
        Self {
            upload_secs: 24 * 3600,
            presign_secs: 10 * 60,
            download_secs: 10 * 60,
            share_secs: 3600,
            idempotency_secs: 7 * 24 * 3600,
            trash_retention_secs: 30 * 24 * 3600,
        }
    }
}

pub struct DriveService<R, O, C> {
    repo: Arc<R>,
    objects: Arc<O>,
    capabilities: Arc<C>,
    idempotency: Arc<dyn IdempotencyStore>,
    encryption: Option<Arc<dyn EncryptionPort>>,
    ttl: TtlConfig,
}

impl<R, O, C> DriveService<R, O, C>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    pub fn new(repo: Arc<R>, objects: Arc<O>, capabilities: Arc<C>) -> Self {
        Self {
            idempotency: Arc::new(RepoIdempotency::new(repo.clone())),
            encryption: None,
            repo,
            objects,
            capabilities,
            ttl: TtlConfig::default(),
        }
    }

    pub fn with_ttl(mut self, ttl: TtlConfig) -> Self {
        self.ttl = ttl;
        self
    }

    /// 注入分层幂等（Redis 快路径 + PG 持久层）；未注入时只用仓储持久层。
    pub fn with_idempotency(mut self, idempotency: Arc<dyn IdempotencyStore>) -> Self {
        self.idempotency = idempotency;
        self
    }

    /// 注入 L3+ 独立密钥环；未注入时 L3+ 上传会被拒绝。
    pub fn with_encryption(mut self, encryption: Arc<dyn EncryptionPort>) -> Self {
        self.encryption = Some(encryption);
        self
    }

    // ---------- 内部helper ----------

    async fn audit(
        &self,
        actor: &Actor,
        action: &str,
        resource_id: &str,
        outcome: &str,
    ) -> NetResult<()> {
        self.audit_as(&actor.id, action, resource_id, outcome).await
    }

    /// 系统级审计入口（回收站过期清理等无用户主体的动作）。
    async fn audit_as(
        &self,
        actor_id: &str,
        action: &str,
        resource_id: &str,
        outcome: &str,
    ) -> NetResult<()> {
        let entry = AuditEntry {
            id: Uuid::new_v4().to_string(),
            actor_id: actor_id.to_owned(),
            action: action.to_owned(),
            resource_id: resource_id.to_owned(),
            outcome: outcome.to_owned(),
            detail_hash: audit_detail_hash(actor_id, action, resource_id, outcome),
            created_at: Utc::now(),
        };
        self.repo.insert_audit(&entry).await
    }

    async fn publish(&self, actor: &Actor, payload: EventPayload) -> NetResult<()> {
        let envelope = EventEnvelope {
            event_id: Uuid::new_v4().to_string(),
            schema_version: SCHEMA_VERSION,
            occurred_at: Utc::now(),
            actor: actor.clone(),
            payload,
            causes: vec![],
        };
        envelope.validate()?;
        self.repo.insert_event(&envelope).await
    }

    fn file_ref(file: &FileRecord, jti: Option<String>) -> FileRef {
        FileRef {
            file_id: file.id.clone(),
            object_key: file.object_key.clone(),
            content_hash: file.content_hash.clone(),
            size_bytes: file.size_bytes,
            mime: file.mime.clone(),
            version_id: file.version_id.clone(),
            capability_jti: jti,
        }
    }

    async fn ensure_parent(&self, school_id: &str, parent_id: Option<&str>) -> NetResult<()> {
        let Some(parent_id) = parent_id else {
            return Ok(());
        };
        let node = self
            .repo
            .get_node(school_id, parent_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if node.deleted_at.is_some() || node.kind != NodeKind::Dir {
            return Err(NetError::InvalidArgument);
        }
        Ok(())
    }

    async fn assert_name_free(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        name: &str,
        except_id: Option<&str>,
    ) -> NetResult<()> {
        if let Some(existing) = self
            .repo
            .find_node_by_name(school_id, parent_id, name)
            .await?
        {
            if existing.deleted_at.is_none() && existing.id != except_id.unwrap_or_default() {
                return Err(NetError::NameConflict);
            }
        }
        Ok(())
    }

    fn to_node_view(node: &NodeRecord, file: Option<FileRecord>) -> NodeView {
        NodeView {
            id: node.id.clone(),
            parent_id: node.parent_id.clone(),
            kind: node.kind,
            name: node.name.clone(),
            owner_id: node.owner_id.clone(),
            sensitivity: file.as_ref().map(|f| f.sensitivity).unwrap_or_default(),
            file: file.map(|f| Self::file_ref(&f, None)),
            deleted_at: node.deleted_at,
            created_at: node.created_at,
            updated_at: node.updated_at,
        }
    }

    // ---------- 配额 ----------

    /// 当前主体的真实配额快照。只读取本学校、本主体的占用与在途预留。
    pub async fn quota(&self, actor: &Actor) -> NetResult<QuotaView> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let usage = self
            .repo
            .quota_usage(&actor.scope.school_id, &actor.id, Utc::now())
            .await?;
        let total = quota_bytes(actor.role);
        Ok(QuotaView {
            school_id: actor.scope.school_id.clone(),
            owner_id: actor.id.clone(),
            role: actor.role,
            quota_bytes: total,
            used_bytes: usage.used_bytes,
            reserved_bytes: usage.reserved_bytes,
            available_bytes: total.saturating_sub(usage.committed_bytes()),
            file_count: usage.file_count,
            pending_upload_count: usage.pending_upload_count,
        })
    }

    // ---------- 上传 ----------

    /// 申请上传意图。内容哈希已存在时秒传；`device_id + change_id` 重放返回同一意图。
    pub async fn create_upload(
        &self,
        actor: &Actor,
        req: CreateUploadRequest,
    ) -> NetResult<UploadIntent> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        if !can_upload(actor) || !can_upload_sensitivity(actor.role, req.sensitivity) {
            return Err(NetError::Forbidden);
        }
        if !is_valid_node_name(&req.name) || !is_valid_mime(&req.mime) {
            return Err(NetError::InvalidArgument);
        }
        if !is_content_hash(&req.content_hash) {
            return Err(NetError::InvalidArgument);
        }
        if req.device_id.is_empty() || req.change_id.is_empty() {
            return Err(NetError::InvalidArgument);
        }
        self.ensure_parent(&actor.scope.school_id, req.parent_id.as_deref())
            .await?;
        if let Some(base_id) = req.version_of.as_deref() {
            // 续写版本必须指向本校已有文件，且调用方能修改该节点。
            let _base = self
                .repo
                .get_file(&actor.scope.school_id, base_id)
                .await?
                .ok_or(NetError::NotFound)?;
            let node = self
                .repo
                .find_node_by_file(&actor.scope.school_id, base_id)
                .await?
                .ok_or(NetError::NotFound)?;
            if !can_mutate_node(actor, &node.owner_id) {
                return Err(NetError::Forbidden);
            }
        }

        // 幂等键绑定设备、主体与变更号；Redis 故障由分层适配器回退到 PG。
        let idem_key = IdempotencyKey::new(&req.device_id, &actor.id, &req.change_id);
        if let Some(cached) = self.idempotency.get(&idem_key).await? {
            let mut intent: UploadIntent =
                serde_json::from_str(&cached).map_err(|_| NetError::Internal)?;
            intent.duplicate = true;
            return Ok(intent);
        }

        let key = object_key(&actor.scope.school_id, &actor.id, &req.content_hash)?;
        // L3+ 采用整文件单块 AES-256-GCM 加密：客户端一次加密后作为单个 part 上传，
        // 下载时一次解密。这样服务端 size 口径恒为明文 + 16 字节 GCM tag，
        // 同时避免多分片复用同一 GCM nonce 的安全风险。单 part 上限 5 GiB。
        const L3_MAX_PLAINTEXT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
        let (part_size, part_count, part_specs) = if req.sensitivity.requires_encryption() {
            if req.size_bytes > L3_MAX_PLAINTEXT_BYTES {
                return Err(NetError::InvalidArgument);
            }
            (req.size_bytes.max(1), 1, vec![(1, req.size_bytes)])
        } else {
            part_plan(req.size_bytes)
        };

        // 秒传只在敏感级完全一致时成立：不能把明文对象当成 L3+ 复用，也不能把密文给 L1。
        let instant = self
            .repo
            .find_file_by_hash(&actor.scope.school_id, &req.content_hash)
            .await?
            .filter(|f| f.sensitivity == req.sensitivity);
        if let Some(ref existing) = instant {
            if existing.size_bytes != req.size_bytes {
                return Err(NetError::ContentHashMismatch);
            }
        }
        // 已占用 + 在途未过期预留是同一口径；秒传复用已有对象不新增字节。
        let usage = self
            .repo
            .quota_usage(&actor.scope.school_id, &actor.id, Utc::now())
            .await?;
        ensure_quota(
            actor.role,
            usage.committed_bytes(),
            if instant.is_some() { 0 } else { req.size_bytes },
        )?;

        if let Some(existing) = instant {
            let now = Utc::now();
            if let Some(base_id) = req.version_of.as_deref() {
                // 秒传也要形成版本链：不重复存对象，只新增版本记录并切换节点。
                let base = self
                    .repo
                    .get_version_by_file(&actor.scope.school_id, base_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                let next = self
                    .repo
                    .list_versions(&actor.scope.school_id, &base.chain_id)
                    .await?
                    .iter()
                    .map(|v| v.version)
                    .max()
                    .unwrap_or(base.version)
                    + 1;
                self.repo
                    .insert_version(&FileVersionRecord {
                        id: Uuid::new_v4().to_string(),
                        chain_id: base.chain_id.clone(),
                        version: next,
                        file_id: existing.id.clone(),
                        school_id: existing.school_id.clone(),
                        sensitivity: existing.sensitivity,
                        content_hash: existing.content_hash.clone(),
                        object_key: existing.object_key.clone(),
                        size_bytes: existing.size_bytes,
                        mime: existing.mime.clone(),
                        s3_version_id: None,
                        created_by: actor.id.clone(),
                        created_at: now,
                    })
                    .await?;
                if let Some(mut node) = self
                    .repo
                    .find_node_by_file(&actor.scope.school_id, base_id)
                    .await?
                {
                    self.repo
                        .decrement_ref_count(&actor.scope.school_id, base_id)
                        .await?;
                    node.file_id = Some(existing.id.clone());
                    node.updated_at = now;
                    self.repo.update_node(&node).await?;
                }
                self.publish(
                    actor,
                    EventPayload::FileVersionCreated {
                        school_id: existing.school_id.clone(),
                        file_id: base.chain_id,
                        version_id: version_label(next),
                    },
                )
                .await?;
                self.audit(actor, "version.create", &existing.id, "instant")
                    .await?;
            } else {
                self.assert_name_free(
                    &actor.scope.school_id,
                    req.parent_id.as_deref(),
                    &req.name,
                    None,
                )
                .await?;
                let node = NodeRecord {
                    id: Uuid::new_v4().to_string(),
                    school_id: actor.scope.school_id.clone(),
                    parent_id: req.parent_id.clone(),
                    kind: NodeKind::File,
                    name: req.name.clone(),
                    owner_id: actor.id.clone(),
                    file_id: Some(existing.id.clone()),
                    deleted_at: None,
                    created_by: actor.id.clone(),
                    created_at: now,
                    updated_at: now,
                };
                self.repo.insert_node(&node).await?;
            }
            self.repo
                .bump_ref_count(&actor.scope.school_id, &existing.id)
                .await?;
            // 秒传必须复用原对象的 DEK，不能重新生成一把打不开旧密文的密钥。
            let grant = if req.sensitivity.requires_encryption() {
                let record = self
                    .repo
                    .get_encryption(&actor.scope.school_id, &existing.id)
                    .await?
                    .ok_or(NetError::Internal)?;
                let encryption = self.encryption.as_ref().ok_or(NetError::Internal)?;
                Some(encryption.open_grant(
                    &record.wrapped,
                    &record.school_id,
                    &existing.owner_id,
                    &req.content_hash,
                    &record.nonce_b64,
                )?)
            } else {
                None
            };
            let intent = UploadIntent {
                upload_id: String::new(),
                object_key: key,
                part_size,
                part_count,
                instant_file: Some(Self::file_ref(&existing, None)),
                duplicate: false,
                encryption: grant,
            };
            if let Some(winner) = self.cache_intent(&idem_key, &intent).await? {
                let mut winner = winner;
                winner.duplicate = true;
                return Ok(winner);
            }
            self.publish(
                actor,
                EventPayload::FileUploaded {
                    school_id: actor.scope.school_id.clone(),
                    file_id: existing.id.clone(),
                    content_hash: existing.content_hash.clone(),
                },
            )
            .await?;
            self.audit(actor, "upload", &existing.id, "instant").await?;
            return Ok(intent);
        }

        // L3+ 的 DEK 由独立密钥环生成；明文只在本次授权响应里出现。
        let (grant, wrapped_json) = if req.sensitivity.requires_encryption() {
            let encryption = self.encryption.as_ref().ok_or(NetError::Internal)?;
            let (grant, wrapped) = encryption.issue_grant(
                &actor.scope.school_id,
                &actor.id,
                &req.content_hash,
                req.sensitivity,
            )?;
            let stored = EncryptionStored {
                algorithm: grant.algorithm.clone(),
                key_id: grant.key_id.clone(),
                nonce_b64: grant.nonce_b64.clone(),
                wrapped,
            };
            (
                Some(grant),
                Some(serde_json::to_string(&stored).map_err(|_| NetError::Internal)?),
            )
        } else {
            (None, None)
        };

        let s3_upload_id = self
            .objects
            .initiate_upload(&key, &req.content_hash, req.size_bytes)
            .await?;
        let now = Utc::now();
        let upload = UploadRecord {
            id: Uuid::new_v4().to_string(),
            school_id: actor.scope.school_id.clone(),
            owner_id: actor.id.clone(),
            parent_id: req.parent_id.clone(),
            name: req.name.clone(),
            content_hash: req.content_hash.clone(),
            object_key: key.clone(),
            size_bytes: req.size_bytes,
            mime: req.mime.clone(),
            s3_upload_id: Some(s3_upload_id),
            device_id: req.device_id.clone(),
            change_id: req.change_id.clone(),
            version_of: req.version_of.clone(),
            sensitivity: req.sensitivity,
            encryption_json: wrapped_json,
            status: UploadStatus::Pending,
            created_at: now,
            expires_at: now + Duration::seconds(self.ttl.upload_secs),
        };
        self.repo.insert_upload(&upload).await?;
        let parts: Vec<PartRecord> = part_specs
            .into_iter()
            .map(|(part_number, size_bytes)| PartRecord {
                upload_id: upload.id.clone(),
                part_number,
                size_bytes,
                etag: None,
            })
            .collect();
        self.repo.insert_parts(&parts).await?;

        let intent = UploadIntent {
            upload_id: upload.id.clone(),
            object_key: key,
            part_size,
            part_count,
            instant_file: None,
            duplicate: false,
            encryption: grant,
        };
        if let Some(winner) = self.cache_intent(&idem_key, &intent).await? {
            let mut winner = winner;
            winner.duplicate = true;
            return Ok(winner);
        }
        Ok(intent)
    }

    /// 原子写入幂等结果。并发重放时返回胜出者的意图，避免同一 change_id 建两份任务。
    async fn cache_intent(
        &self,
        key: &IdempotencyKey,
        intent: &UploadIntent,
    ) -> NetResult<Option<UploadIntent>> {
        let json = serde_json::to_string(intent).map_err(|_| NetError::Internal)?;
        if self
            .idempotency
            .set_nx(key, &json, self.ttl.idempotency_secs)
            .await?
        {
            return Ok(None);
        }
        let winner = self.idempotency.get(key).await?.ok_or(NetError::Internal)?;
        Ok(Some(
            serde_json::from_str(&winner).map_err(|_| NetError::Internal)?,
        ))
    }

    /// 获取分片预签名 URL。字节永不经过 axum，客户端直连 Silo。
    pub async fn presign_parts(
        &self,
        actor: &Actor,
        upload_id: &str,
    ) -> NetResult<Vec<PresignedPart>> {
        let mut upload = self.load_owned_upload(actor, upload_id).await?;
        if matches!(
            upload.status,
            UploadStatus::Completed | UploadStatus::Cancelled | UploadStatus::Expired
        ) {
            return Err(NetError::UploadConflict);
        }
        if upload.expires_at <= Utc::now() {
            upload.status = UploadStatus::Expired;
            self.repo.update_upload(&upload).await?;
            return Err(NetError::UploadConflict);
        }
        let s3_upload_id = upload.s3_upload_id.clone().ok_or(NetError::Internal)?;
        let mut result = Vec::new();
        for part in self.repo.list_parts(upload_id).await? {
            let signed = self
                .objects
                .presign_upload_part(
                    &upload.object_key,
                    &s3_upload_id,
                    part.part_number,
                    &upload.content_hash,
                    self.ttl.presign_secs,
                )
                .await?;
            result.push(signed);
        }
        if upload.status == UploadStatus::Pending {
            upload.status = UploadStatus::Uploading;
            self.repo.update_upload(&upload).await?;
        }
        Ok(result)
    }

    async fn load_owned_upload(&self, actor: &Actor, upload_id: &str) -> NetResult<UploadRecord> {
        let upload = self
            .repo
            .get_upload(upload_id)
            .await?
            .ok_or(NetError::NotFound)?;
        // 用上传记录里的学校做数据域判定，不能用调用方 token 里的学校。
        assert_school_scope(actor, &upload.school_id)?;
        if upload.owner_id != actor.id {
            return Err(NetError::Forbidden);
        }
        Ok(upload)
    }

    /// 完成上传：校验分片集合、对象大小与内容哈希后提交元数据。
    pub async fn complete_upload(
        &self,
        actor: &Actor,
        upload_id: &str,
        parts: &[PartEtag],
    ) -> NetResult<FileRef> {
        let mut upload = self
            .repo
            .get_upload(upload_id)
            .await?
            .ok_or(NetError::NotFound)?;
        assert_school_scope(actor, &upload.school_id)?;
        if upload.owner_id != actor.id {
            return Err(NetError::Forbidden);
        }
        if !matches!(
            upload.status,
            UploadStatus::Uploading | UploadStatus::Pending
        ) {
            return Err(NetError::UploadConflict);
        }
        if upload.version_of.is_none() {
            self.assert_name_free(
                &upload.school_id,
                upload.parent_id.as_deref(),
                &upload.name,
                None,
            )
            .await?;
        }

        let expected = self.repo.list_parts(upload_id).await?;
        if parts.len() != expected.len() {
            return Err(NetError::InvalidArgument);
        }
        for part in &expected {
            if !parts
                .iter()
                .any(|p| p.part_number == part.part_number && !p.etag.is_empty())
            {
                return Err(NetError::InvalidArgument);
            }
        }

        // 真实 S3/Silo 只有在 CompleteMultipartUpload 之后才有对象可 HEAD；
        // 内存适配器的分片 PUT 直接落对象，掩盖了这一顺序依赖。先合并再校验，
        // 校验失败则删除刚合并的对象，避免脏字节滞留 Silo。
        let s3_upload_id = upload.s3_upload_id.clone().ok_or(NetError::Internal)?;
        let version_id = self
            .objects
            .complete_multipart(&upload.object_key, &s3_upload_id, parts)
            .await?;
        let head = match self.objects.head_object(&upload.object_key).await {
            Ok(head) => head,
            Err(err) => {
                let _ = self.objects.delete_object(&upload.object_key).await;
                return Err(err);
            }
        };
        // L3+ 密文为明文 + 16 字节 GCM tag；L1/L2 密文与明文等长。
        let expected_object_bytes = upload.size_bytes
            + if upload.sensitivity.requires_encryption() {
                16
            } else {
                0
            };
        if head.size_bytes != expected_object_bytes
            || head
                .content_hash
                .as_deref()
                .is_some_and(|actual| actual != upload.content_hash)
        {
            let _ = self.objects.delete_object(&upload.object_key).await;
            return Err(NetError::ContentHashMismatch);
        }

        let now = Utc::now();
        // 应用级版本链：chain_id 稳定，Silo 的 x-amz-version-id 只是可选元数据。
        let (mut chain_id, version_number) = match upload.version_of.as_deref() {
            Some(base_id) => {
                let base = self
                    .repo
                    .get_version_by_file(&upload.school_id, base_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                let next = self
                    .repo
                    .list_versions(&upload.school_id, &base.chain_id)
                    .await?
                    .iter()
                    .map(|v| v.version)
                    .max()
                    .unwrap_or(base.version)
                    + 1;
                (base.chain_id, next)
            }
            None => (String::new(), 1),
        };
        let file_id = Uuid::new_v4().to_string();
        if chain_id.is_empty() {
            chain_id = file_id.clone();
        }
        let label = version_label(version_number);
        let file = FileRecord {
            id: file_id,
            school_id: upload.school_id.clone(),
            content_hash: upload.content_hash.clone(),
            object_key: upload.object_key.clone(),
            size_bytes: upload.size_bytes,
            mime: upload.mime.clone(),
            version_id: Some(label.clone()),
            sensitivity: upload.sensitivity,
            ref_count: 1,
            owner_id: upload.owner_id.clone(),
            created_by: upload.owner_id.clone(),
            created_at: now,
        };
        let version_row = FileVersionRecord {
            id: Uuid::new_v4().to_string(),
            chain_id: chain_id.clone(),
            version: version_number,
            file_id: file.id.clone(),
            school_id: file.school_id.clone(),
            sensitivity: file.sensitivity,
            content_hash: file.content_hash.clone(),
            object_key: file.object_key.clone(),
            size_bytes: file.size_bytes,
            mime: file.mime.clone(),
            s3_version_id: version_id,
            created_by: actor.id.clone(),
            created_at: now,
        };

        // 真实 PG 有 drive_node.file_id → drive_file(id) 外键：必须先落文件与版本行，再写节点。
        // 内存适配器无外键约束，掩盖过这一顺序错误。
        self.repo.insert_file(&file).await?;
        self.repo.insert_version(&version_row).await?;
        if let Some(base_id) = upload.version_of.as_deref() {
            if let Some(mut existing_node) = self
                .repo
                .find_node_by_file(&upload.school_id, base_id)
                .await?
            {
                self.repo
                    .decrement_ref_count(&upload.school_id, base_id)
                    .await?;
                existing_node.file_id = Some(file.id.clone());
                existing_node.updated_at = now;
                self.repo.update_node(&existing_node).await?;
            }
        } else {
            let node = NodeRecord {
                id: Uuid::new_v4().to_string(),
                school_id: upload.school_id.clone(),
                parent_id: upload.parent_id.clone(),
                kind: NodeKind::File,
                name: upload.name.clone(),
                owner_id: upload.owner_id.clone(),
                file_id: Some(file.id.clone()),
                deleted_at: None,
                created_by: actor.id.clone(),
                created_at: now,
                updated_at: now,
            };
            self.repo.insert_node(&node).await?;
        }
        if let Some(json) = upload.encryption_json.as_deref() {
            let stored: EncryptionStored =
                serde_json::from_str(json).map_err(|_| NetError::Internal)?;
            self.repo
                .insert_encryption(&EncryptionRecord {
                    file_id: file.id.clone(),
                    school_id: file.school_id.clone(),
                    sensitivity: file.sensitivity,
                    key_id: stored.key_id,
                    algorithm: stored.algorithm,
                    nonce_b64: stored.nonce_b64,
                    wrapped: stored.wrapped,
                })
                .await?;
        }
        upload.status = UploadStatus::Completed;
        self.repo.update_upload(&upload).await?;

        self.publish(
            actor,
            EventPayload::FileUploaded {
                school_id: file.school_id.clone(),
                file_id: chain_id.clone(),
                content_hash: file.content_hash.clone(),
            },
        )
        .await?;
        self.publish(
            actor,
            EventPayload::FileVersionCreated {
                school_id: file.school_id.clone(),
                file_id: chain_id,
                version_id: label,
            },
        )
        .await?;
        self.audit(actor, "upload", &file.id, "completed").await?;
        Ok(Self::file_ref(&file, None))
    }

    /// 取消未完成上传。重复取消幂等；已完成上传不可取消。
    pub async fn cancel_upload(&self, actor: &Actor, upload_id: &str) -> NetResult<()> {
        let mut upload = self
            .repo
            .get_upload(upload_id)
            .await?
            .ok_or(NetError::NotFound)?;
        assert_school_scope(actor, &upload.school_id)?;
        if upload.owner_id != actor.id {
            return Err(NetError::Forbidden);
        }
        match upload.status {
            UploadStatus::Completed => return Err(NetError::UploadConflict),
            UploadStatus::Cancelled => return Ok(()),
            UploadStatus::Expired => {}
            UploadStatus::Pending | UploadStatus::Uploading => {
                if let Some(s3_upload_id) = upload.s3_upload_id.clone() {
                    self.objects
                        .abort_upload(&upload.object_key, &s3_upload_id)
                        .await?;
                }
                upload.status = UploadStatus::Cancelled;
                self.repo.update_upload(&upload).await?;
            }
        }
        self.audit(actor, "upload", upload_id, "cancelled").await?;
        Ok(())
    }

    // ---------- 下载 ----------

    /// 普通下载入口；L3+ 需要走 `download_url_with_review` 提供复核人。
    pub async fn download_url(
        &self,
        actor: &Actor,
        file_id: &str,
        capability_token: Option<&str>,
        version: Option<i64>,
    ) -> NetResult<DownloadLink> {
        self.download_url_with_review(actor, file_id, capability_token, version, None)
            .await
    }

    /// 签发短时下载 URL。L3+ 必须有独立复核人的签名 token，且不得与下载人相同。
    pub async fn download_url_with_review(
        &self,
        actor: &Actor,
        file_id: &str,
        capability_token: Option<&str>,
        version: Option<i64>,
        reviewer: Option<&Actor>,
    ) -> NetResult<DownloadLink> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let school = &actor.scope.school_id;
        let (file, resource_id) = match version {
            Some(version) => {
                let anchor = self
                    .repo
                    .get_version_by_file(school, file_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                let target = self
                    .repo
                    .get_version(school, &anchor.chain_id, version)
                    .await?
                    .ok_or(NetError::NotFound)?;
                let file = self
                    .repo
                    .get_file(school, &target.file_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                (file, target.file_id)
            }
            None => (
                self.repo
                    .get_file(school, file_id)
                    .await?
                    .ok_or(NetError::NotFound)?,
                file_id.to_owned(),
            ),
        };
        assert_dual_review(actor, reviewer, file.sensitivity)?;
        let mut jti = None;
        if !can_download(actor, &file.owner_id) {
            let token = capability_token.ok_or(NetError::Forbidden)?;
            let claims = self.capabilities.verify_share(token, &resource_id).await?;
            if !claims.scope.allows_school(&file.school_id) {
                return Err(NetError::ScopeDenied);
            }
            let record = self
                .repo
                .get_share(&claims.jti)
                .await?
                .ok_or(NetError::CapabilityExpired)?;
            if record.revoked_at.is_some() || record.file_id != resource_id {
                return Err(NetError::CapabilityExpired);
            }
            jti = Some(claims.jti.clone());
        }
        let (url, expires_at) = self
            .objects
            .presign_download(&file.object_key, self.ttl.download_secs)
            .await?;
        let encryption = if file.sensitivity.requires_encryption() {
            let record = self
                .repo
                .get_encryption(school, &resource_id)
                .await?
                .ok_or(NetError::Internal)?;
            let port = self.encryption.as_ref().ok_or(NetError::Internal)?;
            Some(port.open_grant(
                &record.wrapped,
                &record.school_id,
                &file.owner_id,
                &file.content_hash,
                &record.nonce_b64,
            )?)
        } else {
            None
        };
        let action = match reviewer {
            Some(reviewer) => format!("download:reviewed_by:{}", reviewer.id),
            None => "download".to_owned(),
        };
        self.audit(actor, &action, &resource_id, "signed").await?;
        Ok(DownloadLink {
            url,
            expires_at,
            file: Self::file_ref(&file, jti),
            encryption,
            reviewer_id: reviewer.map(|r| r.id.clone()),
        })
    }

    /// 仅凭分享能力卡券签发短时下载 URL（无需 Bearer 身份 token）：供 IM 白板快照卡
    /// 等跨产品深链在接收端直接拉取不可变快照。
    ///
    /// 闸门沿用 `download_url_with_review`：验签 + 受众/资源绑定 + 撤销即时生效 +
    /// 学校数据域隔离；L3+ 需双人复核与封装解密，不接受仅凭卡券直下。
    pub async fn download_url_by_capability(
        &self,
        capability_token: &str,
        file_id: &str,
    ) -> NetResult<DownloadLink> {
        let claims = self
            .capabilities
            .verify_share(capability_token, file_id)
            .await?;
        let school = &claims.scope.school_id;
        let file = self
            .repo
            .get_file(school, file_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !claims.scope.allows_school(&file.school_id) {
            return Err(NetError::ScopeDenied);
        }
        let record = self
            .repo
            .get_share(&claims.jti)
            .await?
            .ok_or(NetError::CapabilityExpired)?;
        if record.revoked_at.is_some() || record.file_id != file_id {
            return Err(NetError::CapabilityExpired);
        }
        if file.sensitivity.requires_encryption() {
            return Err(NetError::Forbidden);
        }
        let (url, expires_at) = self
            .objects
            .presign_download(&file.object_key, self.ttl.download_secs)
            .await?;
        let actor = Actor {
            id: claims.sub.clone(),
            role: ActorRole::Student,
            scope: claims.scope.clone(),
        };
        self.audit(&actor, "download:capability", file_id, "signed")
            .await?;
        Ok(DownloadLink {
            url,
            expires_at,
            file: Self::file_ref(&file, Some(claims.jti)),
            encryption: None,
            reviewer_id: None,
        })
    }

    /// 跨产品引用解析（Bearer）：只返回 `FileRef`，不签发下载 URL、不读文件字节。
    ///
    /// 供错题本 / 组卷 / 行政 / IM 核验收到的引用是否仍有效、哈希与 MIME 是否一致；
    /// L3+ 禁止经普通跨产品链路传播，须走双人复核下载。
    pub async fn resolve_file_ref(&self, actor: &Actor, file_id: &str) -> NetResult<FileRef> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let file = self
            .repo
            .get_file(&actor.scope.school_id, file_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !can_download(actor, &file.owner_id) || file.sensitivity.requires_encryption() {
            return Err(NetError::Forbidden);
        }
        let reference = Self::file_ref(&file, None);
        if !reference.is_well_formed() {
            return Err(NetError::Internal);
        }
        self.audit(actor, "ref:resolve", file_id, "ok").await?;
        Ok(reference)
    }

    /// 跨产品引用解析（仅凭能力卡券）：与 `download_url_by_capability` 同一闸门，
    /// 但不签发下载 URL，供接收端免登录校验深链引用与卡券撤销状态。
    pub async fn resolve_file_ref_by_capability(
        &self,
        capability_token: &str,
        file_id: &str,
    ) -> NetResult<FileRef> {
        let claims = self
            .capabilities
            .verify_share(capability_token, file_id)
            .await?;
        let school = &claims.scope.school_id;
        let file = self
            .repo
            .get_file(school, file_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !claims.scope.allows_school(&file.school_id) {
            return Err(NetError::ScopeDenied);
        }
        let record = self
            .repo
            .get_share(&claims.jti)
            .await?
            .ok_or(NetError::CapabilityExpired)?;
        if record.revoked_at.is_some() || record.file_id != file_id {
            return Err(NetError::CapabilityExpired);
        }
        if file.sensitivity.requires_encryption() {
            return Err(NetError::Forbidden);
        }
        let actor = Actor {
            id: claims.sub.clone(),
            role: ActorRole::Student,
            scope: claims.scope.clone(),
        };
        let reference = Self::file_ref(&file, Some(claims.jti));
        if !reference.is_well_formed() {
            return Err(NetError::Internal);
        }
        self.audit(&actor, "ref:resolve:capability", file_id, "ok")
            .await?;
        Ok(reference)
    }

    // ---------- 文件树 ----------

    pub async fn list_nodes(
        &self,
        actor: &Actor,
        parent_id: Option<&str>,
        include_deleted: bool,
        limit: i64,
        offset: i64,
    ) -> NetResult<Vec<NodeView>> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let owner = visible_owner(actor).map(str::to_owned);
        let nodes = self
            .repo
            .list_nodes(
                &actor.scope.school_id,
                parent_id,
                owner.as_deref(),
                include_deleted,
                limit.clamp(1, 500),
                offset.max(0),
            )
            .await?;
        let mut result = Vec::with_capacity(nodes.len());
        for node in nodes {
            let file = match node.file_id.as_deref() {
                Some(id) => self.repo.get_file(&actor.scope.school_id, id).await?,
                None => None,
            };
            result.push(Self::to_node_view(&node, file));
        }
        Ok(result)
    }

    /// 全库文件名搜索。按主体可见性过滤（管理员/教务全校，其余仅本人）；
    /// 按设计文档红线，L3+ 文件不进搜索结果（索引与正文均不含敏感项），目录名同样不参与。
    pub async fn search_nodes(
        &self,
        actor: &Actor,
        query: &str,
        limit: i64,
    ) -> NetResult<Vec<NodeView>> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let owner = visible_owner(actor).map(str::to_owned);
        let nodes = self
            .repo
            .search_nodes(
                &actor.scope.school_id,
                owner.as_deref(),
                query,
                limit.clamp(1, 200),
            )
            .await?;
        let mut result = Vec::new();
        for node in nodes {
            let Some(file_id) = node.file_id.as_deref() else {
                continue;
            };
            let Some(file) = self.repo.get_file(&actor.scope.school_id, file_id).await? else {
                continue;
            };
            if file.sensitivity.requires_encryption() {
                continue;
            }
            result.push(Self::to_node_view(&node, Some(file)));
        }
        Ok(result)
    }

    pub async fn mutate_node(
        &self,
        actor: &Actor,
        node_id: &str,
        mutation: NodeMutation,
    ) -> NetResult<NodeView> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        if !can_upload(actor) {
            return Err(NetError::Forbidden);
        }
        match mutation.action {
            NodeAction::CreateDir => {
                let name = mutation.name.as_deref().ok_or(NetError::InvalidArgument)?;
                if !is_valid_node_name(name) {
                    return Err(NetError::InvalidArgument);
                }
                self.ensure_parent(&actor.scope.school_id, mutation.parent_id.as_deref())
                    .await?;
                self.assert_name_free(
                    &actor.scope.school_id,
                    mutation.parent_id.as_deref(),
                    name,
                    None,
                )
                .await?;
                let now = Utc::now();
                let node = NodeRecord {
                    id: Uuid::new_v4().to_string(),
                    school_id: actor.scope.school_id.clone(),
                    parent_id: mutation.parent_id.clone(),
                    kind: NodeKind::Dir,
                    name: name.to_owned(),
                    owner_id: actor.id.clone(),
                    file_id: None,
                    deleted_at: None,
                    created_by: actor.id.clone(),
                    created_at: now,
                    updated_at: now,
                };
                self.repo.insert_node(&node).await?;
                self.audit(actor, "node.create", &node.id, "ok").await?;
                Ok(Self::to_node_view(&node, None))
            }
            NodeAction::Rename | NodeAction::Move => {
                let mut node = self
                    .repo
                    .get_node(&actor.scope.school_id, node_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                if !can_mutate_node(actor, &node.owner_id) {
                    return Err(NetError::Forbidden);
                }
                let name = mutation.name.as_deref().unwrap_or(&node.name);
                if !is_valid_node_name(name) {
                    return Err(NetError::InvalidArgument);
                }
                let parent_id = match mutation.action {
                    NodeAction::Move => mutation.parent_id.as_deref(),
                    _ => node.parent_id.as_deref(),
                };
                self.ensure_parent(&actor.scope.school_id, parent_id)
                    .await?;
                if parent_id == Some(node_id) {
                    return Err(NetError::InvalidArgument);
                }
                self.assert_name_free(&actor.scope.school_id, parent_id, name, Some(&node.id))
                    .await?;
                node.name = name.to_owned();
                node.parent_id = parent_id.map(str::to_owned);
                node.updated_at = Utc::now();
                self.repo.update_node(&node).await?;
                self.audit(actor, "node.mutate", &node.id, "ok").await?;
                Ok(Self::to_node_view(&node, None))
            }
        }
    }

    pub async fn delete_node(&self, actor: &Actor, node_id: &str) -> NetResult<()> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let mut node = self
            .repo
            .get_node(&actor.scope.school_id, node_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !can_mutate_node(actor, &node.owner_id) {
            return Err(NetError::Forbidden);
        }
        if node.deleted_at.is_none() {
            let now = Utc::now();
            node.deleted_at = Some(now);
            node.updated_at = now;
            self.repo.update_node(&node).await?;
            self.audit(actor, "node.delete", node_id, "ok").await?;
            if let Some(file_id) = node.file_id.as_deref() {
                self.publish(
                    actor,
                    EventPayload::FileDeleted {
                        school_id: actor.scope.school_id.clone(),
                        file_id: file_id.to_owned(),
                    },
                )
                .await?;
            }
        }
        Ok(())
    }

    pub async fn restore_node(&self, actor: &Actor, node_id: &str) -> NetResult<()> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let mut node = self
            .repo
            .get_node(&actor.scope.school_id, node_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !can_mutate_node(actor, &node.owner_id) {
            return Err(NetError::Forbidden);
        }
        if node.deleted_at.is_some() {
            self.assert_name_free(
                &actor.scope.school_id,
                node.parent_id.as_deref(),
                &node.name,
                Some(&node.id),
            )
            .await?;
            node.deleted_at = None;
            node.updated_at = Utc::now();
            self.repo.update_node(&node).await?;
            self.audit(actor, "node.restore", node_id, "ok").await?;
        }
        Ok(())
    }

    // ---------- 永久删除与回收站保留期 ----------

    /// 永久删除节点（文件或目录整棵子树），不可逆。允许作用于未删除节点，
    /// 便于 owner 直接彻底清理；对象字节在元数据行之前删除，失败时保留元数据可重试。
    pub async fn purge_node(&self, actor: &Actor, node_id: &str) -> NetResult<PurgeReport> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let node = self
            .repo
            .get_node(&actor.scope.school_id, node_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !can_mutate_node(actor, &node.owner_id) {
            return Err(NetError::Forbidden);
        }
        let mut report = PurgeReport::default();
        self.purge_subtree_node(&actor.scope.school_id, node, &mut report)
            .await?;
        self.audit(actor, "node.purge", node_id, "ok").await?;
        Ok(report)
    }

    /// 回收站保留期清理：把 `deleted_at` 超过保留窗口的节点整棵子树彻底删除。
    /// 系统级动作，无用户主体；单节点失败只记录审计与告警，不阻断整批清理。
    pub async fn purge_expired_trash(&self, now: chrono::DateTime<Utc>) -> NetResult<PurgeReport> {
        let cutoff = now - Duration::seconds(self.ttl.trash_retention_secs);
        let mut report = PurgeReport::default();
        for node in self.repo.list_trash_expired(cutoff, 500).await? {
            let mut sub = PurgeReport::default();
            match self
                .purge_subtree_node(&node.school_id, node.clone(), &mut sub)
                .await
            {
                Ok(()) => {
                    report.purged_nodes += sub.purged_nodes;
                    report.deleted_objects += sub.deleted_objects;
                    report.freed_bytes += sub.freed_bytes;
                    self.audit_as("system:trash-retention", "node.purge.auto", &node.id, "ok")
                        .await?;
                }
                Err(_) => {
                    self.audit_as(
                        "system:trash-retention",
                        "node.purge.auto",
                        &node.id,
                        "failed",
                    )
                    .await?;
                }
            }
        }
        Ok(report)
    }

    /// 递归删除子树。共享对象（ref_count > 1）只递减引用，不删字节；
    /// 最后一个引用被释放时先删对象字节，再删文件行与版本链/加密记录。
    /// 各查询都带 school_id 过滤；并发窗口内的重复引用递减在单机内网场景可接受。
    fn purge_subtree_node<'a>(
        &'a self,
        school_id: &'a str,
        node: NodeRecord,
        report: &'a mut PurgeReport,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = NetResult<()>> + Send + 'a>> {
        Box::pin(async move {
            if node.kind == NodeKind::Dir {
                for child in self.repo.list_child_nodes(school_id, &node.id).await? {
                    self.purge_subtree_node(school_id, child, report).await?;
                }
            }
            if let Some(file_id) = node.file_id.as_deref() {
                let file = self
                    .repo
                    .get_file(school_id, file_id)
                    .await?
                    .ok_or(NetError::NotFound)?;
                if file.ref_count <= 1 {
                    // 先删 Silo 字节（幂等重试安全），再删节点行解除 drive_node.file_id 外键，
                    // 最后删文件行（同时清分享台账/版本链/加密记录）。内存仓储无外键，曾掩盖此顺序。
                    self.objects.delete_object(&file.object_key).await?;
                    self.repo.delete_node_row(school_id, &node.id).await?;
                    report.purged_nodes += 1;
                    self.repo.delete_file(school_id, file_id).await?;
                    report.deleted_objects += 1;
                    report.freed_bytes += file.size_bytes;
                    return Ok(());
                } else {
                    self.repo.decrement_ref_count(school_id, file_id).await?;
                }
            }
            self.repo.delete_node_row(school_id, &node.id).await?;
            report.purged_nodes += 1;
            Ok(())
        })
    }

    // ---------- 分享 ----------

    pub async fn create_share(
        &self,
        actor: &Actor,
        req: ShareRequest,
        caller_token: &str,
    ) -> NetResult<ShareView> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let file = self
            .repo
            .get_file(&actor.scope.school_id, &req.file_id)
            .await?
            .ok_or(NetError::NotFound)?;
        if !can_share(actor, &file.owner_id) || !file.sensitivity.allows_public_share() {
            // L3+ 禁止生成卡券，避免绕过双人复核与数据域限制。
            return Err(NetError::Forbidden);
        }
        let ttl = req
            .ttl_seconds
            .unwrap_or(self.ttl.share_secs)
            .clamp(60, 7 * 24 * 3600);
        let (token, claims) = self
            .capabilities
            .issue_share(actor, &file.id, req.permission, ttl, caller_token)
            .await?;
        let share = ShareRecord {
            id: Uuid::new_v4().to_string(),
            school_id: file.school_id.clone(),
            file_id: file.id.clone(),
            capability_jti: claims.jti.clone(),
            scope: format!("{:?}", req.permission),
            expires_at: claims.exp,
            revoked_at: None,
            created_by: actor.id.clone(),
        };
        self.repo.insert_share(&share).await?;
        self.publish(
            actor,
            EventPayload::FileShared {
                school_id: file.school_id.clone(),
                file_id: file.id.clone(),
                capability_jti: claims.jti.clone(),
                expires_at: claims.exp,
            },
        )
        .await?;
        self.audit(actor, "share.create", &file.id, "ok").await?;
        Ok(ShareView {
            jti: claims.jti,
            file_id: file.id,
            capability_token: token,
            permission: req.permission,
            expires_at: claims.exp,
        })
    }

    pub async fn revoke_share(
        &self,
        actor: &Actor,
        jti: &str,
        caller_token: &str,
    ) -> NetResult<()> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let share = self.repo.get_share(jti).await?.ok_or(NetError::NotFound)?;
        if !can_share(actor, &share.created_by) {
            return Err(NetError::Forbidden);
        }
        if share.revoked_at.is_none() {
            self.capabilities.revoke_share(jti, caller_token).await?;
            self.repo.revoke_share(jti, Utc::now()).await?;
            self.audit(actor, "share.revoke", &share.file_id, "ok")
                .await?;
        }
        Ok(())
    }

    // ---------- 版本链 ----------

    async fn chain_anchor(&self, school_id: &str, file_id: &str) -> NetResult<FileVersionRecord> {
        self.repo
            .get_version_by_file(school_id, file_id)
            .await?
            .ok_or(NetError::NotFound)
    }

    /// 列出版本链。版本由应用层计数，Silo 版本 ID 仅作元数据展示。
    pub async fn list_versions(
        &self,
        actor: &Actor,
        file_id: &str,
    ) -> NetResult<Vec<FileVersionView>> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let anchor = self.chain_anchor(&actor.scope.school_id, file_id).await?;
        if let Some(owner) = visible_owner(actor) {
            let file = self
                .repo
                .get_file(&actor.scope.school_id, file_id)
                .await?
                .ok_or(NetError::NotFound)?;
            if file.owner_id != owner {
                return Err(NetError::Forbidden);
            }
        }
        Ok(self
            .repo
            .list_versions(&actor.scope.school_id, &anchor.chain_id)
            .await?
            .into_iter()
            .map(|v| FileVersionView {
                chain_id: v.chain_id,
                version: v.version,
                file_id: v.file_id,
                sensitivity: v.sensitivity,
                content_hash: v.content_hash,
                size_bytes: v.size_bytes,
                mime: v.mime,
                s3_version_id: v.s3_version_id,
                created_by: v.created_by,
                created_at: v.created_at,
            })
            .collect())
    }

    /// 把文件树节点切到历史版本；不删除旧版本对象，可再次切回。
    pub async fn activate_version(
        &self,
        actor: &Actor,
        file_id: &str,
        version: i64,
    ) -> NetResult<FileRef> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let school = &actor.scope.school_id;
        let anchor = self.chain_anchor(school, file_id).await?;
        let target = self
            .repo
            .get_version(school, &anchor.chain_id, version)
            .await?
            .ok_or(NetError::NotFound)?;

        let mut node = None;
        for candidate in self.repo.list_versions(school, &anchor.chain_id).await? {
            if let Some(found) = self
                .repo
                .find_node_by_file(school, &candidate.file_id)
                .await?
            {
                node = Some(found);
                break;
            }
        }
        let mut node = node.ok_or(NetError::NotFound)?;
        if !can_mutate_node(actor, &node.owner_id) {
            return Err(NetError::Forbidden);
        }
        if node.file_id.as_deref() == Some(target.file_id.as_str()) {
            let file = self
                .repo
                .get_file(school, &target.file_id)
                .await?
                .ok_or(NetError::NotFound)?;
            return Ok(Self::file_ref(&file, None));
        }
        if let Some(current) = node.file_id.clone() {
            self.repo.decrement_ref_count(school, &current).await?;
        }
        self.repo.bump_ref_count(school, &target.file_id).await?;
        node.file_id = Some(target.file_id.clone());
        node.updated_at = Utc::now();
        self.repo.update_node(&node).await?;
        self.audit(actor, "version.activate", &target.file_id, "ok")
            .await?;
        let file = self
            .repo
            .get_file(school, &target.file_id)
            .await?
            .ok_or(NetError::NotFound)?;
        Ok(Self::file_ref(&file, None))
    }

    // ---------- 事件 ----------

    pub async fn events(
        &self,
        actor: &Actor,
        since: Option<chrono::DateTime<Utc>>,
        limit: i64,
    ) -> NetResult<EventPage> {
        assert_school_scope(actor, &actor.scope.school_id)?;
        let events = self
            .repo
            .list_events(
                &actor.scope.school_id,
                &actor.id,
                since,
                limit.clamp(1, 200),
            )
            .await?;
        let next_cursor = events.last().map(|e| e.occurred_at.to_rfc3339());
        Ok(EventPage {
            events,
            next_cursor,
        })
    }
}

/// 默认幂等实现：直接落在元数据仓储（PG / 内存），作为 Redis 的持久层。
pub struct RepoIdempotency<R> {
    repo: Arc<R>,
}

impl<R> RepoIdempotency<R> {
    pub fn new(repo: Arc<R>) -> Self {
        Self { repo }
    }
}

#[async_trait]
impl<R: DriveRepo + 'static> IdempotencyStore for RepoIdempotency<R> {
    async fn get(&self, key: &IdempotencyKey) -> NetResult<Option<String>> {
        self.repo
            .idempotency_get(&key.device_id, &key.durable_key())
            .await
    }

    async fn set_nx(&self, key: &IdempotencyKey, value: &str, _ttl_secs: i64) -> NetResult<bool> {
        // 持久层不受 TTL 影响；TTL 只约束 Redis 快路径。
        if self
            .repo
            .idempotency_get(&key.device_id, &key.durable_key())
            .await?
            .is_some()
        {
            return Ok(false);
        }
        self.repo
            .idempotency_put(&key.device_id, &key.durable_key(), value)
            .await?;
        Ok(true)
    }
}
