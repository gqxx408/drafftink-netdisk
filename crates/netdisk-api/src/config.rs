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
    /// drafftink-id 服务地址；验签走其 JWKS，卡券签发/撤销走其 HTTP 接口。
    /// 本服务不再持有身份签名密钥或本地卡券台账。
    pub id_base_url: String,
    /// 查询卡券撤销状态用的服务账号 token；未配置时所有分享下载一律拒绝。
    pub id_service_token: Option<String>,
    pub issuer: String,
    pub audience: String,
    /// L3+ 独立 KEK 目录，必须与身份服务签名密钥目录不同。
    pub drive_key_dir: PathBuf,
    pub silo: SignConfig,
    /// 未设置时只用 PG 持久层；设置后 Redis 作为快路径，故障自动降级。
    pub redis_url: Option<String>,
    pub idempotency_secs: i64,
    /// 回收站保留天数；超过后由定时任务彻底删除对象与元数据。
    pub trash_retention_days: u64,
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
            id_base_url: env::var("ID_BASE_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8080".to_owned()),
            id_service_token: env::var("ID_SERVICE_TOKEN").ok().filter(|v| !v.is_empty()),
            issuer: env::var("ID_ISSUER").unwrap_or_else(|_| "drafftink-id".to_owned()),
            audience: env::var("NETDISK_AUDIENCE").unwrap_or_else(|_| "drive".to_owned()),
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
            trash_retention_days: env_num("NETDISK_TRASH_RETENTION_DAYS", 30)?,
            limits: RateLimits::from_env()?,
            migrate_on_start: env::var("NETDISK_MIGRATE")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
        };
        // 独立密钥是隔离红线：部署中若仍配置 ID_KEY_DIR，网盘 KEK 目录不得与其相同。
        if let Ok(id_key_dir) = env::var("ID_KEY_DIR") {
            if config.drive_key_dir == id_key_dir {
                return Err(NetError::InvalidArgument);
            }
        }
        Ok(config)
    }
}
