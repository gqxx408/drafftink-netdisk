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
        config.validate(
            env_flag("NETDISK_ALLOW_INSECURE_PUBLIC_ENDPOINT"),
            env_flag("NETDISK_ALLOW_INSECURE_REDIS"),
        )?;
        Ok(config)
    }

    /// 生产安全基线守卫：拒绝模板占位凭据、公网明文预签名端点与无密码的远程 Redis。
    /// 只打印违规原因，绝不输出任何凭据值；受控内网可用显式逃生舱开关豁免明文检查。
    pub fn validate(
        &self,
        allow_insecure_public: bool,
        allow_insecure_redis: bool,
    ) -> NetResult<()> {
        let reject = |reason: &str| -> NetResult<()> {
            eprintln!("配置校验失败：{reason}（不输出任何凭据值）");
            Err(NetError::InvalidArgument)
        };

        if is_placeholder_secret(&self.silo.access_key)
            || is_placeholder_secret(&self.silo.secret_key)
            || self.silo.access_key == self.silo.secret_key
        {
            return reject("SILO_ACCESS_KEY / SILO_SECRET_KEY 仍为模板占位值或相同，请更换强凭据");
        }
        if is_placeholder_secret(&self.database_url) {
            return reject("DATABASE_URL 仍包含模板占位密码，请更换强凭据");
        }
        if let Some(redis_url) = &self.redis_url {
            if is_placeholder_secret(redis_url) {
                return reject("NETDISK_REDIS_URL 仍包含模板占位密码，请更换强凭据");
            }
            if !allow_insecure_redis && redis_url_is_insecure(redis_url) {
                return reject(
                    "非本机 Redis 未启用密码或 TLS；请设置 REDIS_PASSWORD 或使用 rediss://",
                );
            }
        } else if self.limits.fail_closed {
            return reject("NETDISK_RATE_FAIL_CLOSED=1 要求配置 NETDISK_REDIS_URL");
        }
        if let Some(public_host) = &self.silo.public_host {
            if !allow_insecure_public && public_endpoint_is_plaintext_remote(public_host) {
                return reject(
                    "SILO_PUBLIC_ENDPOINT_HOST 指向公网 http；请使用 TLS 反代与 https 域名",
                );
            }
        }
        Ok(())
    }
}

fn env_flag(name: &str) -> bool {
    env::var(name).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn is_placeholder_secret(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    // 把连字符与下划线归一，覆盖 CHANGE_ME / change-me / changeMe 等模板占位写法。
    let normalized = lower.replace(['_', '-'], "");
    const PLACEHOLDERS: &[&str] = &["changeme", "replacewith", "yourpassword", "placeholder"];
    PLACEHOLDERS.iter().any(|p| normalized.contains(p))
        || lower.starts_with('<')
        || lower.ends_with('>')
}

fn is_loopback_host(hostname: &str) -> bool {
    let host = hostname.trim_matches(|c| c == '[' || c == ']');
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

fn host_of_authority(authority: &str) -> &str {
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    if host_port.starts_with('[') {
        return host_port
            .split(']')
            .next()
            .unwrap_or(host_port)
            .trim_start_matches('[');
    }
    host_port.split(':').next().unwrap_or(host_port)
}

fn redis_url_is_insecure(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("redis://")
        .or_else(|| url.strip_prefix("rediss://"))
    else {
        return true;
    };
    let tls = url.starts_with("rediss://");
    let authority = rest.split('/').next().unwrap_or(rest);
    let has_password = authority
        .split_once('@')
        .is_some_and(|(userinfo, _)| userinfo.contains(':'));
    if tls || has_password {
        return false;
    }
    !is_loopback_host(host_of_authority(authority))
}

fn public_endpoint_is_plaintext_remote(raw: &str) -> bool {
    let Some(rest) = raw.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    !is_loopback_host(host_of_authority(authority))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secure_config() -> Config {
        Config {
            bind: "127.0.0.1:8080".into(),
            database_url: "postgres://myuser:9f3a1c@127.0.0.1:5432/mydb".into(),
            id_base_url: "http://127.0.0.1:8081".into(),
            id_service_token: Some("service-token".into()),
            issuer: "drafftink-id".into(),
            audience: "drive".into(),
            drive_key_dir: PathBuf::from("./netdisk-keys"),
            silo: SignConfig {
                endpoint_host: "http://127.0.0.1:9000".into(),
                public_host: Some("https://drive.example.edu".into()),
                bucket: "drafftink".into(),
                region: "us-east-1".into(),
                access_key: "silo-operator".into(),
                secret_key: "a1b2c3d4e5f6a1b2c3d4e5f6".into(),
            },
            redis_url: Some("redis://:9f3a1c@redis:6379/0".into()),
            idempotency_secs: 7 * 24 * 3600,
            trash_retention_days: 30,
            limits: RateLimits {
                fail_closed: true,
                ..RateLimits::default()
            },
            migrate_on_start: false,
        }
    }

    #[test]
    fn secure_config_passes_baseline() {
        assert!(secure_config().validate(false, false).is_ok());
    }

    #[test]
    fn placeholder_credentials_are_rejected() {
        let mut cfg = secure_config();
        cfg.silo.secret_key = "CHANGE_ME_SILO_SECRET_KEY".into();
        assert!(cfg.validate(false, false).is_err());

        let mut cfg = secure_config();
        cfg.database_url = "postgres://myuser:change-me@127.0.0.1:5432/mydb".into();
        assert!(cfg.validate(false, false).is_err());

        let mut cfg = secure_config();
        cfg.redis_url = Some("redis://:replace-with@redis:6379/0".into());
        assert!(cfg.validate(false, false).is_err());

        let mut cfg = secure_config();
        cfg.silo.secret_key = cfg.silo.access_key.clone();
        assert!(cfg.validate(false, false).is_err());
    }

    #[test]
    fn remote_plaintext_public_endpoint_requires_explicit_opt_in() {
        let mut cfg = secure_config();
        cfg.silo.public_host = Some("http://drive.example.edu".into());
        assert!(cfg.validate(false, false).is_err());
        assert!(cfg.validate(true, false).is_ok());

        cfg.silo.public_host = Some("http://localhost:9000".into());
        assert!(cfg.validate(false, false).is_ok());

        cfg.silo.public_host = None;
        assert!(cfg.validate(false, false).is_ok());
    }

    #[test]
    fn remote_redis_requires_password_or_tls() {
        let mut cfg = secure_config();
        cfg.redis_url = Some("redis://redis:6379/0".into());
        assert!(cfg.validate(false, false).is_err());
        assert!(cfg.validate(false, true).is_ok());

        cfg.redis_url = Some("redis://localhost:6379/0".into());
        assert!(cfg.validate(false, false).is_ok());

        cfg.redis_url = Some("rediss://redis:6380/0".into());
        assert!(cfg.validate(false, false).is_ok());
    }

    #[test]
    fn fail_closed_requires_redis() {
        let mut cfg = secure_config();
        cfg.redis_url = None;
        assert!(cfg.validate(false, false).is_err());
        cfg.limits.fail_closed = false;
        assert!(cfg.validate(false, false).is_ok());
    }
}
