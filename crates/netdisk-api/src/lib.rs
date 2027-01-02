//! axum HTTP 层：参数校验、身份鉴权与稳定错误码映射，不写业务逻辑。
//! 大文件字节不经过本服务：这里只签发短时预签名 URL。

use std::sync::Arc;

use async_trait::async_trait;
use axum::{
    body::Body,
    extract::{ConnectInfo, Path, Query, State},
    http::{
        header::{AUTHORIZATION, RETRY_AFTER},
        HeaderMap, Method, Request, StatusCode,
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use drafftink_contracts::{Actor, Capability, CapabilityClaims, ErrorPayload};
use drafftink_id_client::{AuthError, IdRevocationChecker, JwksVerifier, RevocationChecker};
use netdisk_core::{DriveService, RepoIdempotency, TtlConfig};
use netdisk_crypto::DriveKeyRing;
use netdisk_ports::{
    error::{NetError, NetResult},
    CapabilityPort, CreateUploadRequest, DriveRepo, IdempotencyStore, NodeAction, NodeMutation,
    ObjectStore, PartEtag, RateDimension, RateLimitKey, RateLimiter, ShareRequest,
};
use netdisk_storage_pg::PgRepo;
use netdisk_storage_redis::{LayeredIdempotency, RedisIdempotency, RedisRateLimiter};
use netdisk_storage_s3::S3ObjectStore;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub mod config;
pub use config::{Config, RateLimits};

#[derive(Debug)]
pub struct ApiError(NetError);

impl From<NetError> for ApiError {
    fn from(value: NetError) -> Self {
        Self(value)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        fn status(err: &NetError) -> StatusCode {
            match err {
                NetError::Unauthorized => StatusCode::UNAUTHORIZED,
                NetError::Forbidden | NetError::ScopeDenied | NetError::CapabilityExpired => {
                    StatusCode::FORBIDDEN
                }
                NetError::NotFound => StatusCode::NOT_FOUND,
                NetError::InvalidArgument | NetError::ContentHashMismatch => {
                    StatusCode::BAD_REQUEST
                }
                NetError::QuotaExceeded | NetError::UploadConflict | NetError::NameConflict => {
                    StatusCode::CONFLICT
                }
                NetError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
                NetError::Storage => StatusCode::SERVICE_UNAVAILABLE,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            }
        }
        let payload: ErrorPayload = self.0.payload();
        (status(&self.0), Json(payload)).into_response()
    }
}

type ApiResult<T> = Result<T, ApiError>;

pub fn map_auth_error(err: AuthError) -> NetError {
    match err {
        AuthError::Unauthorized => NetError::Unauthorized,
        AuthError::CapabilityExpired => NetError::CapabilityExpired,
        AuthError::Internal => NetError::Internal,
    }
}

/// 卡券端口：验签走共享 JWKS 客户端，签发与撤销转发 drafftink-id HTTP 接口。
/// 撤销真相源在身份服务，本服务不留本地台账，分享撤销即时生效。
pub struct IdCapabilityAdapter {
    auth: Arc<JwksVerifier>,
    id: Arc<IdRevocationChecker>,
    audience: String,
}

impl IdCapabilityAdapter {
    pub fn new(auth: Arc<JwksVerifier>, id: Arc<IdRevocationChecker>) -> Self {
        let audience = auth.audience().to_owned();
        Self { auth, id, audience }
    }
}

#[async_trait]
impl CapabilityPort for IdCapabilityAdapter {
    async fn issue_share(
        &self,
        _actor: &Actor,
        file_id: &str,
        permission: Capability,
        ttl_secs: i64,
        caller_token: &str,
    ) -> NetResult<(String, CapabilityClaims)> {
        let body = serde_json::json!({
            "audience": self.audience,
            "permission": permission,
            "resource": file_id,
            "ttlSeconds": ttl_secs,
        });
        let response = self
            .id
            .issue_capability(caller_token, &body)
            .await
            .map_err(map_auth_error)?;
        let token = response
            .get("capabilityToken")
            .and_then(serde_json::Value::as_str)
            .ok_or(NetError::Internal)?
            .to_owned();
        let claims: CapabilityClaims =
            serde_json::from_value(response.get("claims").cloned().ok_or(NetError::Internal)?)
                .map_err(|_| NetError::Internal)?;
        Ok((token, claims))
    }

    async fn verify_share(&self, token: &str, file_id: &str) -> NetResult<CapabilityClaims> {
        let claims = self
            .auth
            .verify_capability(token, &self.audience, Some(file_id))
            .await
            .map_err(map_auth_error)?;
        if self
            .id
            .is_revoked(&claims.jti)
            .await
            .map_err(map_auth_error)?
        {
            return Err(NetError::CapabilityExpired);
        }
        Ok(claims)
    }

    async fn revoke_share(&self, jti: &str, caller_token: &str) -> NetResult<()> {
        self.id
            .revoke(caller_token, jti)
            .await
            .map_err(map_auth_error)
    }
}

pub struct AppState<R, O, C> {
    pub service: Arc<DriveService<R, O, C>>,
    pub auth: Arc<JwksVerifier>,
    pub limiter: Option<Arc<dyn RateLimiter>>,
    pub limits: RateLimits,
}

impl<R, O, C> Clone for AppState<R, O, C> {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            auth: self.auth.clone(),
            limiter: self.limiter.clone(),
            limits: self.limits,
        }
    }
}

impl<R, O, C> AppState<R, O, C>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    pub fn new(service: Arc<DriveService<R, O, C>>, auth: Arc<JwksVerifier>) -> Self {
        Self {
            service,
            auth,
            limiter: None,
            limits: RateLimits::default(),
        }
    }

    /// 注入限流器与阈值；未注入时不限制。
    pub fn with_rate_limit(mut self, limiter: Arc<dyn RateLimiter>, limits: RateLimits) -> Self {
        self.limiter = Some(limiter);
        self.limits = limits;
        self
    }
}

fn bearer(headers: &HeaderMap) -> NetResult<String> {
    let raw = headers
        .get(AUTHORIZATION)
        .ok_or(NetError::Unauthorized)?
        .to_str()
        .map_err(|_| NetError::Unauthorized)?;
    let token = raw
        .strip_prefix("Bearer ")
        .ok_or(NetError::Unauthorized)?
        .trim();
    if token.is_empty() {
        return Err(NetError::Unauthorized);
    }
    Ok(token.to_owned())
}

async fn current_actor<R, O, C>(state: &AppState<R, O, C>, headers: &HeaderMap) -> NetResult<Actor>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let token = bearer(headers)?;
    state
        .auth
        .verify_access(&token)
        .await
        .map_err(map_auth_error)
}

fn rate_action(method: &Method, path: &str) -> &'static str {
    if path.contains("/download-url") || path.contains("/share-download") {
        "download"
    } else if path.contains("/uploads") {
        "upload"
    } else if path.contains("/shares") {
        "share"
    } else if path.contains("/nodes") || path.contains("/versions") || method == Method::POST {
        "mutate"
    } else {
        "other"
    }
}

fn rate_limited_response(retry_after_secs: i64) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(RETRY_AFTER, retry_after_secs.max(1).to_string())],
        Json(NetError::RateLimited.payload()),
    )
        .into_response()
}

/// 主体 + IP 双维度限流。Token 验签失败时按 token 哈希匿名限流，绝不把 token 明文写进 Redis key。
pub async fn rate_limit_middleware<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    req: Request<Body>,
    next: Next,
) -> Response
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let path = req.uri().path().to_owned();
    if !path.starts_with("/api/drive/") {
        return next.run(req).await;
    }
    let Some(limiter) = state.limiter.clone() else {
        return next.run(req).await;
    };

    let action = rate_action(req.method(), &path);
    let raw_token = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
        .trim();
    let subject = if raw_token.is_empty() {
        "anonymous".to_owned()
    } else {
        match state.auth.verify_access(raw_token).await {
            Ok(actor) => actor.id,
            Err(_) => format!("anon:{}", hex::encode(Sha256::digest(raw_token.as_bytes()))),
        }
    };
    let ip = req
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "unknown".to_owned());

    let (subject_limit, ip_limit) = state.limits.for_action(action);
    let mut retry_after = 0;
    for (dimension, value, limit) in [
        (RateDimension::Subject, subject.as_str(), subject_limit),
        (RateDimension::Ip, ip.as_str(), ip_limit),
    ] {
        let key = RateLimitKey::new(action, dimension, value);
        match limiter.consume(&key, limit, state.limits.window_secs).await {
            Ok(decision) if !decision.allowed => {
                retry_after = retry_after.max(decision.retry_after_secs);
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(code = err.code(), "限流后端不可用");
                if state.limits.fail_closed {
                    return rate_limited_response(state.limits.window_secs);
                }
            }
        }
    }
    if retry_after > 0 {
        return rate_limited_response(retry_after);
    }
    next.run(req).await
}

/// 网关聚合用：不注册 `/health`（由网关统一提供）。
pub fn router_no_health<R, O, C>(state: AppState<R, O, C>) -> Router
where
    R: DriveRepo + 'static,
    O: ObjectStore + 'static,
    C: CapabilityPort + 'static,
{
    router_inner(state, false)
}

pub fn router<R, O, C>(state: AppState<R, O, C>) -> Router
where
    R: DriveRepo + 'static,
    O: ObjectStore + 'static,
    C: CapabilityPort + 'static,
{
    router_inner(state, true)
}

fn router_inner<R, O, C>(state: AppState<R, O, C>, include_health: bool) -> Router
where
    R: DriveRepo + 'static,
    O: ObjectStore + 'static,
    C: CapabilityPort + 'static,
{
    let mut r = Router::new()
        .route("/api/drive/uploads", post(create_upload))
        .route("/api/drive/uploads/{id}/parts", get(presign_parts))
        .route("/api/drive/uploads/{id}/complete", post(complete_upload))
        .route("/api/drive/uploads/{id}/cancel", post(cancel_upload))
        .route("/api/drive/files/{id}/download-url", get(download_url))
        .route(
            "/api/drive/files/{id}/share-download",
            get(share_download_url),
        )
        .route("/api/drive/refs/{id}", get(resolve_file_ref))
        .route(
            "/api/drive/files/{id}/versions",
            get(list_versions).post(activate_version),
        )
        .route("/api/drive/nodes", get(list_nodes).post(mutate_node))
        .route("/api/drive/nodes/{id}", delete(delete_node))
        .route("/api/drive/nodes/{id}/restore", post(restore_node))
        .route("/api/drive/nodes/{id}/purge", post(purge_node))
        .route("/api/drive/shares", post(create_share))
        .route("/api/drive/shares/{jti}/revoke", post(revoke_share))
        .route("/api/drive/events", get(events))
        .route("/api/drive/quota", get(quota))
        .route("/api/drive/search", get(search_nodes));
    if include_health {
        r = r.route("/health", get(health));
    }
    r.layer(middleware::from_fn_with_state(
        state.clone(),
        rate_limit_middleware,
    ))
    .with_state(state)
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok", "service": "drafftink-netdisk" }))
}

async fn create_upload<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Json(req): Json<CreateUploadRequest>,
) -> ApiResult<Json<netdisk_ports::UploadIntent>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .create_upload(&actor, req)
            .await
            .map_err(ApiError)?,
    ))
}

async fn presign_parts<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<netdisk_ports::PresignedPart>>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .presign_parts(&actor, &id)
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompleteBody {
    parts: Vec<PartEtag>,
}

async fn complete_upload<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CompleteBody>,
) -> ApiResult<Json<drafftink_contracts::FileRef>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .complete_upload(&actor, &id, &body.parts)
            .await
            .map_err(ApiError)?,
    ))
}

async fn cancel_upload<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    state
        .service
        .cancel_upload(&actor, &id)
        .await
        .map_err(ApiError)?;
    Ok(Json(
        serde_json::json!({ "cancelled": true, "uploadId": id }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadQuery {
    capability: Option<String>,
    version: Option<i64>,
}

async fn download_url<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<DownloadQuery>,
) -> ApiResult<Json<netdisk_ports::DownloadLink>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    // L3+ 双人复核：第二个人必须用自己签发的 Bearer token，不能只传主体 ID。
    let reviewer_token = headers
        .get("x-drafftink-reviewer")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|token| token.trim().to_owned());
    let reviewer = match reviewer_token.as_deref() {
        Some(token) => state.auth.verify_access(token).await.ok(),
        None => None,
    };
    Ok(Json(
        state
            .service
            .download_url_with_review(
                &actor,
                &id,
                query.capability.as_deref(),
                query.version,
                reviewer.as_ref(),
            )
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareDownloadQuery {
    capability: Option<String>,
}

/// 仅凭分享能力卡券签发短时下载 URL（无 Bearer）：供深链接收端直接拉取快照。
async fn share_download_url<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    Path(id): Path<String>,
    Query(query): Query<ShareDownloadQuery>,
) -> ApiResult<Json<netdisk_ports::DownloadLink>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let capability = query.capability.unwrap_or_default();
    if capability.trim().is_empty() {
        return Err(ApiError(NetError::Unauthorized));
    }
    Ok(Json(
        state
            .service
            .download_url_by_capability(&capability, &id)
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveRefQuery {
    capability: Option<String>,
}

/// 跨产品引用解析：只返回 `FileRef`，不签发下载 URL。
/// 带 `capability` 时走免登录卡券闸门，否则走 Bearer 身份闸门。
async fn resolve_file_ref<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ResolveRefQuery>,
) -> ApiResult<Json<drafftink_contracts::FileRef>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    if let Some(capability) = query.capability.filter(|c| !c.trim().is_empty()) {
        return Ok(Json(
            state
                .service
                .resolve_file_ref_by_capability(&capability, &id)
                .await
                .map_err(ApiError)?,
        ));
    }
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .resolve_file_ref(&actor, &id)
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VersionActivateRequest {
    version: i64,
}

async fn list_versions<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<netdisk_ports::FileVersionView>>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .list_versions(&actor, &id)
            .await
            .map_err(ApiError)?,
    ))
}

async fn activate_version<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<VersionActivateRequest>,
) -> ApiResult<Json<drafftink_contracts::FileRef>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .activate_version(&actor, &id, req.version)
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeQuery {
    parent_id: Option<String>,
    include_deleted: Option<bool>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn list_nodes<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Query(query): Query<NodeQuery>,
) -> ApiResult<Json<Vec<netdisk_ports::NodeView>>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .list_nodes(
                &actor,
                query.parent_id.as_deref(),
                query.include_deleted.unwrap_or(false),
                query.limit.unwrap_or(100),
                query.offset.unwrap_or(0),
            )
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodeRequest {
    node_id: Option<String>,
    action: NodeAction,
    name: Option<String>,
    parent_id: Option<String>,
}

async fn mutate_node<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Json(req): Json<NodeRequest>,
) -> ApiResult<Json<netdisk_ports::NodeView>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    let node_id = req.node_id.as_deref().unwrap_or("");
    Ok(Json(
        state
            .service
            .mutate_node(
                &actor,
                node_id,
                NodeMutation {
                    action: req.action,
                    name: req.name,
                    parent_id: req.parent_id,
                },
            )
            .await
            .map_err(ApiError)?,
    ))
}

async fn delete_node<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    state
        .service
        .delete_node(&actor, &id)
        .await
        .map_err(ApiError)?;
    Ok(Json(serde_json::json!({ "deleted": true, "nodeId": id })))
}

async fn restore_node<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult<Json<serde_json::Value>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    state
        .service
        .restore_node(&actor, &id)
        .await
        .map_err(ApiError)?;
    Ok(Json(serde_json::json!({ "restored": true, "nodeId": id })))
}

async fn create_share<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Json(req): Json<ShareRequest>,
) -> ApiResult<Json<netdisk_ports::ShareView>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    let caller_token = bearer(&headers)?;
    Ok(Json(
        state
            .service
            .create_share(&actor, req, &caller_token)
            .await
            .map_err(ApiError)?,
    ))
}

async fn revoke_share<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(jti): Path<String>,
) -> ApiResult<Json<serde_json::Value>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    let caller_token = bearer(&headers)?;
    state
        .service
        .revoke_share(&actor, &jti, &caller_token)
        .await
        .map_err(ApiError)?;
    Ok(Json(serde_json::json!({ "revoked": true, "jti": jti })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventQuery {
    since: Option<String>,
    limit: Option<i64>,
}

async fn events<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Query(query): Query<EventQuery>,
) -> ApiResult<Json<netdisk_ports::EventPage>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    let since = query
        .since
        .as_deref()
        .map(DateTime::parse_from_rfc3339)
        .transpose()
        .map_err(|_| ApiError(NetError::InvalidArgument))?
        .map(|d| d.with_timezone(&Utc));
    Ok(Json(
        state
            .service
            .events(&actor, since, query.limit.unwrap_or(50))
            .await
            .map_err(ApiError)?,
    ))
}

async fn quota<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
) -> ApiResult<Json<netdisk_ports::QuotaView>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(state.service.quota(&actor).await.map_err(ApiError)?))
}

async fn purge_node<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Path(node_id): Path<String>,
) -> ApiResult<Json<netdisk_ports::PurgeReport>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .purge_node(&actor, &node_id)
            .await
            .map_err(ApiError)?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchQuery {
    q: String,
    limit: Option<i64>,
}

async fn search_nodes<R, O, C>(
    State(state): State<AppState<R, O, C>>,
    headers: HeaderMap,
    Query(query): Query<SearchQuery>,
) -> ApiResult<Json<Vec<netdisk_ports::NodeView>>>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let actor = current_actor(&state, &headers).await?;
    Ok(Json(
        state
            .service
            .search_nodes(&actor, &query.q, query.limit.unwrap_or(50))
            .await
            .map_err(ApiError)?,
    ))
}

/// 按配置组装网盘模块 Router，供独立二进制与四合一网关共用。
///
/// 保留所有安全红线：验签只走 drafftink-id 的 JWKS 公钥（本服务不持有任何身份
/// 私钥材料）、卡券签发与撤销以身份服务为真相源、L3+ 独立密钥环、
/// 限流 fail-closed、Redis 故障降级为仅 PG 幂等。错误统一为带稳定码的 `NetError`。
/// 网关聚合用：不注册 `/health`，由网关统一提供。
pub async fn build_router_for_gateway(config: &Config) -> NetResult<Router> {
    build_router_inner(config, false).await
}

pub async fn build_router(config: &Config) -> NetResult<Router> {
    build_router_inner(config, true).await
}

async fn build_router_inner(config: &Config, standalone: bool) -> NetResult<Router> {
    let repo = match PgRepo::connect(&config.database_url).await {
        Ok(repo) => repo,
        Err(err) => {
            tracing::error!(error = ?err, "PG 连接失败");
            return Err(NetError::Storage);
        }
    };
    if config.migrate_on_start {
        if let Err(err) = repo.migrate().await {
            tracing::error!(error = ?err, "PG 迁移失败");
            return Err(NetError::Storage);
        }
    }

    let objects = match S3ObjectStore::new(config.silo.clone()) {
        Ok(objects) => objects,
        Err(err) => {
            tracing::error!(error = ?err, "Silo 客户端初始化失败");
            return Err(NetError::Storage);
        }
    };
    // 验签只拿 JWKS 公钥；身份服务不可达时不在本地生成任何密钥兜底。
    let auth = Arc::new(JwksVerifier::new(
        format!(
            "{}/.well-known/jwks.json",
            config.id_base_url.trim_end_matches('/')
        ),
        config.issuer.clone(),
        config.audience.clone(),
    ));
    if let Err(err) = auth.refresh().await {
        tracing::warn!(error = ?err, base = %config.id_base_url, "JWKS 预热失败，首次验签时重试");
    }
    let id_checker = Arc::new(IdRevocationChecker::new(
        config.id_base_url.clone(),
        config.id_service_token.clone(),
    ));
    let capabilities = Arc::new(IdCapabilityAdapter::new(auth.clone(), id_checker));
    let repo = Arc::new(repo);
    let durable: Arc<dyn IdempotencyStore> = Arc::new(RepoIdempotency::new(repo.clone()));
    let idempotency: Arc<dyn IdempotencyStore> = match &config.redis_url {
        Some(url) => match RedisIdempotency::new(url) {
            Ok(redis) => match redis.ping().await {
                Ok(()) => Arc::new(LayeredIdempotency::new(
                    Arc::new(redis),
                    durable,
                    config.idempotency_secs,
                )),
                Err(_) => {
                    tracing::warn!("Redis 不可用，幂等退化为仅 PG 持久层");
                    Arc::new(LayeredIdempotency::durable_only(
                        durable,
                        config.idempotency_secs,
                    ))
                }
            },
            Err(_) => {
                tracing::warn!("Redis 地址无效，幂等退化为仅 PG 持久层");
                Arc::new(LayeredIdempotency::durable_only(
                    durable,
                    config.idempotency_secs,
                ))
            }
        },
        None => Arc::new(LayeredIdempotency::durable_only(
            durable,
            config.idempotency_secs,
        )),
    };
    let drive_keys =
        Arc::new(DriveKeyRing::open(&config.drive_key_dir).map_err(|_| NetError::Storage)?);
    let service = Arc::new(
        DriveService::new(repo, Arc::new(objects), capabilities)
            .with_idempotency(idempotency)
            .with_encryption(drive_keys)
            .with_ttl(TtlConfig {
                idempotency_secs: config.idempotency_secs,
                trash_retention_secs: config.trash_retention_days as i64 * 24 * 3600,
                ..TtlConfig::default()
            }),
    );
    // 回收站保留期清理：每小时执行一次，首次 tick 立即清理启动前积压的过期节点。
    let trash_cleaner = service.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            match trash_cleaner.purge_expired_trash(chrono::Utc::now()).await {
                Ok(report) if report.purged_nodes > 0 => {
                    tracing::info!(
                        purged_nodes = report.purged_nodes,
                        deleted_objects = report.deleted_objects,
                        freed_bytes = report.freed_bytes,
                        "回收站过期清理完成"
                    );
                }
                Ok(_) => {}
                Err(_) => tracing::warn!("回收站过期清理失败，等待下一轮"),
            }
        }
    });
    let limiter: Option<Arc<dyn RateLimiter>> = match &config.redis_url {
        Some(url) => match RedisRateLimiter::new(url) {
            Ok(limiter) => Some(Arc::new(limiter)),
            Err(_) if config.limits.fail_closed => return Err(NetError::Forbidden),
            Err(_) => {
                tracing::warn!("限流后端不可用，放行请求");
                None
            }
        },
        None if config.limits.fail_closed => return Err(NetError::Forbidden),
        None => {
            tracing::warn!("未配置 Redis，限流未启用");
            None
        }
    };
    let mut state = AppState::new(service, auth);
    if let Some(limiter) = limiter {
        state = state.with_rate_limit(limiter, config.limits);
    }
    Ok(if standalone {
        router(state)
    } else {
        router_no_health(state)
    })
}
