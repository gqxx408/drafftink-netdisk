//! 客户端编排层：上传/断点续传、取消、下载解密、版本、分享与离线队列。
//! 平台无关，不依赖 FFI；路径一律经 PathPolicy 白名单解析。

use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use aes_gcm::{
    aead::{AeadInPlace, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use chrono::Utc;
use drafftink_contracts::FileRef;
use drive_domain::{conflict_copy_name, is_retriable, part_plan, DEFAULT_PART_SIZE};
use drive_ports::{
    ContentCipher, CreateUploadRequest, DownloadLink, DriveError, DriveResult, EncryptionGrant,
    EventPage, FileVersion, LocalRepo, NodeMutation, NodeView, PathPolicy, PendingOp,
    PendingOpKind, ProgressEvent, ProgressSink, PurgeStats, QuotaView, Sensitivity, ShareView,
    Transport, UploadStatus, UploadTask,
};
use futures::stream::{self, StreamExt};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// 客户端 L3+ 内容加解密，AAD 与服务端封装口径一致。
pub struct AesGcmCipher;

impl ContentCipher for AesGcmCipher {
    fn encrypt(&self, grant: &EncryptionGrant, plaintext: &[u8]) -> DriveResult<Vec<u8>> {
        if !grant.algorithm.eq_ignore_ascii_case("AES-256-GCM") {
            return Err(DriveError::invalid("不支持的加密算法"));
        }
        let key: [u8; 32] = BASE64
            .decode(&grant.dek_b64)
            .map_err(|_| DriveError::invalid("DEK 格式非法"))?
            .as_slice()
            .try_into()
            .map_err(|_| DriveError::invalid("DEK 长度非法"))?;
        let nonce: [u8; 12] = BASE64
            .decode(&grant.nonce_b64)
            .map_err(|_| DriveError::invalid("nonce 格式非法"))?
            .as_slice()
            .try_into()
            .map_err(|_| DriveError::invalid("nonce 长度非法"))?;
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| DriveError::invalid("密钥不可用"))?;
        let mut buffer = plaintext.to_vec();
        cipher
            .encrypt_in_place(Nonce::from_slice(&nonce), grant.aad.as_bytes(), &mut buffer)
            .map_err(|_| DriveError::storage("客户端加密失败"))?;
        Ok(buffer)
    }

    fn decrypt(&self, grant: &EncryptionGrant, ciphertext: &[u8]) -> DriveResult<Vec<u8>> {
        let key: [u8; 32] = BASE64
            .decode(&grant.dek_b64)
            .map_err(|_| DriveError::invalid("DEK 格式非法"))?
            .as_slice()
            .try_into()
            .map_err(|_| DriveError::invalid("DEK 长度非法"))?;
        let nonce: [u8; 12] = BASE64
            .decode(&grant.nonce_b64)
            .map_err(|_| DriveError::invalid("nonce 格式非法"))?
            .as_slice()
            .try_into()
            .map_err(|_| DriveError::invalid("nonce 长度非法"))?;
        let cipher =
            Aes256Gcm::new_from_slice(&key).map_err(|_| DriveError::invalid("密钥不可用"))?;
        let mut buffer = ciphertext.to_vec();
        cipher
            .decrypt_in_place(Nonce::from_slice(&nonce), grant.aad.as_bytes(), &mut buffer)
            .map_err(|_| {
                DriveError::new("E_DRIVE_CONTENT_HASH_MISMATCH", "解密失败或内容被篡改")
            })?;
        Ok(buffer)
    }
}

pub struct DriveClient<R, T, P, S>
where
    R: LocalRepo,
    T: Transport,
    P: PathPolicy,
    S: ProgressSink,
{
    repo: Arc<R>,
    transport: Arc<T>,
    paths: Arc<P>,
    sink: Arc<S>,
    cipher: Arc<dyn ContentCipher>,
    device_id: String,
}

impl<R, T, P, S> DriveClient<R, T, P, S>
where
    R: LocalRepo + 'static,
    T: Transport + 'static,
    P: PathPolicy + 'static,
    S: ProgressSink + 'static,
{
    pub fn new(
        repo: Arc<R>,
        transport: Arc<T>,
        paths: Arc<P>,
        sink: Arc<S>,
        device_id: String,
    ) -> Self {
        Self {
            repo,
            transport,
            paths,
            sink,
            cipher: Arc::new(AesGcmCipher),
            device_id,
        }
    }

    pub fn with_cipher(mut self, cipher: Arc<dyn ContentCipher>) -> Self {
        self.cipher = cipher;
        self
    }

    fn emit(&self, task_id: &str, status: UploadStatus, uploaded: u64, total: u64, message: &str) {
        self.sink.emit(&ProgressEvent {
            task_id: task_id.to_owned(),
            status,
            uploaded_bytes: uploaded,
            total_bytes: total,
            message: message.to_owned(),
        });
    }

    pub async fn list_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>> {
        let nodes = self
            .transport
            .list_nodes(parent_id, include_deleted)
            .await?;
        self.repo.upsert_nodes(&nodes).await?;
        Ok(nodes)
    }

    pub async fn cached_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>> {
        self.repo
            .list_cached_nodes(parent_id, include_deleted)
            .await
    }

    /// 申请上传并执行；L3+ 在 core 内先加密分片字节，再走预签名 PUT。
    pub async fn upload(
        &self,
        relative_path: &str,
        parent_id: Option<&str>,
        sensitivity: Sensitivity,
        version_of: Option<&str>,
        cancel: CancellationToken,
    ) -> DriveResult<FileRef> {
        let absolute = self.paths.resolve_inbound(relative_path)?;
        let (content_hash, size_bytes) = hash_file(&absolute).await?;
        if cancel.is_cancelled() {
            return Err(DriveError::cancelled());
        }
        let name = Path::new(relative_path)
            .file_name()
            .and_then(|v| v.to_str())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| DriveError::invalid("文件名非法"))?;
        let req = CreateUploadRequest {
            name: name.to_owned(),
            size_bytes,
            mime: mime_for(name),
            content_hash: content_hash.clone(),
            device_id: self.device_id.clone(),
            change_id: Uuid::new_v4().to_string(),
            parent_id: parent_id.map(str::to_owned),
            version_of: version_of.map(str::to_owned),
            sensitivity,
        };
        let intent = self.transport.create_upload(&req).await?;
        let now = Utc::now();
        let part_size = if intent.part_size == 0 {
            DEFAULT_PART_SIZE
        } else {
            intent.part_size
        };
        let part_count = intent.part_count.max(1);
        let parts = part_plan(size_bytes, part_size)
            .into_iter()
            .map(|(number, _)| drive_ports::UploadPartState {
                part_number: number,
                etag: None,
            })
            .collect();
        let mut task = UploadTask {
            local_id: Uuid::new_v4().to_string(),
            relative_path: relative_path.to_owned(),
            display_name: name.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            content_hash,
            size_bytes,
            mime: req.mime,
            sensitivity,
            version_of: req.version_of,
            device_id: self.device_id.clone(),
            change_id: req.change_id,
            upload_id: Some(intent.upload_id),
            encryption: intent.encryption.clone(),
            part_size,
            part_count,
            parts,
            status: UploadStatus::Queued,
            error_code: None,
            created_at: now,
            updated_at: now,
        };
        self.repo.enqueue_upload(&task).await?;
        if let Some(file) = intent.instant_file {
            task.status = UploadStatus::Done;
            task.updated_at = Utc::now();
            self.repo.update_upload(&task).await?;
            self.emit(
                &task.local_id,
                UploadStatus::Done,
                size_bytes,
                size_bytes,
                "秒传完成",
            );
            return Ok(file);
        }
        match self.drive_parts(&mut task, &absolute, &cancel).await {
            Ok(file) => Ok(file),
            Err(err) => {
                self.fail_task(&task, &err, &cancel).await;
                Err(err)
            }
        }
    }

    /// 重连后续传：复用持久化的 upload_id、加密授权与已完成分片 ETag。
    pub async fn resume_upload(
        &self,
        local_id: &str,
        cancel: CancellationToken,
    ) -> DriveResult<FileRef> {
        let mut task = self
            .repo
            .get_upload(local_id)
            .await?
            .ok_or_else(|| DriveError::new("E_DRIVE_NOT_FOUND", "上传任务不存在"))?;
        if matches!(task.status, UploadStatus::Done | UploadStatus::Cancelled) {
            return Err(DriveError::conflict("任务已结束"));
        }
        let absolute = self.paths.resolve_inbound(&task.relative_path)?;
        match self.drive_parts(&mut task, &absolute, &cancel).await {
            Ok(file) => Ok(file),
            Err(err) => {
                self.fail_task(&task, &err, &cancel).await;
                Err(err)
            }
        }
    }

    async fn drive_parts(
        &self,
        task: &mut UploadTask,
        absolute: &Path,
        cancel: &CancellationToken,
    ) -> DriveResult<FileRef> {
        task.status = UploadStatus::Uploading;
        task.updated_at = Utc::now();
        self.repo.update_upload(task).await?;
        self.emit(
            &task.local_id,
            UploadStatus::Uploading,
            0,
            task.size_bytes,
            "开始上传",
        );
        let upload_id = task
            .upload_id
            .clone()
            .ok_or_else(|| DriveError::conflict("缺少 upload_id"))?;
        let presigned = self.transport.presign_parts(&upload_id).await?;
        let urls: HashMap<u32, drive_ports::PresignedPart> =
            presigned.into_iter().map(|p| (p.part_number, p)).collect();
        let uploaded = Arc::new(AtomicU64::new(0));
        let pending: Vec<drive_ports::UploadPartState> = task.parts.clone();

        let results: Vec<DriveResult<(u32, String)>> = stream::iter(pending)
            .map(|part| {
                let urls = &urls;
                let cipher = self.cipher.clone();
                let grant = task.encryption.clone();
                let transport = self.transport.clone();
                let sink = self.sink.clone();
                let uploaded = uploaded.clone();
                let cancel = cancel.clone();
                let absolute = absolute.to_path_buf();
                let task_id = task.local_id.clone();
                let part_size = task.part_size;
                let total = task.size_bytes;
                async move {
                    if let Some(etag) = part.etag {
                        return Ok((part.part_number, etag));
                    }
                    if cancel.is_cancelled() {
                        return Err(DriveError::cancelled());
                    }
                    let signed = urls
                        .get(&part.part_number)
                        .ok_or_else(|| DriveError::new("E_DRIVE_NOT_FOUND", "缺少分片预签名"))?;
                    let offset = (part.part_number as u64 - 1) * part_size;
                    let len = part_size.min(total.saturating_sub(offset));
                    let mut bytes = read_range(&absolute, offset, len).await?;
                    if let Some(grant) = grant.as_ref() {
                        bytes = cipher.encrypt(grant, &bytes)?;
                    }
                    let etag = transport
                        .put_bytes(&signed.url, &signed.headers, bytes)
                        .await?;
                    let done = uploaded.fetch_add(
                        part_size.min(total.saturating_sub(offset)),
                        Ordering::Relaxed,
                    );
                    sink.emit(&ProgressEvent {
                        task_id,
                        status: UploadStatus::Uploading,
                        uploaded_bytes: done,
                        total_bytes: total,
                        message: format!("分片 {}", part.part_number),
                    });
                    Ok((part.part_number, etag))
                }
            })
            .buffer_unordered(4)
            .collect()
            .await;

        for result in results {
            let (number, etag) = result?;
            self.repo
                .set_part_etag(&task.local_id, number, &etag)
                .await?;
        }
        let current = self
            .repo
            .get_upload(&task.local_id)
            .await?
            .ok_or_else(|| DriveError::storage("任务状态丢失"))?;
        if current.parts.iter().any(|p| p.etag.is_none()) {
            return Err(DriveError::new("E_DRIVE_NETWORK", "仍有分片未完成"));
        }
        task.parts = current.parts.clone();
        let mut etags: Vec<drive_ports::PartEtag> = current
            .parts
            .into_iter()
            .map(|p| drive_ports::PartEtag {
                part_number: p.part_number,
                etag: p.etag.unwrap_or_default(),
            })
            .collect();
        etags.sort_by_key(|p| p.part_number);
        task.status = UploadStatus::Completing;
        self.repo.update_upload(task).await?;
        let file = self.transport.complete_upload(&upload_id, &etags).await?;
        task.status = UploadStatus::Done;
        task.updated_at = Utc::now();
        self.repo.update_upload(task).await?;
        self.emit(
            &task.local_id,
            UploadStatus::Done,
            task.size_bytes,
            task.size_bytes,
            "上传完成",
        );
        Ok(file)
    }

    async fn fail_task(&self, task: &UploadTask, err: &DriveError, cancel: &CancellationToken) {
        let mut task = task.clone();
        task.status = if cancel.is_cancelled() {
            UploadStatus::Cancelled
        } else {
            UploadStatus::Failed
        };
        task.error_code = Some(err.code.clone());
        task.updated_at = Utc::now();
        if cancel.is_cancelled() {
            if let Some(upload_id) = task.upload_id.as_deref() {
                let _ = self.transport.cancel_upload(upload_id).await;
            }
        }
        let _ = self.repo.update_upload(&task).await;
        self.emit(
            &task.local_id,
            task.status,
            0,
            task.size_bytes,
            "上传未完成",
        );
    }

    pub async fn cancel_upload(&self, local_id: &str) -> DriveResult<()> {
        let mut task = self
            .repo
            .get_upload(local_id)
            .await?
            .ok_or_else(|| DriveError::new("E_DRIVE_NOT_FOUND", "上传任务不存在"))?;
        if let Some(upload_id) = task.upload_id.as_deref() {
            self.transport.cancel_upload(upload_id).await?;
        }
        task.status = UploadStatus::Cancelled;
        task.updated_at = Utc::now();
        self.repo.update_upload(&task).await?;
        self.emit(
            &task.local_id,
            UploadStatus::Cancelled,
            0,
            task.size_bytes,
            "已取消",
        );
        Ok(())
    }

    pub async fn uploads(&self) -> DriveResult<Vec<UploadTask>> {
        self.repo.list_uploads().await
    }

    /// 下载到白名单目录。L3+ 返回 grant，core 在 Rust 层解密后落盘。
    pub async fn download(
        &self,
        file_id: &str,
        relative_target: &str,
        version: Option<i64>,
        reviewer_token: Option<&str>,
        cancel: CancellationToken,
    ) -> DriveResult<()> {
        if cancel.is_cancelled() {
            return Err(DriveError::cancelled());
        }
        let link: DownloadLink = self
            .transport
            .download_url(file_id, version, reviewer_token)
            .await?;
        let target = self.paths.resolve_outbound(relative_target)?;
        if let Some(grant) = link.encryption.as_ref() {
            let ciphertext = self.transport.fetch_bytes(&link.url, &[]).await?;
            if cancel.is_cancelled() {
                return Err(DriveError::cancelled());
            }
            let plaintext = self.cipher.decrypt(grant, &ciphertext)?;
            tokio::fs::write(&target, plaintext)
                .await
                .map_err(|_| DriveError::storage("写入下载文件失败"))?;
        } else {
            self.transport.download_to(&link.url, &[], &target).await?;
        }
        self.emit(
            file_id,
            UploadStatus::Done,
            link.file.size_bytes,
            link.file.size_bytes,
            "下载完成",
        );
        Ok(())
    }

    pub async fn share(
        &self,
        file_id: &str,
        permission: &str,
        ttl_secs: Option<i64>,
    ) -> DriveResult<ShareView> {
        self.transport
            .create_share(file_id, permission, ttl_secs)
            .await
    }

    pub async fn revoke_share(&self, jti: &str) -> DriveResult<()> {
        self.transport.revoke_share(jti).await
    }

    pub async fn versions(&self, file_id: &str) -> DriveResult<Vec<FileVersion>> {
        self.transport.list_versions(file_id).await
    }

    pub async fn activate_version(&self, file_id: &str, version: i64) -> DriveResult<FileRef> {
        self.transport.activate_version(file_id, version).await
    }

    pub async fn events(&self, since: Option<&str>, limit: i64) -> DriveResult<EventPage> {
        self.transport.events(since, limit).await
    }

    pub async fn quota(&self) -> DriveResult<QuotaView> {
        self.transport.quota().await
    }

    pub async fn purge_node(&self, node_id: &str) -> DriveResult<PurgeStats> {
        self.transport.purge_node(node_id).await
    }

    pub async fn search_nodes(&self, query: &str, limit: i64) -> DriveResult<Vec<NodeView>> {
        self.transport.search_nodes(query, limit).await
    }

    pub async fn pending_ops(&self) -> DriveResult<Vec<PendingOp>> {
        self.repo.list_ops().await
    }

    /// 离线操作入队；联网后由 replay_pending 重放。
    pub async fn queue_op(
        &self,
        kind: PendingOpKind,
        node_id: &str,
        payload: serde_json::Value,
    ) -> DriveResult<PendingOp> {
        let op = PendingOp {
            id: Uuid::new_v4().to_string(),
            kind,
            node_id: node_id.to_owned(),
            payload,
            created_at: Utc::now(),
        };
        self.repo.enqueue_op(&op).await?;
        Ok(op)
    }

    pub async fn mutate_node(
        &self,
        node_id: &str,
        mutation: &NodeMutation,
    ) -> DriveResult<NodeView> {
        self.transport.mutate_node(node_id, mutation).await
    }

    pub async fn delete_node(&self, node_id: &str) -> DriveResult<()> {
        self.transport.delete_node(node_id).await
    }

    pub async fn restore_node(&self, node_id: &str) -> DriveResult<()> {
        self.transport.restore_node(node_id).await
    }

    /// 重放离线操作；同名冲突生成冲突副本，不静默覆盖远端。
    pub async fn replay_pending(&self) -> DriveResult<usize> {
        let mut done = 0;
        for op in self.repo.list_ops().await? {
            let result = match op.kind {
                PendingOpKind::Rename => {
                    let name = op
                        .payload
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let result = self
                        .transport
                        .mutate_node(
                            &op.node_id,
                            &NodeMutation::Rename {
                                name: name.to_owned(),
                            },
                        )
                        .await;
                    if matches!(
                        result.as_ref().err().map(|e| e.code.as_str()),
                        Some("E_DRIVE_NAME_CONFLICT")
                    ) {
                        let conflict = conflict_copy_name(
                            name,
                            &Utc::now().format("%Y-%m-%d-%H%M").to_string(),
                        );
                        self.transport
                            .mutate_node(&op.node_id, &NodeMutation::Rename { name: conflict })
                            .await
                            .map(|_| ())
                    } else {
                        result.map(|_| ())
                    }
                }
                PendingOpKind::Move => {
                    let parent_id = op.payload.get("parentId").and_then(|v| v.as_str());
                    self.transport
                        .mutate_node(
                            &op.node_id,
                            &NodeMutation::Move {
                                parent_id: parent_id.map(str::to_owned),
                            },
                        )
                        .await
                        .map(|_| ())
                }
                PendingOpKind::Delete => self.transport.delete_node(&op.node_id).await,
                PendingOpKind::Restore => self.transport.restore_node(&op.node_id).await,
            };
            match result {
                Ok(()) => {
                    self.repo.remove_op(&op.id).await?;
                    done += 1;
                }
                Err(err) if is_retriable(&err.code) => continue,
                Err(err) => return Err(err),
            }
        }
        Ok(done)
    }
}

async fn hash_file(path: &Path) -> DriveResult<(String, u64)> {
    use tokio::fs::File;
    let mut file = File::open(path)
        .await
        .map_err(|_| DriveError::invalid("本地文件不可读"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .map_err(|_| DriveError::storage("读取本地文件失败"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        total += read as u64;
    }
    Ok((hex::encode(hasher.finalize()), total))
}

async fn read_range(path: &Path, offset: u64, len: u64) -> DriveResult<Vec<u8>> {
    use std::io::SeekFrom;
    use tokio::fs::File;
    let mut file = File::open(path)
        .await
        .map_err(|_| DriveError::invalid("本地文件不可读"))?;
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(|_| DriveError::storage("定位分片失败"))?;
    let mut buffer = vec![0u8; len as usize];
    file.read_exact(&mut buffer)
        .await
        .map_err(|_| DriveError::storage("读取分片失败"))?;
    Ok(buffer)
}

fn mime_for(name: &str) -> String {
    match name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "txt" | "md" => "text/plain",
        "json" => "application/json",
        _ => "application/octet-stream",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use drive_ports::{HeaderPair, PresignedPart};
    use std::path::PathBuf;

    struct Sink(Arc<std::sync::Mutex<Vec<ProgressEvent>>>);
    impl ProgressSink for Sink {
        fn emit(&self, event: &ProgressEvent) {
            self.0.lock().unwrap().push(event.clone());
        }
    }

    struct Paths(PathBuf);
    impl PathPolicy for Paths {
        fn resolve_inbound(&self, relative: &str) -> DriveResult<PathBuf> {
            Ok(self.0.join(relative))
        }
        fn resolve_outbound(&self, relative: &str) -> DriveResult<PathBuf> {
            Ok(self.0.join(relative))
        }
        fn to_relative(&self, absolute: &Path) -> DriveResult<String> {
            absolute
                .strip_prefix(&self.0)
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|_| DriveError::invalid("路径越界"))
        }
    }

    struct FakeTransport {
        uploaded: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        grant: Option<EncryptionGrant>,
    }

    #[async_trait]
    impl Transport for FakeTransport {
        async fn create_upload(
            &self,
            _req: &CreateUploadRequest,
        ) -> DriveResult<drive_ports::UploadIntent> {
            Ok(drive_ports::UploadIntent {
                upload_id: "u1".to_owned(),
                object_key: "k".to_owned(),
                part_size: 8,
                part_count: 2,
                instant_file: None,
                duplicate: false,
                encryption: self.grant.clone(),
            })
        }
        async fn presign_parts(&self, _upload_id: &str) -> DriveResult<Vec<PresignedPart>> {
            Ok((1..=2)
                .map(|n| PresignedPart {
                    part_number: n,
                    url: format!("https://silo/part/{n}"),
                    headers: Vec::<HeaderPair>::new(),
                })
                .collect())
        }
        async fn complete_upload(
            &self,
            _upload_id: &str,
            _parts: &[drive_ports::PartEtag],
        ) -> DriveResult<FileRef> {
            Ok(FileRef {
                file_id: "f1".to_owned(),
                object_key: "k".to_owned(),
                content_hash: "hash".to_owned(),
                size_bytes: 16,
                mime: "application/pdf".to_owned(),
                version_id: None,
                capability_jti: None,
            })
        }
        async fn put_bytes(
            &self,
            _url: &str,
            _headers: &[HeaderPair],
            bytes: Vec<u8>,
        ) -> DriveResult<String> {
            self.uploaded.lock().unwrap().push(bytes);
            Ok("etag".to_owned())
        }
        async fn cancel_upload(&self, _upload_id: &str) -> DriveResult<()> {
            Ok(())
        }
        async fn download_url(
            &self,
            _file_id: &str,
            _version: Option<i64>,
            _reviewer: Option<&str>,
        ) -> DriveResult<DownloadLink> {
            Err(DriveError::invalid("not used"))
        }
        async fn list_nodes(
            &self,
            _parent: Option<&str>,
            _deleted: bool,
        ) -> DriveResult<Vec<NodeView>> {
            Ok(vec![])
        }
        async fn mutate_node(&self, _node: &str, _m: &NodeMutation) -> DriveResult<NodeView> {
            Err(DriveError::invalid("not used"))
        }
        async fn delete_node(&self, _node: &str) -> DriveResult<()> {
            Ok(())
        }
        async fn restore_node(&self, _node: &str) -> DriveResult<()> {
            Ok(())
        }
        async fn create_share(
            &self,
            _f: &str,
            _p: &str,
            _ttl: Option<i64>,
        ) -> DriveResult<ShareView> {
            Err(DriveError::invalid("not used"))
        }
        async fn revoke_share(&self, _jti: &str) -> DriveResult<()> {
            Ok(())
        }
        async fn list_versions(&self, _f: &str) -> DriveResult<Vec<FileVersion>> {
            Ok(vec![])
        }
        async fn events(&self, _since: Option<&str>, _limit: i64) -> DriveResult<EventPage> {
            Ok(EventPage {
                events: vec![],
                next_cursor: None,
            })
        }
        async fn quota(&self) -> DriveResult<drive_ports::QuotaView> {
            Err(DriveError::invalid("not used"))
        }
        async fn purge_node(&self, _node: &str) -> DriveResult<drive_ports::PurgeStats> {
            Err(DriveError::invalid("not used"))
        }
        async fn search_nodes(&self, _query: &str, _limit: i64) -> DriveResult<Vec<NodeView>> {
            Ok(vec![])
        }
        async fn activate_version(&self, _f: &str, _v: i64) -> DriveResult<FileRef> {
            Err(DriveError::invalid("not used"))
        }
        async fn fetch_bytes(&self, _url: &str, _headers: &[HeaderPair]) -> DriveResult<Vec<u8>> {
            Ok(vec![])
        }
        async fn download_to(
            &self,
            _url: &str,
            _headers: &[HeaderPair],
            _target: &Path,
        ) -> DriveResult<u64> {
            Ok(0)
        }
    }

    #[tokio::test]
    async fn upload_encrypts_l3_parts_and_persists_etags() {
        let dir = std::env::temp_dir().join(format!("drive-core-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.bin"), vec![7u8; 16]).unwrap();
        let repo = Arc::new(drive_storage_sqlite::SqliteRepo::open(Path::new(":memory:")).unwrap());
        let grant = EncryptionGrant {
            algorithm: "AES-256-GCM".to_owned(),
            key_id: "k1".to_owned(),
            dek_b64: BASE64.encode([9u8; 32]),
            nonce_b64: BASE64.encode([1u8; 12]),
            aad: "drafftink-drive:v1:s:o:h".to_owned(),
        };
        let uploaded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transport = Arc::new(FakeTransport {
            uploaded: uploaded.clone(),
            grant: Some(grant.clone()),
        });
        let sink = Arc::new(Sink(Arc::new(std::sync::Mutex::new(Vec::new()))));
        let client = DriveClient::new(
            repo.clone(),
            transport,
            Arc::new(Paths(dir)),
            sink.clone(),
            "device".to_owned(),
        );

        let file = client
            .upload(
                "a.bin",
                None,
                Sensitivity::L3,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(file.file_id, "f1");
        assert_eq!(uploaded.lock().unwrap().len(), 2);
        assert_ne!(uploaded.lock().unwrap()[0], vec![7u8; 8]);
        let task = repo.list_uploads().await.unwrap().pop().unwrap();
        assert_eq!(task.status, UploadStatus::Done);
        assert!(task.parts.iter().all(|p| p.etag.is_some()));
        assert!(task.encryption.is_some());
        assert!(sink
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.status == UploadStatus::Done));

        // 客户端解密可还原明文。
        let cipher = AesGcmCipher;
        let plain = cipher
            .decrypt(&grant, &uploaded.lock().unwrap()[0])
            .unwrap();
        assert_eq!(plain, vec![7u8; 8]);
    }

    #[test]
    fn mime_mapping_is_conservative() {
        assert_eq!(mime_for("a.pdf"), "application/pdf");
        assert_eq!(mime_for("a.unknown"), "application/octet-stream");
    }
}
