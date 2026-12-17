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
use drafftink_id::{token::TokenService, IdError, KeyRing, SqliteStore};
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

pub fn map_id_error(err: IdError) -> NetError {
    match err {
        IdError::InvalidArgument => NetError::InvalidArgument,
        IdError::Unauthorized | IdError::Token => NetError::Unauthorized,
        IdError::Forbidden => NetError::Forbidden,
        IdError::NotFound => NetError::NotFound,
        IdError::Conflict => NetError::UploadConflict,
        IdError::Storage | IdError::Internal => NetError::Internal,
        _ => NetError::Internal,
    }
}

/// 用 drafftink-id 的 TokenService 完成验签与 scope 解析；能力卡券撤销状态共用身份服务表。
pub struct IdCapabilityAdapter {
    tokens: Arc<TokenService>,
    store: Arc<SqliteStore>,
}

impl IdCapabilityAdapter {
    pub fn new(tokens: Arc<TokenService>, store: Arc<SqliteStore>) -> Self {
        Self { tokens, store }
    }
}

#[async_trait]
impl CapabilityPort for IdCapabilityAdapter {
    async fn issue_share(
        &self,
        actor: &Actor,
        file_id: &str,
        permission: Capability,
        ttl_secs: i64,
    ) -> NetResult<(String, CapabilityClaims)> {
        let (issued, claims) = self
            .tokens
            .issue_capability(actor, "drive", permission, Some(file_id), Some(ttl_secs))
            .map_err(map_id_error)?;
        self.store
            .insert_capability(&claims, &actor.id)
            .map_err(map_id_error)?;
        Ok((issued.token, claims))
    }

    async fn verify_share(&self, token: &str, file_id: &str) -> NetResult<CapabilityClaims> {
        let claims = self
            .tokens
            .verify_capability(token, "drive", Some(file_id))
            .map_err(map_id_error)?;
        let record = self
            .store
            .get_capability(&claims.jti)
            .map_err(map_id_error)?
            .ok_or(NetError::CapabilityExpired)?;
        if record.revoked_at.is_some() {
            return Err(NetError::CapabilityExpired);
        }
        Ok(claims)
    }

    async fn revoke_share(&self, jti: &str) -> NetResult<()> {
        match self.store.revoke_capability(jti, Utc::now()) {
            Ok(()) | Err(IdError::NotFound) => Ok(()),
            Err(err) => Err(map_id_error(err)),
        }
    }
}

pub struct AppState<R, O, C> {
    pub service: Arc<DriveService<R, O, C>>,
    pub tokens: Arc<TokenService>,
    pub audience: String,
    pub limiter: Option<Arc<dyn RateLimiter>>,
    pub limits: RateLimits,
}

impl<R, O, C> Clone for AppState<R, O, C> {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            tokens: self.tokens.clone(),
            audience: self.audience.clone(),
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
    pub fn new(
        service: Arc<DriveService<R, O, C>>,
        tokens: Arc<TokenService>,
        audience: impl Into<String>,
    ) -> Self {
        Self {
            service,
            tokens,
            audience: audience.into(),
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

fn current_actor<R, O, C>(state: &AppState<R, O, C>, headers: &HeaderMap) -> NetResult<Actor>
where
    R: DriveRepo + 'static,
    O: ObjectStore,
    C: CapabilityPort,
{
    let token = bearer(headers)?;
    state
        .tokens
        .verify_access(&token, &state.audience)
        .map_err(map_id_error)
}

fn rate_action(method: &Method, path: &str) -> &'static str {
    if path.contains("/download-url") {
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
        match state.tokens.verify_access(raw_token, &state.audience) {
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
            "/api/drive/files/{id}/versions",
            get(list_versions).post(activate_version),
        )
        .route("/api/drive/nodes", get(list_nodes).post(mutate_node))
        .route("/api/drive/nodes/{id}", delete(delete_node))
        .route("/api/drive/nodes/{id}/restore", post(restore_node))
        .route("/api/drive/shares", post(create_share))
        .route("/api/drive/shares/{jti}/revoke", post(revoke_share))
        .route("/api/drive/events", get(events));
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
    // L3+ 双人复核：第二个人必须用自己签发的 Bearer token，不能只传主体 ID。
    let reviewer = headers
        .get("x-drafftink-reviewer")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|token| {
            state
                .tokens
                .verify_access(token.trim(), &state.audience)
                .ok()
        });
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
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
    let actor = current_actor(&state, &headers)?;
    Ok(Json(
        state
            .service
            .create_share(&actor, req)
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
    let actor = current_actor(&state, &headers)?;
    state
        .service
        .revoke_share(&actor, &jti)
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
    let actor = current_actor(&state, &headers)?;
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

/// 按配置组装网盘模块 Router，供独立二进制与四合一网关共用。
///
/// 保留所有安全红线：身份密钥环必须来自 id（绝不自行生成）、L3+ 独立密钥环、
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
    if let Some(parent) = std::path::Path::new(&config.capability_db).parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            tracing::error!(path = %parent.display(), error = ?err, "capability SQLite 目录创建失败");
            return Err(NetError::Storage);
        }
    }
    if let Err(err) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&config.capability_db)
    {
        tracing::error!(path = %config.capability_db, error = ?err, "capability SQLite 文件创建失败");
        return Err(NetError::Storage);
    }
    let store = match SqliteStore::open(&config.capability_db) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            tracing::error!(path = %config.capability_db, error = ?err, "capability SQLite 初始化失败");
            return Err(NetError::Storage);
        }
    };
    // 网盘只验签，绝不自行生成一套密钥；没有 id 密钥环就拒绝启动。
    if !config.key_dir.join("current.pk8").exists() {
        tracing::error!(path = %config.key_dir.display(), "RS256 密钥环不存在，需先启动 drafftink-id");
        return Err(NetError::Forbidden);
    }
    let keys = Arc::new(KeyRing::open(&config.key_dir).map_err(|_| NetError::Storage)?);
    let tokens = Arc::new(TokenService::new(
        keys,
        config.issuer.clone(),
        900,
        3600,
        vec![config.audience.clone()],
    ));
    let capabilities = Arc::new(IdCapabilityAdapter::new(tokens.clone(), store));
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
                ..TtlConfig::default()
            }),
    );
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
    let mut state = AppState::new(service, tokens, config.audience.clone());
    if let Some(limiter) = limiter {
        state = state.with_rate_limit(limiter, config.limits);
    }
    Ok(if standalone {
        router(state)
    } else {
        router_no_health(state)
    })
}
