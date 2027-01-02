//! HTTP 层测试：进程内起真实 drafftink-id（HTTP JWKS + 卡券接口）+ 内存仓储，
//! 覆盖鉴权、分享撤销即时生效与主要路由。网盘侧只走共享验签客户端，不再持有密钥。

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    body::{to_bytes, Body},
    http::{header::CONTENT_TYPE, Method, Request, StatusCode},
};
use drafftink_contracts::{Actor, ActorRole, Scope};
use drafftink_id::{api, token::TokenService, KeyRing, SqliteStore};
use drafftink_id_client::{IdRevocationChecker, JwksVerifier};
use netdisk_api::{router, AppState, IdCapabilityAdapter, RateLimits};
use netdisk_core::DriveService;
use netdisk_ports::{error::NetError, NetResult, RateDecision, RateLimitKey, RateLimiter};
use netdisk_storage_memory::{MemoryObjectStore, MemoryRateLimiter, MemoryRepo};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tower::ServiceExt;

type TestRouter = axum::Router;
type TestState = AppState<MemoryRepo, MemoryObjectStore, IdCapabilityAdapter>;

struct TestId {
    base_url: String,
    tokens: Arc<TokenService>,
}

/// 进程内假身份服务：真实密钥环 / TokenService / SQLite，走真实 HTTP 接口。
async fn start_id_service(audiences: Vec<String>) -> TestId {
    let key_dir = std::env::temp_dir().join(format!("netdisk-id-{}", uuid::Uuid::new_v4()));
    let tokens = Arc::new(TokenService::new(
        Arc::new(KeyRing::open(key_dir).unwrap()),
        "drafftink-id".into(),
        900,
        3600,
        audiences.clone(),
    ));
    let config = Arc::new(drafftink_id::Config {
        bind: "127.0.0.1:0".into(),
        db_path: std::path::PathBuf::from(":memory:"),
        key_dir: std::path::PathBuf::from(":memory:"),
        issuer: "drafftink-id".into(),
        access_ttl_secs: 900,
        capability_ttl_secs: 3600,
        allowed_audiences: audiences,
    });
    let app = api::router(api::AppState {
        store: Arc::new(SqliteStore::open(":memory:").unwrap()),
        tokens: tokens.clone(),
        config,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    TestId {
        base_url: format!("http://{addr}"),
        tokens,
    }
}

/// 网盘侧组件：JWKS 验签器 + 经 id HTTP 的撤销查询 + 卡券适配器。
async fn fixture_core(id: &TestId) -> (Arc<JwksVerifier>, Arc<IdCapabilityAdapter>) {
    let auth = Arc::new(JwksVerifier::new(
        format!("{}/.well-known/jwks.json", id.base_url),
        "drafftink-id",
        "drive",
    ));
    auth.refresh().await.unwrap();
    // 服务账号 token：仅用于查询撤销状态（GET 端点接受任意已知受众的合法 token）。
    let svc = Actor::new(
        "drive-service",
        ActorRole::SchoolAdmin,
        Scope::new("school-1"),
    );
    let id_checker = Arc::new(IdRevocationChecker::new(
        id.base_url.clone(),
        Some(id.tokens.issue_access(&svc, "drive").unwrap().token),
    ));
    (
        auth.clone(),
        Arc::new(IdCapabilityAdapter::new(auth, id_checker)),
    )
}

fn memory_service(
    caps: Arc<IdCapabilityAdapter>,
) -> Arc<DriveService<MemoryRepo, MemoryObjectStore, IdCapabilityAdapter>> {
    Arc::new(DriveService::new(
        Arc::new(MemoryRepo::new()),
        Arc::new(MemoryObjectStore::new()),
        caps,
    ))
}

async fn fixture() -> (TestRouter, Arc<TokenService>) {
    let id = start_id_service(vec!["drive".into(), "im".into()]).await;
    let (auth, caps) = fixture_core(&id).await;
    (router(AppState::new(memory_service(caps), auth)), id.tokens)
}

fn token(tokens: &TokenService, id: &str, role: ActorRole) -> String {
    let actor = Actor::new(id, role, Scope::new("school-1"));
    tokens.issue_access(&actor, "drive").unwrap().token
}

async fn call(
    app: &TestRouter,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = bearer {
        builder = builder.header("Authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        builder = builder.header(CONTENT_TYPE, "application/json");
    }
    let payload = body.map(|v| v.to_string()).unwrap_or_default();
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(payload)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test]
async fn unauthenticated_and_wrong_audience_are_rejected() {
    let (app, tokens) = fixture().await;
    let (status, body) = call(&app, Method::GET, "/api/drive/nodes", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "E_DRIVE_UNAUTHORIZED");

    let wrong = Actor::new("teacher-1", ActorRole::Teacher, Scope::new("school-1"));
    let im_token = tokens.issue_access(&wrong, "im").unwrap().token;
    let (status, _) = call(&app, Method::GET, "/api/drive/nodes", Some(&im_token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn upload_presign_complete_download_and_list_flow() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let hash = "a".repeat(64);

    let (status, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "parentId": null,
            "name": "unit1.pdf",
            "sizeBytes": 16,
            "mime": "application/pdf",
            "contentHash": hash,
            "deviceId": "device-1",
            "changeId": "change-1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();

    let (status, parts) = call(
        &app,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let parts = parts.as_array().unwrap();
    assert_eq!(parts.len(), 1);
    assert!(parts[0]["url"].as_str().unwrap().contains("silo.invalid"));

    let part_number = parts[0]["partNumber"].as_u64().unwrap();
    let (status, file) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&auth),
        Some(json!({ "parts": [{ "partNumber": part_number, "etag": "etag-1" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file_id = file["fileId"].as_str().unwrap().to_owned();
    assert_eq!(file["contentHash"], hash);

    let (status, link) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/download-url"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(link["url"].as_str().unwrap().contains("download=1"));

    let (status, nodes) = call(&app, Method::GET, "/api/drive/nodes", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(nodes.as_array().unwrap().len(), 1);
    assert_eq!(nodes[0]["name"], "unit1.pdf");
}

#[tokio::test]
async fn share_flow_revokes_capability_immediately() {
    let (app, tokens) = fixture().await;
    let owner = token(&tokens, "teacher-1", ActorRole::Teacher);
    let reader = token(&tokens, "student-1", ActorRole::Student);
    let hash = "b".repeat(64);

    let (_, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&owner),
        Some(json!({
            "name": "grade.pdf", "sizeBytes": 8, "mime": "application/pdf",
            "contentHash": hash, "deviceId": "d", "changeId": "c"
        })),
    )
    .await;
    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();
    let (_, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&owner),
        None,
    )
    .await;
    let (_, file) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&owner),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "e1" }] })),
    )
    .await;
    let file_id = file["fileId"].as_str().unwrap().to_owned();

    let (status, share) = call(
        &app,
        Method::POST,
        "/api/drive/shares",
        Some(&owner),
        Some(json!({ "fileId": file_id, "permission": "viewer", "ttlSeconds": 600 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let capability = share["capabilityToken"].as_str().unwrap().to_owned();
    let jti = share["jti"].as_str().unwrap().to_owned();

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/download-url?capability={capability}"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "首次带卡券下载失败: {body}");

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/shares/{jti}/revoke"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/download-url?capability={capability}"),
        Some(&reader),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_DRIVE_CAPABILITY_EXPIRED");
}

#[tokio::test]
async fn share_download_url_requires_no_bearer_but_enforces_capability() {
    let (app, tokens) = fixture().await;
    let owner = token(&tokens, "teacher-1", ActorRole::Teacher);
    let hash = "d".repeat(64);

    let (_, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&owner),
        Some(json!({
            "name": "board.drn", "sizeBytes": 8, "mime": "application/x-drn",
            "contentHash": hash, "deviceId": "d", "changeId": "cap-only"
        })),
    )
    .await;
    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();
    let (_, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&owner),
        None,
    )
    .await;
    let (_, file) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&owner),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "e1" }] })),
    )
    .await;
    let file_id = file["fileId"].as_str().unwrap().to_owned();
    let (_, share) = call(
        &app,
        Method::POST,
        "/api/drive/shares",
        Some(&owner),
        Some(json!({ "fileId": file_id, "permission": "viewer", "ttlSeconds": 600 })),
    )
    .await;
    let capability = share["capabilityToken"].as_str().unwrap().to_owned();
    let jti = share["jti"].as_str().unwrap().to_owned();

    // 无 Bearer，仅凭 capability 换预签名下载链接。
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/share-download?capability={capability}"),
        None,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "capability-only download 失败: {body}"
    );
    assert_eq!(body["file"]["fileId"], file_id);
    assert_eq!(body["file"]["contentHash"], hash);
    assert_eq!(body["file"]["capabilityJti"], jti);
    assert!(body["url"].as_str().is_some());

    // 缺 capability 返回 401；撤销后即时失效。
    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/share-download"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/shares/{jti}/revoke"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/share-download?capability={capability}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_DRIVE_CAPABILITY_EXPIRED");
}

#[tokio::test]
async fn invalid_payload_uses_stable_error_code() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "name": "bad.pdf", "sizeBytes": 1, "mime": "application/pdf",
            "contentHash": "not-a-hash", "deviceId": "d", "changeId": "c"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "E_DRIVE_INVALID_ARGUMENT");
}

#[tokio::test]
async fn version_routes_list_activate_and_download_old_version() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);

    async fn upload(
        app: &TestRouter,
        auth: &str,
        hash: &str,
        change: &str,
        version_of: Option<&str>,
    ) -> String {
        let mut body = json!({
            "name": "contract.pdf", "sizeBytes": 8, "mime": "application/pdf",
            "contentHash": hash, "deviceId": "d", "changeId": change
        });
        if let Some(base) = version_of {
            body["versionOf"] = json!(base);
        }
        let (status, intent) = call(
            app,
            Method::POST,
            "/api/drive/uploads",
            Some(auth),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let id = intent["uploadId"].as_str().unwrap().to_owned();
        let (_, _) = call(
            app,
            Method::GET,
            &format!("/api/drive/uploads/{id}/parts"),
            Some(auth),
            None,
        )
        .await;
        let (status, file) = call(
            app,
            Method::POST,
            &format!("/api/drive/uploads/{id}/complete"),
            Some(auth),
            Some(json!({ "parts": [{ "partNumber": 1, "etag": "e1" }] })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        file["fileId"].as_str().unwrap().to_owned()
    }

    let v1 = upload(&app, &auth, &"a".repeat(64), "c1", None).await;
    let v2 = upload(&app, &auth, &"b".repeat(64), "c2", Some(&v1)).await;

    let (status, versions) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{v2}/versions"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(versions.as_array().unwrap().len(), 2);
    assert_eq!(versions[0]["version"], 1);
    assert_eq!(versions[1]["version"], 2);

    let (status, old) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{v2}/download-url?version=1"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(old["file"]["contentHash"], "a".repeat(64));

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/files/{v2}/versions"),
        Some(&auth),
        Some(json!({ "version": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, nodes) = call(&app, Method::GET, "/api/drive/nodes", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(nodes[0]["file"]["fileId"], v1);
}

async fn fixture_with_encryption() -> (TestRouter, Arc<TokenService>, Arc<MemoryObjectStore>) {
    let id = start_id_service(vec!["drive".into()]).await;
    let (auth, caps) = fixture_core(&id).await;
    let drive_keys = Arc::new(
        netdisk_crypto::DriveKeyRing::open(
            std::env::temp_dir().join(format!("netdisk-api-dek-{}", uuid::Uuid::new_v4())),
        )
        .unwrap(),
    );
    let objects = Arc::new(MemoryObjectStore::new());
    let service = Arc::new(
        DriveService::new(Arc::new(MemoryRepo::new()), objects.clone(), caps)
            .with_encryption(drive_keys),
    );
    (router(AppState::new(service, auth)), id.tokens, objects)
}

async fn fixture_with_limiter(limits: RateLimits) -> (TestRouter, Arc<TokenService>) {
    let id = start_id_service(vec!["drive".into(), "im".into()]).await;
    let (auth, caps) = fixture_core(&id).await;
    let state: TestState = AppState::new(memory_service(caps), auth)
        .with_rate_limit(Arc::new(MemoryRateLimiter::new()), limits);
    (router(state), id.tokens)
}

fn upload_body(hash: &str, change: &str) -> Value {
    json!({
        "name": "rate.pdf", "sizeBytes": 8, "mime": "application/pdf",
        "contentHash": hash, "deviceId": "d", "changeId": change
    })
}

struct FailingLimiter;

#[async_trait]
impl RateLimiter for FailingLimiter {
    async fn consume(
        &self,
        _key: &RateLimitKey,
        _limit: u64,
        _window_secs: i64,
    ) -> NetResult<RateDecision> {
        Err(NetError::Storage)
    }
}

#[tokio::test]
async fn rate_limit_returns_429_with_retry_after_and_stable_code() {
    let (app, tokens) = fixture_with_limiter(RateLimits {
        window_secs: 60,
        upload: (2, 100),
        ..RateLimits::default()
    })
    .await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    for change in ["c1", "c2"] {
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/drive/uploads",
            Some(&auth),
            Some(upload_body(&"a".repeat(64), change)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/drive/uploads")
                .header("Authorization", format!("Bearer {auth}"))
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(upload_body(&"a".repeat(64), "c3").to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(response.headers()["retry-after"], "60");
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["code"], "E_DRIVE_RATE_LIMITED");

    // 健康检查不受限流影响。
    let (status, _) = call(&app, Method::GET, "/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn ip_dimension_limits_requests_across_different_subjects() {
    let (app, tokens) = fixture_with_limiter(RateLimits {
        window_secs: 60,
        upload: (100, 2),
        ..RateLimits::default()
    })
    .await;
    let first = token(&tokens, "teacher-1", ActorRole::Teacher);
    let second = token(&tokens, "teacher-2", ActorRole::Teacher);
    for (auth, change) in [(&first, "c1"), (&second, "c2")] {
        let (status, _) = call(
            &app,
            Method::POST,
            "/api/drive/uploads",
            Some(auth),
            Some(upload_body(&"c".repeat(64), change)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    // 同一 IP 下换主体也不能绕过 IP 维度限额。
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&second),
        Some(upload_body(&"c".repeat(64), "c3")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "E_DRIVE_RATE_LIMITED");
}

#[tokio::test]
async fn limiter_backend_failure_is_fail_open_by_default_and_fail_closed_when_set() {
    let id = start_id_service(vec!["drive".into()]).await;
    let (auth, caps) = fixture_core(&id).await;
    let service = memory_service(caps);
    let auth_token = token(&id.tokens, "teacher-1", ActorRole::Teacher);

    let open: TestState = AppState::new(service.clone(), auth.clone())
        .with_rate_limit(Arc::new(FailingLimiter), RateLimits::default());
    let (status, _) = call(
        &router(open),
        Method::POST,
        "/api/drive/uploads",
        Some(&auth_token),
        Some(upload_body(&"b".repeat(64), "c1")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let closed: TestState = AppState::new(service, auth).with_rate_limit(
        Arc::new(FailingLimiter),
        RateLimits {
            fail_closed: true,
            ..RateLimits::default()
        },
    );
    let (status, body) = call(
        &router(closed),
        Method::POST,
        "/api/drive/uploads",
        Some(&auth_token),
        Some(upload_body(&"b".repeat(64), "c2")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "E_DRIVE_RATE_LIMITED");
}

#[tokio::test]
async fn l3_download_requires_signed_reviewer_and_share_is_forbidden() {
    let (app, tokens, objects) = fixture_with_encryption().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let reviewer = token(&tokens, "reviewer-1", ActorRole::Teacher);

    let (status, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "name": "grade.pdf", "sizeBytes": 8, "mime": "application/pdf",
            "contentHash": "9".repeat(64), "deviceId": "d", "changeId": "l3",
            "sensitivity": "l3"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let dek = intent["encryption"]["dekB64"].as_str().unwrap().to_owned();
    assert!(!dek.is_empty());
    // 模拟客户端整文件 AES-256-GCM 加密后密文多出 16 字节 tag。
    objects.override_object_size(intent["objectKey"].as_str().unwrap(), 8 + 16);
    let upload_id = intent["uploadId"].as_str().unwrap().to_owned();
    let (_, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&auth),
        None,
    )
    .await;
    let (status, file) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&auth),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "e1" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file_id = file["fileId"].as_str().unwrap().to_owned();

    let (status, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/files/{file_id}/download-url"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drive/files/{file_id}/download-url"))
                .header("Authorization", format!("Bearer {auth}"))
                .header("X-Drafftink-Reviewer", format!("Bearer {reviewer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let link: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(link["encryption"]["dekB64"], dek);
    assert_eq!(link["reviewerId"], "reviewer-1");

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/drive/shares",
        Some(&auth),
        Some(json!({ "fileId": file_id, "permission": "viewer" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn quota_route_requires_auth_and_reports_real_usage() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let other = token(&tokens, "teacher-2", ActorRole::Teacher);
    let teacher_quota: u64 = 10 * 1024 * 1024 * 1024;

    let (status, body) = call(&app, Method::GET, "/api/drive/quota", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["code"], "E_DRIVE_UNAUTHORIZED");

    let (status, quota) = call(&app, Method::GET, "/api/drive/quota", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["role"], "teacher");
    assert_eq!(quota["ownerId"], "teacher-1");
    assert_eq!(quota["quotaBytes"], teacher_quota);
    assert_eq!(quota["usedBytes"], 0);
    assert_eq!(quota["reservedBytes"], 0);
    assert_eq!(quota["availableBytes"], teacher_quota);
    assert_eq!(quota["fileCount"], 0);

    let hash = "b".repeat(64);
    let (status, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "name": "quota.pdf", "sizeBytes": 16, "mime": "application/pdf",
            "contentHash": hash, "deviceId": "device-1", "changeId": "change-quota"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let upload_id = intent["uploadId"].as_str().unwrap();

    let (status, quota) = call(&app, Method::GET, "/api/drive/quota", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["usedBytes"], 0);
    assert_eq!(quota["reservedBytes"], 16);
    assert_eq!(quota["availableBytes"], teacher_quota - 16);
    assert_eq!(quota["pendingUploadCount"], 1);

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&auth),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "etag-1" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, quota) = call(&app, Method::GET, "/api/drive/quota", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["usedBytes"], 16);
    assert_eq!(quota["reservedBytes"], 0);
    assert_eq!(quota["availableBytes"], teacher_quota - 16);
    assert_eq!(quota["fileCount"], 1);
    assert_eq!(quota["pendingUploadCount"], 0);

    // 另一主体看不到该占用。
    let (status, other_quota) =
        call(&app, Method::GET, "/api/drive/quota", Some(&other), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(other_quota["usedBytes"], 0);
    assert_eq!(other_quota["reservedBytes"], 0);
    assert_eq!(other_quota["availableBytes"], teacher_quota);
}

#[tokio::test]
async fn purge_route_requires_auth_and_frees_quota() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let other = token(&tokens, "teacher-2", ActorRole::Teacher);
    let hash = "c".repeat(64);

    let (status, _) = call(
        &app,
        Method::POST,
        "/api/drive/nodes/missing/purge",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "name": "purge.pdf", "sizeBytes": 16, "mime": "application/pdf",
            "contentHash": hash, "deviceId": "device-1", "changeId": "change-purge"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let upload_id = intent["uploadId"].as_str().unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&auth),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "etag-1" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, nodes) = call(&app, Method::GET, "/api/drive/nodes", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    let node_id = nodes[0]["id"].as_str().unwrap().to_owned();

    // 同校非 owner 不能 purge。
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/purge"),
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_DRIVE_FORBIDDEN");

    let (status, report) = call(
        &app,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/purge"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["purgedNodes"], 1);
    assert_eq!(report["deletedObjects"], 1);
    assert_eq!(report["freedBytes"], 16);

    let (status, quota) = call(&app, Method::GET, "/api/drive/quota", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(quota["usedBytes"], 0);
    assert_eq!(quota["fileCount"], 0);
    let (status, nodes) = call(&app, Method::GET, "/api/drive/nodes", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(nodes.as_array().unwrap().len(), 0);

    // 再次 purge 已删除节点返回 NotFound。
    let (status, body) = call(
        &app,
        Method::POST,
        &format!("/api/drive/nodes/{node_id}/purge"),
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "E_DRIVE_NOT_FOUND");
}

#[tokio::test]
async fn search_route_requires_auth_and_respects_visibility() {
    let (app, tokens) = fixture().await;
    let auth = token(&tokens, "teacher-1", ActorRole::Teacher);
    let other = token(&tokens, "teacher-2", ActorRole::Teacher);
    let hash = "d".repeat(64);

    let (status, _) = call(&app, Method::GET, "/api/drive/search?q=x", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&auth),
        Some(json!({
            "name": "unit1.pdf", "sizeBytes": 16, "mime": "application/pdf",
            "contentHash": hash, "deviceId": "device-1", "changeId": "change-search"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let upload_id = intent["uploadId"].as_str().unwrap();
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&auth),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "etag-1" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 本人可搜到。
    let (status, hits) = call(
        &app,
        Method::GET,
        "/api/drive/search?q=UNIT",
        Some(&auth),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hits = hits.as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["name"], "unit1.pdf");

    // 空查询返回空，不倒出全库。
    let (status, hits) = call(&app, Method::GET, "/api/drive/search?q=", Some(&auth), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.as_array().unwrap().len(), 0);

    // 他人不可见。
    let (status, hits) = call(
        &app,
        Method::GET,
        "/api/drive/search?q=unit1",
        Some(&other),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(hits.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn cross_product_file_ref_resolution_honors_bearer_and_capability_gates() {
    use drafftink_contracts::{drive_file_deep_link, FileRef};

    let (app, tokens) = fixture().await;
    let owner = token(&tokens, "teacher-1", ActorRole::Teacher);
    let student = token(&tokens, "student-1", ActorRole::Student);
    let hash = "e".repeat(64);

    let (_, intent) = call(
        &app,
        Method::POST,
        "/api/drive/uploads",
        Some(&owner),
        Some(json!({
            "name": "asset-photo.jpg", "sizeBytes": 12, "mime": "image/jpeg",
            "contentHash": hash, "deviceId": "device-ref", "changeId": "change-ref"
        })),
    )
    .await;
    let upload_id = intent["uploadId"].as_str().unwrap();
    let (_, _) = call(
        &app,
        Method::GET,
        &format!("/api/drive/uploads/{upload_id}/parts"),
        Some(&owner),
        None,
    )
    .await;
    let (status, file) = call(
        &app,
        Method::POST,
        &format!("/api/drive/uploads/{upload_id}/complete"),
        Some(&owner),
        Some(json!({ "parts": [{ "partNumber": 1, "etag": "etag-ref" }] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let file_id = file["fileId"].as_str().unwrap();
    let object_key = file["objectKey"].as_str().unwrap().to_owned();

    // Bearer 解析：只返回 FileRef，不返回下载 URL。
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/refs/{file_id}"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.get("url").is_none(), "引用解析不应签发下载 URL");
    let reference: FileRef = serde_json::from_value(body).unwrap();
    assert!(reference.is_well_formed());
    assert!(reference.belongs_to_school("school-1"));
    assert_eq!(reference.file_id, file_id);
    assert_eq!(reference.object_key, object_key);
    assert_eq!(reference.content_hash, hash);

    // 无卡券的学生主体不能解析他人文件。
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/refs/{file_id}"),
        Some(&student),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_DRIVE_FORBIDDEN");

    let (status, share) = call(
        &app,
        Method::POST,
        "/api/drive/shares",
        Some(&owner),
        Some(json!({ "fileId": file_id, "permission": "viewer", "ttlSeconds": 600 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let capability = share["capabilityToken"].as_str().unwrap().to_owned();
    let jti = share["jti"].as_str().unwrap().to_owned();

    // 免登录凭卡券解析，响应可组装安全深链。
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/refs/{file_id}?capability={capability}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reference: FileRef = serde_json::from_value(body).unwrap();
    assert_eq!(reference.capability_jti.as_deref(), Some(jti.as_str()));
    assert!(drive_file_deep_link(&reference.file_id, &jti).starts_with("drafftink://drive/open?"));

    // 撤销即时生效。
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/drive/shares/{jti}/revoke"),
        Some(&owner),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/drive/refs/{file_id}?capability={capability}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_DRIVE_CAPABILITY_EXPIRED");
}
