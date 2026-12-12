//! 运行配置。签名密钥由 drafftink-id 的 KeyRing 管理，本服务不持有私钥材料。

use std::{env, path::PathBuf};

use netdisk_ports::error::{NetError, NetResult};
use netdisk_storage_s3::SignConfig;

/// 按动作分档的限流口径：(主体阈值, IP 阈值)，任一维度超限即拒绝。
#[derive(Clone, Copy, Debug)]
pub struct RateLimits {
    pub window_secs: i64,
    pub upload: (u64, u64),
    pub download: (u64, u64),
    pub share: (u64, u64),
    pub mutate: (u64, u64),
    pub other: (u64, u64),
    /// Redis 故障时的策略；默认放行以保证可用性，严格环境可开 fail-closed。
    pub fail_closed: bool,
}

impl Default for RateLimits {
    fn default() -> Self {
        Self {
            window_secs: 60,
            upload: (30, 60),
            download: (120, 240),
            share: (20, 40),
            mutate: (60, 120),
            other: (120, 240),
            fail_closed: false,
        }
    }
}

impl RateLimits {
    pub fn for_action(&self, action: &str) -> (u64, u64) {
        match action {
            "upload" => self.upload,
            "download" => self.download,
            "share" => self.share,
            "mutate" => self.mutate,
            _ => self.other,
        }
    }

    fn from_env() -> NetResult<Self> {
        let base = Self::default();
        let pair = |name: &str, fallback: (u64, u64)| -> NetResult<(u64, u64)> {
            Ok((
                env_num(&format!("{name}_SUBJECT"), fallback.0)?,
                env_num(&format!("{name}_IP"), fallback.1)?,
            ))
        };
        Ok(Self {
            window_secs: env_num("NETDISK_RATE_WINDOW_SECS", base.window_secs as u64)? as i64,
            upload: pair("NETDISK_RATE_UPLOAD", base.upload)?,
            download: pair("NETDISK_RATE_DOWNLOAD", base.download)?,
            share: pair("NETDISK_RATE_SHARE", base.share)?,
            mutate: pair("NETDISK_RATE_MUTATE", base.mutate)?,
            other: pair("NETDISK_RATE_OTHER", base.other)?,
            fail_closed: env::var("NETDISK_RATE_FAIL_CLOSED")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub database_url: String,
    /// 与 drafftink-id 共享的 RS256 密钥环目录（只用于验签，不生成新密钥）。
    pub key_dir: PathBuf,
    pub issuer: String,
    pub audience: String,
    pub capability_db: String,
    /// L3+ 独立 KEK 目录，必须与 ID_KEY_DIR 不同。
    pub drive_key_dir: PathBuf,
    pub silo: SignConfig,
    /// 未设置时只用 PG 持久层；设置后 Redis 作为快路径，故障自动降级。
    pub redis_url: Option<String>,
    pub idempotency_secs: i64,
    pub limits: RateLimits,
    pub migrate_on_start: bool,
}

fn required(name: &str) -> NetResult<String> {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or(NetError::InvalidArgument)
}

fn env_num(name: &str, default: u64) -> NetResult<u64> {
    match env::var(name) {
        Ok(raw) => raw.parse::<u64>().map_err(|_| NetError::InvalidArgument),
        Err(_) => Ok(default),
    }
}

impl Config {
    pub fn from_env() -> NetResult<Self> {
        let config = Self {
            bind: env::var("NETDISK_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_owned()),
            database_url: required("DATABASE_URL")?,
            key_dir: env::var("ID_KEY_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("drafftink-id-keys")),
            issuer: env::var("ID_ISSUER").unwrap_or_else(|_| "drafftink-id".to_owned()),
            audience: env::var("NETDISK_AUDIENCE").unwrap_or_else(|_| "drive".to_owned()),
            capability_db: env::var("CAPABILITY_DB")
                .unwrap_or_else(|_| "./netdisk-capabilities.db".to_owned()),
            drive_key_dir: env::var("NETDISK_KEY_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("./netdisk-keys")),
            silo: SignConfig {
                endpoint_host: required("SILO_ENDPOINT_HOST")?,
                public_host: env::var("SILO_PUBLIC_ENDPOINT_HOST")
                    .ok()
                    .filter(|v| !v.is_empty()),
                bucket: required("SILO_BUCKET")?,
                region: env::var("SILO_REGION").unwrap_or_else(|_| "us-east-1".to_owned()),
                access_key: required("SILO_ACCESS_KEY")?,
                secret_key: required("SILO_SECRET_KEY")?,
            },
            redis_url: env::var("NETDISK_REDIS_URL").ok().filter(|v| !v.is_empty()),
            idempotency_secs: match env::var("NETDISK_IDEM_TTL_SECS") {
                Ok(raw) => raw.parse::<i64>().map_err(|_| NetError::InvalidArgument)?,
                Err(_) => 7 * 24 * 3600,
            },
            limits: RateLimits::from_env()?,
            migrate_on_start: env::var("NETDISK_MIGRATE")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        };
        // 独立密钥是隔离红线：不得复用身份服务的签名密钥目录。
        if config.drive_key_dir == config.key_dir {
            return Err(NetError::InvalidArgument);
        }
        Ok(config)
    }
}
