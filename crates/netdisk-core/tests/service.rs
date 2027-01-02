//! core 端到端测试：用内存适配器验证编排、幂等、取消、权限与审计。

use std::sync::Arc;

use drafftink_contracts::{Actor, ActorRole, Capability, Scope};
use netdisk_core::DriveService;
use netdisk_ports::{
    error::NetError, CreateUploadRequest, NodeAction, NodeMutation, PartEtag, ShareRequest,
};
use netdisk_storage_memory::{MemoryCapabilities, MemoryObjectStore, MemoryRepo};

type Service = DriveService<MemoryRepo, MemoryObjectStore, MemoryCapabilities>;

fn fixture() -> (Service, Arc<MemoryRepo>, Arc<MemoryObjectStore>) {
    let repo = Arc::new(MemoryRepo::new());
    let objects = Arc::new(MemoryObjectStore::new());
    let caps = Arc::new(MemoryCapabilities::new());
    let service = DriveService::new(repo.clone(), objects.clone(), caps);
    (service, repo, objects)
}

fn actor(role: ActorRole, id: &str, school: &str) -> Actor {
    Actor::new(id, role, Scope::new(school))
}

fn hash(c: char) -> String {
    c.to_string().repeat(64)
}

fn request(name: &str, content_hash: &str, size: u64, change: &str) -> CreateUploadRequest {
    CreateUploadRequest {
        parent_id: None,
        name: name.to_owned(),
        size_bytes: size,
        mime: "application/pdf".to_owned(),
        content_hash: content_hash.to_owned(),
        device_id: "device-1".to_owned(),
        change_id: change.to_owned(),
        version_of: None,
        sensitivity: netdisk_ports::Sensitivity::L1,
    }
}

async fn finish_upload(
    service: &Service,
    who: &Actor,
    req: CreateUploadRequest,
    count: u32,
) -> String {
    let intent = service.create_upload(who, req).await.unwrap();
    let parts = service.presign_parts(who, &intent.upload_id).await.unwrap();
    assert_eq!(parts.len(), count as usize);
    let etags: Vec<PartEtag> = parts
        .into_iter()
        .map(|p| PartEtag {
            part_number: p.part_number,
            etag: format!("etag-{}", p.part_number),
        })
        .collect();
    service
        .complete_upload(who, &intent.upload_id, &etags)
        .await
        .unwrap()
        .file_id
}

/// L3+ 内存模拟：真实客户端整文件 AES-256-GCM 加密后密文多出 16 字节 tag。
async fn finish_l3_upload(
    service: &Service,
    objects: &MemoryObjectStore,
    who: &Actor,
    req: CreateUploadRequest,
) -> String {
    let plaintext_size = req.size_bytes;
    let intent = service.create_upload(who, req).await.unwrap();
    objects.override_object_size(&intent.object_key, plaintext_size + 16);
    let etags = vec![PartEtag {
        part_number: 1,
        etag: "etag-1".to_owned(),
    }];
    service
        .complete_upload(who, &intent.upload_id, &etags)
        .await
        .unwrap()
        .file_id
}

#[tokio::test]
async fn upload_download_and_dedup_use_file_reference_not_bytes() {
    let (service, repo, _) = fixture();
    let teacher = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let size = 8 * 1024 * 1024 + 3;
    let file_id = finish_upload(
        &service,
        &teacher,
        request("unit1.pdf", &hash('a'), size, "change-1"),
        2,
    )
    .await;

    let link = service
        .download_url(&teacher, &file_id, None, None)
        .await
        .unwrap();
    assert!(link.file.is_well_formed());
    assert_eq!(link.file.size_bytes, size);
    assert!(link.url.starts_with("https://silo.invalid/"));

    // 同一内容哈希直接返回 FileRef，不产生新的上传意图。
    let instant = service
        .create_upload(
            &teacher,
            request("unit1-copy.pdf", &hash('a'), size, "change-2"),
        )
        .await
        .unwrap();
    assert_eq!(instant.instant_file.unwrap().file_id, file_id);
    assert!(instant.upload_id.is_empty());

    let nodes = service
        .list_nodes(&teacher, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(nodes.len(), 2);
    assert!(nodes.iter().all(|n| n.file.is_some()));
    assert_eq!(repo.event_count(), 3); // FileUploaded + FileVersionCreated + 秒传 FileUploaded
    assert!(repo.audit_count() >= 3);
}

#[tokio::test]
async fn idempotent_replay_and_cancel_semantics() {
    let (service, _, _) = fixture();
    let student = actor(ActorRole::Student, "student-1", "school-1");
    let req = request("homework.pdf", &hash('b'), 128, "change-1");
    let first = service.create_upload(&student, req.clone()).await.unwrap();
    let replay = service.create_upload(&student, req).await.unwrap();
    assert_eq!(first.upload_id, replay.upload_id);
    assert!(replay.duplicate);

    service
        .cancel_upload(&student, &first.upload_id)
        .await
        .unwrap();
    // 重复取消幂等。
    service
        .cancel_upload(&student, &first.upload_id)
        .await
        .unwrap();
    let err = service
        .presign_parts(&student, &first.upload_id)
        .await
        .unwrap_err();
    assert_eq!(err, NetError::UploadConflict);
    let err = service
        .complete_upload(&student, &first.upload_id, &[])
        .await
        .unwrap_err();
    assert_eq!(err, NetError::UploadConflict);
}

#[tokio::test]
async fn hash_size_quota_and_tenant_guards() {
    let (service, _, objects) = fixture();
    let student = actor(ActorRole::Student, "student-1", "school-1");
    let outsider = actor(ActorRole::Student, "student-2", "school-2");
    let oversized = service
        .create_upload(
            &student,
            request("huge.bin", &hash('c'), 3 * 1024 * 1024 * 1024, "change-big"),
        )
        .await;
    assert_eq!(oversized.unwrap_err(), NetError::QuotaExceeded);

    let intent = service
        .create_upload(&student, request("s.pdf", &hash('d'), 10, "change-1"))
        .await
        .unwrap();
    // 不同学校的主体不能读取或续传其他学校的上传任务。
    let err = service
        .presign_parts(&outsider, &intent.upload_id)
        .await
        .unwrap_err();
    assert_eq!(err, NetError::ScopeDenied);
    let err = service
        .complete_upload(&outsider, &intent.upload_id, &[])
        .await
        .unwrap_err();
    assert_eq!(err, NetError::ScopeDenied);

    objects.override_object_hash(&intent.object_key, &hash('e'));
    let etags = [PartEtag {
        part_number: 1,
        etag: "etag-1".to_owned(),
    }];
    let err = service
        .complete_upload(&student, &intent.upload_id, &etags)
        .await
        .unwrap_err();
    assert_eq!(err, NetError::ContentHashMismatch);
}

#[tokio::test]
async fn share_capability_can_be_revoked_immediately() {
    let (service, _, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let reader = actor(ActorRole::Student, "student-1", "school-1");
    let file_id = finish_upload(
        &service,
        &owner,
        request("grade.pdf", &hash('f'), 32, "change-1"),
        1,
    )
    .await;

    assert_eq!(
        service
            .download_url(&reader, &file_id, None, None)
            .await
            .unwrap_err(),
        NetError::Forbidden
    );
    let share = service
        .create_share(
            &owner,
            ShareRequest {
                file_id: file_id.clone(),
                permission: Capability::Viewer,
                ttl_seconds: Some(600),
            },
            "owner-token",
        )
        .await
        .unwrap();
    assert!(service
        .download_url(&reader, &file_id, Some(&share.capability_token), None)
        .await
        .is_ok());

    service
        .revoke_share(&owner, &share.jti, "owner-token")
        .await
        .unwrap();
    assert_eq!(
        service
            .download_url(&reader, &file_id, Some(&share.capability_token), None)
            .await
            .unwrap_err(),
        NetError::CapabilityExpired
    );
}

#[tokio::test]
async fn capability_only_download_checks_revocation_and_resource_binding() {
    let (service, _, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let file_id = finish_upload(
        &service,
        &owner,
        request("board.drn", &hash('c'), 32, "change-cap"),
        1,
    )
    .await;
    let share = service
        .create_share(
            &owner,
            ShareRequest {
                file_id: file_id.clone(),
                permission: Capability::Viewer,
                ttl_seconds: Some(600),
            },
            "owner-token",
        )
        .await
        .unwrap();

    // 仅凭能力卡券签发下载链接（无 Bearer actor）；FileRef 携带 jti 与 content_hash。
    let link = service
        .download_url_by_capability(&share.capability_token, &file_id)
        .await
        .unwrap();
    assert_eq!(link.file.file_id, file_id);
    assert_eq!(link.file.content_hash, hash('c'));
    assert_eq!(
        link.file.capability_jti.as_deref(),
        Some(share.jti.as_str())
    );
    assert!(link.encryption.is_none());

    // 资源不匹配（拿 A 文件卡券请求 B 文件）拒绝。
    assert!(service
        .download_url_by_capability(&share.capability_token, "other-file")
        .await
        .is_err());

    // 撤销后即时失效。
    service
        .revoke_share(&owner, &share.jti, "owner-token")
        .await
        .unwrap();
    assert_eq!(
        service
            .download_url_by_capability(&share.capability_token, &file_id)
            .await
            .unwrap_err(),
        NetError::CapabilityExpired
    );
}

#[tokio::test]
async fn node_tree_rename_move_delete_restore_and_conflict() {
    let (service, _, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let dir = service
        .mutate_node(
            &owner,
            "",
            NodeMutation {
                action: NodeAction::CreateDir,
                name: Some("class-1".to_owned()),
                parent_id: None,
            },
        )
        .await
        .unwrap();
    let conflict = service
        .mutate_node(
            &owner,
            "",
            NodeMutation {
                action: NodeAction::CreateDir,
                name: Some("class-1".to_owned()),
                parent_id: None,
            },
        )
        .await;
    assert_eq!(conflict.unwrap_err(), NetError::NameConflict);

    let renamed = service
        .mutate_node(
            &owner,
            &dir.id,
            NodeMutation {
                action: NodeAction::Rename,
                name: Some("class-2".to_owned()),
                parent_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.name, "class-2");

    service.delete_node(&owner, &dir.id).await.unwrap();
    let hidden = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert!(hidden.is_empty());
    service.restore_node(&owner, &dir.id).await.unwrap();
    let restored = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(restored.len(), 1);

    let file_id = finish_upload(
        &service,
        &owner,
        netdisk_ports::CreateUploadRequest {
            parent_id: Some(dir.id.clone()),
            ..request("a.pdf", &hash('1'), 8, "change-file")
        },
        1,
    )
    .await;
    let nodes = service
        .list_nodes(&owner, Some(&dir.id), false, 50, 0)
        .await
        .unwrap();
    let file_node = nodes
        .iter()
        .find(|n| n.file.as_ref().is_some_and(|f| f.file_id == file_id))
        .expect("上传后应生成文件节点");
    let other = actor(ActorRole::Student, "student-2", "school-1");
    assert_eq!(
        service
            .delete_node(&other, &file_node.id)
            .await
            .unwrap_err(),
        NetError::Forbidden
    );
}

#[tokio::test]
async fn version_chain_lists_activates_and_downloads_specific_version() {
    let (service, repo, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let v1 = finish_upload(
        &service,
        &owner,
        request("contract.pdf", &hash('a'), 16, "change-v1"),
        1,
    )
    .await;

    let mut req = request("contract.pdf", &hash('b'), 24, "change-v2");
    req.version_of = Some(v1.clone());
    let v2 = finish_upload(&service, &owner, req, 1).await;
    assert_ne!(v1, v2);

    let versions = service.list_versions(&owner, &v2).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0].version, 1);
    assert_eq!(versions[0].content_hash, hash('a'));
    assert_eq!(versions[1].version, 2);
    assert_eq!(versions[1].file_id, v2);
    assert_eq!(versions[1].s3_version_id.as_deref(), Some("v-1"));

    // 文件树节点自动指向最新版本。
    let nodes = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].file.as_ref().unwrap().file_id, v2);

    // 按版本号下载旧内容：仍走预签名，不经 axum 传字节。
    let old = service
        .download_url(&owner, &v2, None, Some(1))
        .await
        .unwrap();
    assert_eq!(old.file.content_hash, hash('a'));
    assert_eq!(old.file.version_id.as_deref(), Some("v1"));

    // 激活历史版本后节点切回 v1，再切回 v2。
    let activated = service.activate_version(&owner, &v2, 1).await.unwrap();
    assert_eq!(activated.content_hash, hash('a'));
    let nodes = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(nodes[0].file.as_ref().unwrap().file_id, v1);

    service.activate_version(&owner, &v1, 2).await.unwrap();
    let nodes = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(nodes[0].file.as_ref().unwrap().file_id, v2);

    // 跨校主体查不到版本链（仓储层强制 school_id 过滤，不泄露存在性）。
    let outsider = actor(ActorRole::Teacher, "teacher-2", "school-2");
    assert_eq!(
        service.list_versions(&outsider, &v2).await.unwrap_err(),
        NetError::NotFound
    );
    assert!(repo.event_count() >= 4);
}

#[tokio::test]
async fn instant_upload_can_extend_version_chain_without_storing_bytes_twice() {
    let (service, _, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let v1 = finish_upload(
        &service,
        &owner,
        request("same.pdf", &hash('c'), 8, "change-v1"),
        1,
    )
    .await;

    // 同一哈希命中秒传：对象存储的 HEAD 状态仍只有一份，但版本链增加一层。
    let mut req = request("same.pdf", &hash('c'), 8, "change-v2");
    req.version_of = Some(v1);
    let instant = service.create_upload(&owner, req).await.unwrap();
    assert_eq!(instant.instant_file.unwrap().content_hash, hash('c'));
    let file_id = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap()[0]
        .file
        .as_ref()
        .unwrap()
        .file_id
        .clone();
    let versions = service.list_versions(&owner, &file_id).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[1].version, 2);
    assert_eq!(versions[1].content_hash, hash('c'));
    assert_eq!(versions[0].file_id, versions[1].file_id);
}

#[tokio::test]
async fn l3_plus_uses_independent_keys_dual_review_and_blocks_share() {
    use drafftink_contracts::Capability;
    use netdisk_ports::{Sensitivity, ShareRequest};

    let (service, _, objects) = fixture();
    let key_dir = std::env::temp_dir().join(format!("netdisk-core-l3-{}", uuid::Uuid::new_v4()));
    let keys = Arc::new(netdisk_crypto::DriveKeyRing::open(key_dir).unwrap());
    let service = service.with_encryption(keys);

    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let reviewer = actor(ActorRole::Teacher, "reviewer-1", "school-1");
    let mut req = request("grade.pdf", &hash('9'), 16, "change-l3");
    req.sensitivity = Sensitivity::L3;
    let intent = service.create_upload(&owner, req).await.unwrap();
    let grant = intent.encryption.clone().expect("L3 必须返回加密授权");
    assert!(!grant.dek_b64.is_empty());
    assert!(!grant.nonce_b64.is_empty());
    objects.override_object_size(&intent.object_key, 16 + 16);

    let parts = service
        .presign_parts(&owner, &intent.upload_id)
        .await
        .unwrap();
    let etags: Vec<PartEtag> = parts
        .into_iter()
        .map(|p| PartEtag {
            part_number: p.part_number,
            etag: "etag".to_owned(),
        })
        .collect();
    let file = service
        .complete_upload(&owner, &intent.upload_id, &etags)
        .await
        .unwrap();
    let nodes = service
        .list_nodes(&owner, None, false, 50, 0)
        .await
        .unwrap();
    assert_eq!(nodes[0].sensitivity, Sensitivity::L3);

    // 无复核人拒绝；有独立复核人时可拿到同一份 DEK 授权。
    assert_eq!(
        service
            .download_url(&owner, &file.file_id, None, None)
            .await
            .unwrap_err(),
        NetError::Forbidden
    );
    let link = service
        .download_url_with_review(&owner, &file.file_id, None, None, Some(&reviewer))
        .await
        .unwrap();
    let opened = link.encryption.expect("L3 下载必须返回解密授权");
    assert_eq!(opened.dek_b64, grant.dek_b64);
    assert_eq!(link.reviewer_id.as_deref(), Some("reviewer-1"));

    // L3+ 禁止分享卡券，L4 禁止学生上传。
    let err = service
        .create_share(
            &owner,
            ShareRequest {
                file_id: file.file_id.clone(),
                permission: Capability::Viewer,
                ttl_seconds: None,
            },
            "owner-token",
        )
        .await
        .unwrap_err();
    assert_eq!(err, NetError::Forbidden);
    let student = actor(ActorRole::Student, "student-1", "school-1");
    let mut l4 = request("health.pdf", &hash('8'), 8, "change-l4");
    l4.sensitivity = Sensitivity::L4;
    assert_eq!(
        service.create_upload(&student, l4).await.unwrap_err(),
        NetError::Forbidden
    );

    // 敏感信息不进事件正文。
    let events = service.events(&owner, None, 50).await.unwrap();
    for event in events.events {
        let json = serde_json::to_string(&event).unwrap().to_ascii_lowercase();
        assert!(!json.contains("grade.pdf"), "事件正文泄露文件名");
        assert!(!json.contains(&grant.dek_b64));
    }
}

#[tokio::test]
async fn quota_view_reports_real_usage_and_reserves_in_flight_uploads() {
    let (service, _, _) = fixture();
    let student = actor(ActorRole::Student, "student-1", "school-1");
    let other = actor(ActorRole::Student, "student-2", "school-1");
    let quota = 2 * 1024 * 1024 * 1024;
    let reserved_size = 100 * 1024 * 1024;

    let initial = service.quota(&student).await.unwrap();
    assert_eq!(initial.quota_bytes, quota);
    assert_eq!(initial.used_bytes, 0);
    assert_eq!(initial.reserved_bytes, 0);
    assert_eq!(initial.available_bytes, quota);
    assert_eq!(initial.file_count, 0);
    assert_eq!(initial.pending_upload_count, 0);

    finish_upload(
        &service,
        &student,
        request("done.pdf", &hash('a'), 10, "change-done"),
        1,
    )
    .await;
    let after_done = service.quota(&student).await.unwrap();
    assert_eq!(after_done.used_bytes, 10);
    assert_eq!(after_done.reserved_bytes, 0);
    assert_eq!(after_done.available_bytes, quota - 10);
    assert_eq!(after_done.file_count, 1);

    // 发起未完成上传：在途字节必须计入预留，后续上传不能同时通过预检。
    let in_flight = service
        .create_upload(
            &student,
            request("pending.bin", &hash('b'), reserved_size, "change-pending"),
        )
        .await
        .unwrap();
    let with_reservation = service.quota(&student).await.unwrap();
    assert_eq!(with_reservation.used_bytes, 10);
    assert_eq!(with_reservation.reserved_bytes, reserved_size);
    assert_eq!(with_reservation.available_bytes, quota - 10 - reserved_size);
    assert_eq!(with_reservation.pending_upload_count, 1);

    let blocked = service
        .create_upload(
            &student,
            request("too-big.bin", &hash('c'), quota, "change-blocked"),
        )
        .await;
    assert_eq!(blocked.unwrap_err(), NetError::QuotaExceeded);

    // 取消后预留立即释放，只有真实占用保留。
    service
        .cancel_upload(&student, &in_flight.upload_id)
        .await
        .unwrap();
    let after_cancel = service.quota(&student).await.unwrap();
    assert_eq!(after_cancel.reserved_bytes, 0);
    assert_eq!(after_cancel.pending_upload_count, 0);
    assert_eq!(after_cancel.available_bytes, quota - 10);

    // 秒传复用已有对象，不产生新的字节占用，也不应被自身配额挡住。
    let instant = service
        .create_upload(
            &student,
            request("copy.pdf", &hash('a'), 10, "change-instant"),
        )
        .await
        .unwrap();
    assert!(instant.instant_file.is_some());
    let after_instant = service.quota(&student).await.unwrap();
    assert_eq!(after_instant.used_bytes, 10);
    assert_eq!(after_instant.reserved_bytes, 0);
    assert_eq!(after_instant.available_bytes, quota - 10);

    // 配额只反映当前主体，跨主体与跨校都不串数据。
    let another = service.quota(&other).await.unwrap();
    assert_eq!(another.used_bytes, 0);
    assert_eq!(another.owner_id, "student-2");
    assert_eq!(another.school_id, "school-1");
}

#[tokio::test]
async fn purge_frees_objects_and_quota_but_keeps_shared_refs() {
    let (service, _, objects) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let sharer = actor(ActorRole::Teacher, "teacher-2", "school-1");

    let intent = service
        .create_upload(&owner, request("unit.pdf", &hash('a'), 1024, "change-1"))
        .await
        .unwrap();
    let object_key = intent.object_key.clone();
    let parts = service
        .presign_parts(&owner, &intent.upload_id)
        .await
        .unwrap();
    let etags: Vec<PartEtag> = parts
        .iter()
        .map(|p| PartEtag {
            part_number: p.part_number,
            etag: format!("etag-{}", p.part_number),
        })
        .collect();
    service
        .complete_upload(&owner, &intent.upload_id, &etags)
        .await
        .unwrap();

    // 另一主体秒传同一对象：ref_count 变 2，对象共享。
    let instant = service
        .create_upload(&sharer, request("copy.pdf", &hash('a'), 1024, "change-2"))
        .await
        .unwrap();
    assert!(instant.instant_file.is_some());
    let sharer_nodes = service
        .list_nodes(&sharer, None, true, 10, 0)
        .await
        .unwrap();
    assert_eq!(sharer_nodes.len(), 1);

    // sharer purge 自己的引用：对象与 owner 的占用都保留。
    let report = service
        .purge_node(&sharer, &sharer_nodes[0].id)
        .await
        .unwrap();
    assert_eq!(report.purged_nodes, 1);
    assert_eq!(report.deleted_objects, 0);
    assert!(objects.object_exists(&object_key));
    let owner_quota = service.quota(&owner).await.unwrap();
    assert_eq!(owner_quota.used_bytes, 1024);
    assert_eq!(owner_quota.file_count, 1);

    // owner purge 最后一个引用：对象删除、元数据清理、配额释放。
    let owner_nodes = service.list_nodes(&owner, None, true, 10, 0).await.unwrap();
    assert_eq!(owner_nodes.len(), 1);
    let report = service
        .purge_node(&owner, &owner_nodes[0].id)
        .await
        .unwrap();
    assert_eq!(report.purged_nodes, 1);
    assert_eq!(report.deleted_objects, 1);
    assert_eq!(report.freed_bytes, 1024);
    assert!(!objects.object_exists(&object_key));
    let owner_quota = service.quota(&owner).await.unwrap();
    assert_eq!(owner_quota.used_bytes, 0);
    assert_eq!(owner_quota.file_count, 0);

    // 已删除的节点不能再 purge。
    let err = service
        .purge_node(&owner, &owner_nodes[0].id)
        .await
        .unwrap_err();
    assert_eq!(err, NetError::NotFound);
}

#[tokio::test]
async fn purge_dir_removes_subtree_and_expired_trash_only() {
    let (service, _, _) = fixture();
    let owner = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let outsider = actor(ActorRole::Teacher, "teacher-2", "school-1");
    let foreign = actor(ActorRole::Student, "student-1", "school-2");

    let dir1 = service
        .mutate_node(
            &owner,
            "",
            NodeMutation {
                action: NodeAction::CreateDir,
                name: Some("dir1".to_owned()),
                parent_id: None,
            },
        )
        .await
        .unwrap();
    let mut req1 = request("a.pdf", &hash('a'), 100, "change-1");
    req1.parent_id = Some(dir1.id.clone());
    finish_upload(&service, &owner, req1, 1).await;
    let dir2 = service
        .mutate_node(
            &owner,
            &dir1.id,
            NodeMutation {
                action: NodeAction::CreateDir,
                name: Some("dir2".to_owned()),
                parent_id: Some(dir1.id.clone()),
            },
        )
        .await
        .unwrap();
    let mut req2 = request("b.pdf", &hash('b'), 200, "change-2");
    req2.parent_id = Some(dir2.id.clone());
    finish_upload(&service, &owner, req2, 1).await;

    // 同校非 owner 不能 purge。
    let err = service.purge_node(&outsider, &dir1.id).await.unwrap_err();
    assert_eq!(err, NetError::Forbidden);
    // 跨校主体看到的是 NotFound，不泄露节点存在性。
    let err = service.purge_node(&foreign, &dir1.id).await.unwrap_err();
    assert_eq!(err, NetError::NotFound);

    // 进入回收站；保留期未到时不清理。
    service.delete_node(&owner, &dir1.id).await.unwrap();
    let early = service
        .purge_expired_trash(chrono::Utc::now() - chrono::Duration::seconds(10))
        .await
        .unwrap();
    assert_eq!(early.purged_nodes, 0);
    let quota = service.quota(&owner).await.unwrap();
    assert_eq!(quota.used_bytes, 300);

    // 超过 30 天保留期：整棵子树彻底删除，对象字节与配额一并释放。
    let late = service
        .purge_expired_trash(chrono::Utc::now() + chrono::Duration::seconds(30 * 24 * 3600 + 60))
        .await
        .unwrap();
    // dir1 + a.pdf + dir2 + b.pdf
    assert_eq!(late.purged_nodes, 4);
    assert_eq!(late.deleted_objects, 2);
    assert_eq!(late.freed_bytes, 300);
    let quota = service.quota(&owner).await.unwrap();
    assert_eq!(quota.used_bytes, 0);
    assert_eq!(quota.file_count, 0);
    let nodes = service.list_nodes(&owner, None, true, 50, 0).await.unwrap();
    assert!(nodes.is_empty());
    // 两个对象都不在存储里了：重新列出节点即可确认，同时对象 key 无法再次 head。
    let intent = service
        .create_upload(&owner, request("probe.pdf", &hash('a'), 100, "change-3"))
        .await
        .unwrap();
    let parts = service
        .presign_parts(&owner, &intent.upload_id)
        .await
        .unwrap();
    let etags: Vec<PartEtag> = parts
        .iter()
        .map(|p| PartEtag {
            part_number: p.part_number,
            etag: format!("etag-{}", p.part_number),
        })
        .collect();
    service
        .complete_upload(&owner, &intent.upload_id, &etags)
        .await
        .unwrap();
}

#[tokio::test]
async fn search_respects_visibility_and_hides_l3() {
    let (service, _, objects) = fixture();
    let key_dir =
        std::env::temp_dir().join(format!("netdisk-core-search-{}", uuid::Uuid::new_v4()));
    let keys = Arc::new(netdisk_crypto::DriveKeyRing::open(key_dir).unwrap());
    let service = service.with_encryption(keys);

    let teacher1 = actor(ActorRole::Teacher, "teacher-1", "school-1");
    let teacher2 = actor(ActorRole::Teacher, "teacher-2", "school-1");
    let student = actor(ActorRole::Student, "student-1", "school-1");

    finish_upload(
        &service,
        &teacher1,
        request("math-notes.pdf", &hash('a'), 100, "change-1"),
        1,
    )
    .await;
    finish_upload(
        &service,
        &teacher2,
        request("english-essay.pdf", &hash('b'), 100, "change-2"),
        1,
    )
    .await;
    // L3+ 不进搜索结果。
    let mut l3 = request("grade-report.pdf", &hash('9'), 16, "change-3");
    l3.sensitivity = netdisk_ports::Sensitivity::L3;
    finish_l3_upload(&service, &objects, &teacher1, l3).await;
    // 名称含 % 的文件验证通配符转义。
    finish_upload(
        &service,
        &teacher1,
        request("50%off.pdf", &hash('c'), 50, "change-4"),
        1,
    )
    .await;

    // 空查询返回空，不倒出全库。
    assert!(service
        .search_nodes(&teacher1, "", 50)
        .await
        .unwrap()
        .is_empty());
    assert!(service
        .search_nodes(&teacher1, "   ", 50)
        .await
        .unwrap()
        .is_empty());

    // 自己的 L1 文件可搜到，大小写不敏感；L3 被排除。
    let hits = service.search_nodes(&teacher1, "pdf", 50).await.unwrap();
    let mut names: Vec<&str> = hits.iter().map(|n| n.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["50%off.pdf", "math-notes.pdf"]);

    let hits = service.search_nodes(&teacher1, "MATH", 50).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "math-notes.pdf");

    // 通配符不注入：% 作为字面量匹配。
    let hits = service.search_nodes(&teacher1, "%", 50).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].name, "50%off.pdf");

    // 他人文件不可见；目录名不参与。
    assert!(service
        .search_nodes(&teacher1, "english", 50)
        .await
        .unwrap()
        .is_empty());
    assert!(service
        .search_nodes(&student, "pdf", 50)
        .await
        .unwrap()
        .is_empty());

    // 回收站中的文件不返回。
    let nodes = service
        .list_nodes(&teacher1, None, false, 50, 0)
        .await
        .unwrap();
    let target = nodes.iter().find(|n| n.name == "math-notes.pdf").unwrap();
    service.delete_node(&teacher1, &target.id).await.unwrap();
    assert!(service
        .search_nodes(&teacher1, "math-notes", 50)
        .await
        .unwrap()
        .is_empty());
}
