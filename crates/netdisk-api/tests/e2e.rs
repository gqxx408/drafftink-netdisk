//! 真实栈端到端集成测试：真实 PostgreSQL + Silo(S3) + Redis + 独立 HTTP drafftink-id。
//!
//! 与进程内内存适配器测试不同，本文件直接对真实 Silo 发预签名 PUT/GET、
//! 对真实 PostgreSQL 读写元数据与版本链、对真实 Redis 验证幂等与限流，
//! 并通过真实 `drafftink-id` 的 HTTP JWKS / token / 卡券撤销接口验签。
//!
//! 默认 ignored（CI 不依赖外部服务）。本地运行：
//! ```bash
//! export E2E_DATABASE_URL='postgres://...'
//! export E2E_REDIS_URL='redis://127.0.0.1:6379/0'
//! export E2E_SILO_ENDPOINT_HOST='http://127.0.0.1:9000'
//! export E2E_SILO_BUCKET='drafftink'
//! export E2E_SILO_ACCESS_KEY='...'
//! export E2E_SILO_SECRET_KEY='...'
//! cargo test -p netdisk-api --test e2e --release -- --ignored --nocapture
//! ```

use std::{path::PathBuf, sync::Arc, time::Duration};

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use drafftink_contracts::{Actor, ActorRole, Scope};
use drafftink_id::{api, store::hash_password, KeyRing, SqliteStore, TokenService, UserRecord};
use netdisk_api::{build_router, Config, RateLimits};
use netdisk_ports::{error::NetError, ObjectStore};
use netdisk_storage_s3::{S3ObjectStore, SignConfig};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, ETAG, RETRY_AFTER},
    Client, Method, StatusCode,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use uuid::Uuid;

fn env_required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("缺少环境变量 {name}；见文件头说明"))
}

fn temp_dir(prefix: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&path).unwrap();
    path
}

struct E2e {
    client: Client,
    base_url: String,
    objects: S3ObjectStore,
    teacher: String,
    reviewer: String,
    other_school: String,
}

struct E2eId {
    base_url: String,
    service_token: String,
}

/// 进程内起真实身份服务（真实 RS256 密钥环、SQLite 用户库、HTTP JWKS 与卡券撤销端点）。
async fn start_id_service(run_tag: &str) -> E2eId {
    let audiences = vec!["drive".to_owned(), "im".to_owned()];
    let tokens = Arc::new(TokenService::new(
        Arc::new(KeyRing::open(temp_dir("netdisk-e2e-id")).unwrap()),
        "drafftink-id".into(),
        900,
        3600,
        audiences.clone(),
    ));
    let store = Arc::new(SqliteStore::open(":memory:").unwrap());
    let users = [
        ("teacher", ActorRole::Teacher, "school-1", "teacher"),
        ("reviewer", ActorRole::Teacher, "school-1", "reviewer"),
        ("student", ActorRole::Student, "school-1", "student"),
        ("admin", ActorRole::SchoolAdmin, "school-1", "admin"),
        ("other-teacher", ActorRole::Teacher, "school-2", "other"),
    ];
    for (username, role, school, suffix) in users {
        let id = format!("e2e-{suffix}-{run_tag}");
        let actor = Actor::new(id.clone(), role, Scope::new(school));
        store
            .upsert_user(&UserRecord {
                id,
                username: username.to_owned(),
                password_hash: hash_password("e2e-pass").unwrap(),
                actor,
            })
            .unwrap();
    }
    let config = Arc::new(drafftink_id::Config {
        bind: "127.0.0.1:0".into(),
        db_path: PathBuf::from(":memory:"),
        key_dir: PathBuf::from(":memory:"),
        issuer: "drafftink-id".into(),
        access_ttl_secs: 900,
        capability_ttl_secs: 3600,
        allowed_audiences: audiences,
    });
    let app = api::router(api::AppState {
        store,
        tokens: tokens.clone(),
        config,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let base_url = format!("http://{addr}");
    let client = Client::new();
    let login: Value = client
        .post(format!("{base_url}/api/id/token"))
        .json(&json!({"username":"admin","password":"e2e-pass","audience":"drive"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let service_token = login["accessToken"].as_str().unwrap().to_owned();
    E2eId {
        base_url,
        service_token,
    }
}

fn sign_config() -> SignConfig {
    let endpoint = env_required("E2E_SILO_ENDPOINT_HOST");
    SignConfig {
        endpoint_host: endpoint.clone(),
        public_host: Some(std::env::var("E2E_SILO_PUBLIC_ENDPOINT_HOST").unwrap_or(endpoint)),
        bucket: env_required("E2E_SILO_BUCKET"),
        region: std::env::var("E2E_SILO_REGION").unwrap_or_else(|_| "us-east-1".into()),
        access_key: env_required("E2E_SILO_ACCESS_KEY"),
        secret_key: env_required("E2E_SILO_SECRET_KEY"),
    }
}

fn config_for(id: &E2eId, other_subject_limit: Option<u64>) -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        database_url: env_required("E2E_DATABASE_URL"),
        id_base_url: id.base_url.clone(),
        id_service_token: Some(id.service_token.clone()),
        issuer: "drafftink-id".into(),
        audience: "drive".into(),
        drive_key_dir: temp_dir("netdisk-e2e-keys"),
        silo: sign_config(),
        redis_url: Some(env_required("E2E_REDIS_URL")),
        idempotency_secs: 3600,
        trash_retention_days: 30,
        limits: RateLimits {
            fail_closed: true,
            other: (other_subject_limit.unwrap_or(240), 240),
            ..RateLimits::default()
        },
        migrate_on_start: true,
    }
}

async fn start_drive(config: &Config) -> String {
    let app = build_router(config).await.expect("真实栈组装失败");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{addr}")
}

async fn setup(run_tag: &str, other_subject_limit: Option<u64>) -> E2e {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .try_init();
    let id = start_id_service(run_tag).await;
    let config = config_for(&id, other_subject_limit);
    let objects = S3ObjectStore::new(config.silo.clone()).unwrap();
    let base_url = start_drive(&config).await;
    let id_base_url = id.base_url.clone();
    let client = Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap();
    E2e {
        teacher: login(&client, &id_base_url, "teacher").await,
        reviewer: login(&client, &id_base_url, "reviewer").await,
        other_school: login(&client, &id_base_url, "other-teacher").await,
        client,
        base_url,
        objects,
    }
}

async fn login(client: &Client, id_base_url: &str, username: &str) -> String {
    let response = client
        .post(format!("{id_base_url}/api/id/token"))
        .json(&json!({"username":username,"password":"e2e-pass","audience":"drive"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "ID 登录失败: {username}");
    let body: Value = response.json().await.unwrap();
    body["accessToken"].as_str().unwrap().to_owned()
}

async fn api(
    e: &E2e,
    method: Method,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value, HeaderMap) {
    let mut req = e.client.request(method, format!("{}{}", e.base_url, path));
    if let Some(token) = bearer {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    if let Some(body) = body {
        req = req.json(&body);
    }
    let response = req.send().await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    (status, value, headers)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn unique_name(prefix: &str, run_tag: &str) -> String {
    format!("e2e-{prefix}-{run_tag}.bin")
}

struct UploadResult {
    file_id: String,
    content_hash: String,
    instant: bool,
}

/// 完整走真实预签名 multipart：申请意图 → 逐片 PUT 到真实 Silo → complete。
#[allow(clippy::too_many_arguments)]
async fn upload(
    e: &E2e,
    name: &str,
    bytes: &[u8],
    sensitivity: &str,
    version_of: Option<&str>,
    bearer: &str,
    device_id: &str,
    change_id: &str,
) -> UploadResult {
    let hash = sha256_hex(bytes);
    let mut req = json!({
        "name": name,
        "sizeBytes": bytes.len(),
        "mime": "application/octet-stream",
        "contentHash": hash,
        "deviceId": device_id,
        "changeId": change_id,
        "sensitivity": sensitivity,
    });
    if let Some(version_of) = version_of {
        req["versionOf"] = json!(version_of);
    }
    let (status, intent, _) = api(
        e,
        Method::POST,
        "/api/drive/uploads",
        Some(bearer),
        Some(req),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "申请上传失败: {intent}");
    if let Some(file) = intent["instantFile"].as_object() {
        return UploadResult {
            file_id: file["fileId"].as_str().unwrap().to_owned(),
            content_hash: hash,
            instant: true,
        };
    }
    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();
    let part_size = intent["partSize"].as_u64().unwrap() as usize;
    let part_count = intent["partCount"].as_u64().unwrap() as usize;
    let (status, parts, _) = api(
        e,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(bearer),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "获取预签名分片失败: {parts}");
    let parts = parts.as_array().unwrap().clone();
    assert_eq!(parts.len(), part_count);

    let mut etags = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let offset = index * part_size;
        let len = part_size.min(bytes.len().saturating_sub(offset));
        let chunk = &bytes[offset..offset + len];
        let mut put = e
            .client
            .put(part["url"].as_str().unwrap())
            .body(chunk.to_vec());
        for header in part["headers"].as_array().unwrap() {
            let name = HeaderName::from_bytes(header["name"].as_str().unwrap().as_bytes()).unwrap();
            let value = HeaderValue::from_str(header["value"].as_str().unwrap()).unwrap();
            put = put.header(name, value);
        }
        let response = put.send().await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "预签名 PUT 分片 {} 失败: {}",
            part["partNumber"],
            response.text().await.unwrap_or_default()
        );
        let etag = response
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .trim_matches('"')
            .to_owned();
        assert!(!etag.is_empty(), "Silo 未返回 ETag");
        etags.push(json!({"partNumber": part["partNumber"], "etag": etag}));
    }
    let (status, completed, _) = api(
        e,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(bearer),
        Some(json!({"parts": etags})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "完成上传失败: {completed}");
    UploadResult {
        file_id: completed["fileId"].as_str().unwrap().to_owned(),
        content_hash: hash,
        instant: false,
    }
}

async fn download(
    e: &E2e,
    file_id: &str,
    bearer: Option<&str>,
    reviewer: Option<&str>,
    version: Option<i64>,
    capability: Option<&str>,
) -> (StatusCode, Vec<u8>, Value) {
    let mut query = Vec::new();
    if let Some(version) = version {
        query.push(format!("version={version}"));
    }
    if let Some(capability) = capability {
        query.push(format!("capability={capability}"));
    }
    let path = if bearer.is_none() && capability.is_some() {
        format!(
            "/api/drive/files/{file_id}/share-download?{}",
            query.join("&")
        )
    } else {
        format!(
            "/api/drive/files/{file_id}/download-url{}",
            if query.is_empty() {
                String::new()
            } else {
                format!("?{}", query.join("&"))
            }
        )
    };
    let mut req = e.client.get(format!("{}{}", e.base_url, path));
    if let Some(bearer) = bearer {
        req = req.header(AUTHORIZATION, format!("Bearer {bearer}"));
    }
    if let Some(reviewer) = reviewer {
        req = req.header("x-drafftink-reviewer", format!("Bearer {reviewer}"));
    }
    let response = req.send().await.unwrap();
    let status = response.status();
    let link: Value = response.json().await.unwrap_or(Value::Null);
    if status != StatusCode::OK {
        return (status, Vec::new(), link);
    }
    let bytes = e
        .client
        .get(link["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap()
        .to_vec();
    (status, bytes, link)
}

fn aes_gcm_encrypt(grant: &Value, plaintext: &[u8]) -> Vec<u8> {
    let key = BASE64.decode(grant["dekB64"].as_str().unwrap()).unwrap();
    let nonce = BASE64.decode(grant["nonceB64"].as_str().unwrap()).unwrap();
    let aad = grant["aad"].as_str().unwrap();
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    cipher
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: aad.as_bytes(),
            },
        )
        .unwrap()
}

fn aes_gcm_decrypt(grant: &Value, ciphertext: &[u8]) -> Vec<u8> {
    let key = BASE64.decode(grant["dekB64"].as_str().unwrap()).unwrap();
    let nonce = BASE64.decode(grant["nonceB64"].as_str().unwrap()).unwrap();
    let aad = grant["aad"].as_str().unwrap();
    let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
    cipher
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: ciphertext,
                aad: aad.as_bytes(),
            },
        )
        .unwrap()
}

#[tokio::test]
#[ignore = "需要真实 PG/Silo/Redis；见文件头环境变量说明"]
async fn e2e_main_flow_on_real_pg_silo_redis_and_id() {
    let tag = Uuid::new_v4().simple().to_string();
    let e = setup(&tag, None).await;

    // 1. 健康检查与真实身份服务登录
    let (status, health, _) = api(&e, Method::GET, "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");
    let (status, unauth, _) = api(&e, Method::GET, "/api/drive/nodes", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["code"], "E_DRIVE_UNAUTHORIZED");

    // 2. 多分片预签名直传真实 Silo，下载后逐字节比对
    // 内容注入本次 run_tag，避免跨次运行命中历史秒传而跳过真实 Silo 上传。
    let mut v1: Vec<u8> = tag.as_bytes().to_vec();
    v1.extend((0..(9 * 1024 * 1024 - tag.len())).map(|i| (i % 251) as u8));
    let name = unique_name("multipart", &tag);
    let uploaded = upload(
        &e,
        &name,
        &v1,
        "l1",
        None,
        &e.teacher,
        &format!("dev-{tag}"),
        &format!("change-v1-{tag}"),
    )
    .await;
    assert!(!uploaded.instant);
    assert_eq!(uploaded.content_hash, sha256_hex(&v1));

    let (status, downloaded, _) =
        download(&e, &uploaded.file_id, Some(&e.teacher), None, None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(downloaded, v1, "真实 Silo 下载字节与原文不一致");

    // 3. 秒传：同一明文哈希与敏感级，不新增对象
    let instant = upload(
        &e,
        &unique_name("instant", &tag),
        &v1,
        "l1",
        None,
        &e.teacher,
        &format!("dev-{tag}"),
        &format!("change-instant-{tag}"),
    )
    .await;
    assert!(instant.instant, "真实 PG 秒传未命中");
    assert_eq!(instant.file_id, uploaded.file_id);

    // 4. 版本链与按版本下载
    let v2 = format!("second-version-{tag}").into_bytes();
    let v2_uploaded = upload(
        &e,
        &unique_name("v2", &tag),
        &v2,
        "l1",
        Some(&uploaded.file_id),
        &e.teacher,
        &format!("dev-{tag}"),
        &format!("change-v2-{tag}"),
    )
    .await;
    assert_ne!(v2_uploaded.file_id, uploaded.file_id);
    let (status, versions, _) = api(
        &e,
        Method::GET,
        &format!("/api/drive/files/{}/versions", uploaded.file_id),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(versions.as_array().unwrap().len(), 2);
    let (status, old, _) =
        download(&e, &uploaded.file_id, Some(&e.teacher), None, Some(1), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(old, v1, "按版本下载未取回 v1 内容");

    // 5. 真实配额：已用字节 = v1 + v2
    let (status, quota, _) = api(&e, Method::GET, "/api/drive/quota", Some(&e.teacher), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["usedBytes"], (v1.len() + v2.len()) as u64);
    assert_eq!(quota["reservedBytes"], 0);

    // 6. 全库搜索：可见性与跨校隔离
    let (status, hits, _) = api(
        &e,
        Method::GET,
        &format!("/api/drive/search?q={}", urlencoding::encode(&name)),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(hits.as_array().unwrap().iter().any(|n| n["name"] == name));
    let (status, other_hits, _) = api(
        &e,
        Method::GET,
        &format!("/api/drive/search?q={}", urlencoding::encode(&name)),
        Some(&e.other_school),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        other_hits.as_array().unwrap().is_empty(),
        "跨校搜索泄露文件"
    );

    // 7. 真实 ID 卡券签发、匿名深链下载与撤销即时生效
    let (status, share, _) = api(
        &e,
        Method::POST,
        "/api/drive/shares",
        Some(&e.teacher),
        Some(json!({"fileId": uploaded.file_id, "permission": "viewer", "ttlSeconds": 600})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "ID 卡券签发失败: {share}");
    let capability = share["capabilityToken"].as_str().unwrap();
    let jti = share["jti"].as_str().unwrap();
    let (status, shared_bytes, _) =
        download(&e, &uploaded.file_id, None, None, None, Some(capability)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shared_bytes, v1);
    let (status, _, _) = api(
        &e,
        Method::POST,
        &format!("/api/drive/shares/{jti}/revoke"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, revoked) =
        download(&e, &uploaded.file_id, None, None, None, Some(capability)).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "真实 ID 撤销未生效: {revoked:?}"
    );
    assert_eq!(revoked["code"], "E_DRIVE_CAPABILITY_EXPIRED");

    // 8. 回收站 → 恢复 → 永久删除，Silo 真实对象消失且配额释放
    let (status, node, _) = api(&e, Method::GET, "/api/drive/nodes", Some(&e.teacher), None).await;
    assert_eq!(status, StatusCode::OK);
    let owner_nodes: Vec<&Value> = node
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["ownerId"] == format!("e2e-teacher-{tag}"))
        .collect();
    assert!(!owner_nodes.is_empty());
    let target_node = owner_nodes
        .iter()
        .find(|n| n["file"]["fileId"] == uploaded.file_id)
        .or_else(|| {
            owner_nodes
                .iter()
                .find(|n| n["file"]["fileId"] == v2_uploaded.file_id)
        })
        .unwrap();
    let node_id = target_node["id"].as_str().unwrap().to_owned();
    let purged_object_key = target_node["file"]["objectKey"]
        .as_str()
        .unwrap()
        .to_owned();

    let (status, _, _) = api(
        &e,
        Method::DELETE,
        &format!("/api/drive/nodes/{node_id}"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = api(
        &e,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/restore"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = api(
        &e,
        Method::DELETE,
        &format!("/api/drive/nodes/{node_id}"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, report, _) = api(
        &e,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/purge"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "永久删除失败: {report}");
    assert_eq!(report["deletedObjects"], 1);
    assert!(
        matches!(
            e.objects.head_object(&purged_object_key).await,
            Err(NetError::NotFound)
        ),
        "真实 Silo 对象未被删除"
    );

    // 9. 事件正文脱敏
    let (status, events, _) =
        api(&e, Method::GET, "/api/drive/events", Some(&e.teacher), None).await;
    assert_eq!(status, StatusCode::OK);
    let serialized = serde_json::to_string(&events).unwrap().to_ascii_lowercase();
    assert!(
        !serialized.contains(&name.to_ascii_lowercase()),
        "事件正文泄露文件名"
    );
}

#[tokio::test]
#[ignore = "需要真实 PG/Silo/Redis；见文件头环境变量说明"]
async fn e2e_redis_idempotency_and_rate_limit() {
    let tag = Uuid::new_v4().simple().to_string();
    // 给本测试专用主体一个极小的 other 阈值；IP 维度阈值保持默认，不污染其他用例。
    let e = setup(&tag, Some(2)).await;
    let bytes = b"idempotent-payload".to_vec();
    let hash = sha256_hex(&bytes);
    let body = json!({
        "name": unique_name("idempotent", &tag),
        "sizeBytes": bytes.len(),
        "mime": "application/octet-stream",
        "contentHash": hash,
        "deviceId": format!("dev-idem-{tag}"),
        "changeId": format!("change-idem-{tag}"),
        "sensitivity": "l1",
    });
    let (status, first, _) = api(
        &e,
        Method::POST,
        "/api/drive/uploads",
        Some(&e.teacher),
        Some(body.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["duplicate"], false);
    let (status, replay, _) = api(
        &e,
        Method::POST,
        "/api/drive/uploads",
        Some(&e.teacher),
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(replay["duplicate"], true);
    assert_eq!(
        replay["uploadId"], first["uploadId"],
        "Redis/PG 幂等重放未返回同一意图"
    );

    // 同一主体连续请求配额接口，触发 Redis 固定窗口限流
    let mut denied = None;
    for _ in 0..6 {
        let (status, _, headers) =
            api(&e, Method::GET, "/api/drive/quota", Some(&e.teacher), None).await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            denied = Some(
                headers
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_owned(),
            );
            break;
        }
    }
    assert!(denied.is_some(), "真实 Redis 限流未触发 429");
    assert!(!denied.unwrap().is_empty(), "429 缺少 Retry-After");
}

#[tokio::test]
#[ignore = "需要真实 PG/Silo/Redis；见文件头环境变量说明"]
async fn e2e_l3_encryption_dual_review_on_real_silo() {
    let tag = Uuid::new_v4().simple().to_string();
    let e = setup(&tag, None).await;
    let plaintext = b"confidential-student-record".to_vec();
    let name = unique_name("l3", &tag);
    let hash = sha256_hex(&plaintext);

    // 申请 L3+ 意图，取服务端下发的明文 DEK / nonce / AAD
    let (status, intent, _) = api(
        &e,
        Method::POST,
        "/api/drive/uploads",
        Some(&e.teacher),
        Some(json!({
            "name": name,
            "sizeBytes": plaintext.len(),
            "mime": "application/octet-stream",
            "contentHash": hash,
            "deviceId": format!("dev-l3-{tag}"),
            "changeId": format!("change-l3-{tag}"),
            "sensitivity": "l3",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let grant = intent["encryption"].clone();
    assert!(grant.is_object(), "L3+ 上传缺少加密授权");
    let ciphertext = aes_gcm_encrypt(&grant, &plaintext);
    assert_eq!(ciphertext.len(), plaintext.len() + 16);

    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();
    let (status, parts, _) = api(
        &e,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let part = &parts.as_array().unwrap()[0];
    let mut put = e
        .client
        .put(part["url"].as_str().unwrap())
        .body(ciphertext.clone());
    for header in part["headers"].as_array().unwrap() {
        put = put.header(
            HeaderName::from_bytes(header["name"].as_str().unwrap().as_bytes()).unwrap(),
            HeaderValue::from_str(header["value"].as_str().unwrap()).unwrap(),
        );
    }
    let response = put.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let etag = response
        .headers()
        .get(ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .trim_matches('"')
        .to_owned();
    let (status, completed, _) = api(
        &e,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&e.teacher),
        Some(json!({"parts":[{"partNumber":1,"etag":etag}]})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "L3+ 真实 Silo 完成上传失败: {completed}"
    );
    let file_id = completed["fileId"].as_str().unwrap().to_owned();

    // 无复核人必须拒绝
    let (status, _, _) = download(&e, &file_id, Some(&e.teacher), None, None, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 独立复核人签名 token 后取回 grant 与密文，解密还原
    let (status, bytes, link) = download(
        &e,
        &file_id,
        Some(&e.teacher),
        Some(&e.reviewer),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(link["encryption"]["algorithm"], "AES-256-GCM");
    assert_eq!(aes_gcm_decrypt(&link["encryption"], &bytes), plaintext);
    assert_eq!(
        sha256_hex(&aes_gcm_decrypt(&link["encryption"], &bytes)),
        hash
    );

    // L3+ 禁止公开分享
    let (status, _, _) = api(
        &e,
        Method::POST,
        "/api/drive/shares",
        Some(&e.teacher),
        Some(json!({"fileId": file_id, "permission": "viewer"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 清理测试对象：L3+ 不进搜索，直接按节点列表定位
    let (_, nodes, _) = api(&e, Method::GET, "/api/drive/nodes", Some(&e.teacher), None).await;
    let node_id = nodes
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["name"] == name)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _, _) = api(
        &e,
        Method::DELETE,
        &format!("/api/drive/nodes/{node_id}"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, report, _) = api(
        &e,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/purge"),
        Some(&e.teacher),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["deletedObjects"], 1);
}
