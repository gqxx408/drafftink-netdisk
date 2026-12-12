//! netdisk-api 可执行文件。

use std::{net::SocketAddr, process::ExitCode, sync::Arc};

use axum::serve;
use drafftink_id::{token::TokenService, KeyRing, SqliteStore};
use netdisk_api::{router, AppState, Config, IdCapabilityAdapter};
use netdisk_core::{DriveService, RepoIdempotency, TtlConfig};
use netdisk_crypto::DriveKeyRing;
use netdisk_ports::{error::NetError, IdempotencyStore, RateLimiter};
use netdisk_storage_pg::PgRepo;
use netdisk_storage_redis::{LayeredIdempotency, RedisIdempotency, RedisRateLimiter};
use netdisk_storage_s3::S3ObjectStore;
use tokio::net::TcpListener;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let config = match Config::from_env() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("配置缺失，启动失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };

    let repo = match PgRepo::connect(&config.database_url).await {
        Ok(repo) => repo,
        Err(err) => {
            eprintln!("数据库连接失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    if config.migrate_on_start && repo.migrate().await.is_err() {
        eprintln!("数据库迁移失败：{}", NetError::Storage.code());
        return ExitCode::FAILURE;
    }

    let objects = match S3ObjectStore::new(config.silo.clone()) {
        Ok(store) => store,
        Err(err) => {
            eprintln!("对象存储初始化失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    let store = match SqliteStore::open(&config.capability_db) {
        Ok(store) => Arc::new(store),
        Err(err) => {
            eprintln!("卡券存储初始化失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    // 身份服务必须先启动并生成密钥；网盘只验签，绝不自行生成一套密钥。
    if !config.key_dir.join("current.pk8").exists() {
        eprintln!(
            "RS256 密钥环不存在，请先启动 drafftink-id：{}",
            config.key_dir.display()
        );
        return ExitCode::FAILURE;
    }
    let keys = match KeyRing::open(&config.key_dir) {
        Ok(keys) => Arc::new(keys),
        Err(err) => {
            eprintln!("RS256 密钥环打开失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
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
    let drive_keys = match DriveKeyRing::open(&config.drive_key_dir) {
        Ok(keys) => Arc::new(keys),
        Err(err) => {
            eprintln!("L3+ 独立密钥环初始化失败：{}", err.code());
            return ExitCode::FAILURE;
        }
    };
    let service = Arc::new(
        DriveService::new(repo, Arc::new(objects), capabilities)
            .with_idempotency(idempotency)
            .with_encryption(drive_keys)
            .with_ttl(TtlConfig {
                idempotency_secs: config.idempotency_secs,
                ..TtlConfig::default()
            }),
    );
    // 限流与幂等共用 Redis URL；限流故障默认放行，fail-closed 模式直接拒绝启动。
    let limiter: Option<Arc<dyn RateLimiter>> = match &config.redis_url {
        Some(url) => match RedisRateLimiter::new(url) {
            Ok(limiter) => Some(Arc::new(limiter)),
            Err(_) => {
                if config.limits.fail_closed {
                    eprintln!("限流后端不可用且启用了 fail-closed，拒绝启动");
                    return ExitCode::FAILURE;
                }
                tracing::warn!("限流后端不可用，放行请求");
                None
            }
        },
        None => {
            if config.limits.fail_closed {
                eprintln!("未配置 NETDISK_REDIS_URL 且启用了 fail-closed，拒绝启动");
                return ExitCode::FAILURE;
            }
            tracing::warn!("未配置 Redis，限流未启用");
            None
        }
    };
    let mut state = AppState::new(service, tokens, config.audience.clone());
    if let Some(limiter) = limiter {
        state = state.with_rate_limit(limiter, config.limits);
    }
    let app = router(state);

    let listener = match TcpListener::bind(&config.bind).await {
        Ok(listener) => listener,
        Err(_) => {
            eprintln!("监听地址不可用：{}", config.bind);
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(address = %config.bind, "drafftink-netdisk 已启动");
    if serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
