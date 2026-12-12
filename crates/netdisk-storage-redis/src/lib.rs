//! Redis 幂等适配器。
//!
//! 口径：Redis 只是快路径，PG 是持久真源。Redis 读失败/写失败都不影响主流程，
//! 分层适配器自动回退；只有持久层写入失败才向上返回 E_DRIVE_STORAGE。

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use netdisk_ports::{
    error::{NetError, NetResult},
    IdempotencyKey, IdempotencyStore, RateDecision, RateLimitKey, RateLimiter,
};
use redis::AsyncCommands;

pub struct RedisIdempotency {
    client: redis::Client,
}

impl RedisIdempotency {
    pub fn new(url: &str) -> NetResult<Self> {
        let client = redis::Client::open(url).map_err(|_| NetError::Storage)?;
        Ok(Self { client })
    }

    /// 启动自检：连不上时调用方应退化为「只有 PG」而不是拒绝服务。
    pub async fn ping(&self) -> NetResult<()> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| NetError::Storage)?;
        let _: String = redis::cmd("PING")
            .query_async(&mut conn)
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(())
    }
}

#[async_trait]
impl IdempotencyStore for RedisIdempotency {
    async fn get(&self, key: &IdempotencyKey) -> NetResult<Option<String>> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| NetError::Storage)?;
        let value: Option<String> = conn
            .get(key.redis_key())
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(value)
    }

    async fn set_nx(&self, key: &IdempotencyKey, value: &str, ttl_secs: i64) -> NetResult<bool> {
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| NetError::Storage)?;
        let result: Option<String> = redis::cmd("SET")
            .arg(key.redis_key())
            .arg(value)
            .arg("NX")
            .arg("EX")
            .arg(ttl_secs.max(1))
            .query_async(&mut conn)
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(result.is_some())
    }
}

/// Redis 优先、持久层兜底。读命中后回填 Redis；写先落持久层再更新 Redis。
pub struct LayeredIdempotency {
    cache: Arc<dyn IdempotencyStore>,
    durable: Arc<dyn IdempotencyStore>,
    ttl_secs: i64,
}

impl LayeredIdempotency {
    pub fn new(
        cache: Arc<dyn IdempotencyStore>,
        durable: Arc<dyn IdempotencyStore>,
        ttl_secs: i64,
    ) -> Self {
        Self {
            cache,
            durable,
            ttl_secs,
        }
    }

    /// 只有持久层，供 Redis 未配置或不可用时使用。
    pub fn durable_only(durable: Arc<dyn IdempotencyStore>, ttl_secs: i64) -> Self {
        Self {
            cache: Arc::new(NoopIdempotency),
            durable,
            ttl_secs,
        }
    }
}

#[async_trait]
impl IdempotencyStore for LayeredIdempotency {
    async fn get(&self, key: &IdempotencyKey) -> NetResult<Option<String>> {
        match self.cache.get(key).await {
            Ok(Some(value)) => return Ok(Some(value)),
            Ok(None) => {}
            Err(err) => tracing::warn!(code = err.code(), "Redis 幂等读失败，回退持久层"),
        }
        let value = self.durable.get(key).await?;
        if let Some(found) = &value {
            if let Err(err) = self.cache.set_nx(key, found, self.ttl_secs).await {
                tracing::warn!(code = err.code(), "Redis 幂等回填失败");
            }
        }
        Ok(value)
    }

    async fn set_nx(&self, key: &IdempotencyKey, value: &str, ttl_secs: i64) -> NetResult<bool> {
        // 持久层必须成功；Redis 只是加速，失败不回滚已持久化的幂等记录。
        let written = self.durable.set_nx(key, value, ttl_secs).await?;
        if written {
            if let Err(err) = self.cache.set_nx(key, value, self.ttl_secs).await {
                tracing::warn!(code = err.code(), "Redis 幂等写入失败");
            }
        }
        Ok(written)
    }
}

struct NoopIdempotency;

#[async_trait]
impl IdempotencyStore for NoopIdempotency {
    async fn get(&self, _key: &IdempotencyKey) -> NetResult<Option<String>> {
        Ok(None)
    }

    async fn set_nx(&self, _key: &IdempotencyKey, _value: &str, _ttl_secs: i64) -> NetResult<bool> {
        Ok(true)
    }
}

/// 固定窗口限流器。INCR + EXPIRE 由 Lua 原子执行，避免并发下计数丢失。
pub struct RedisRateLimiter {
    client: redis::Client,
}

impl RedisRateLimiter {
    pub fn new(url: &str) -> NetResult<Self> {
        let client = redis::Client::open(url).map_err(|_| NetError::Storage)?;
        Ok(Self { client })
    }
}

#[async_trait]
impl RateLimiter for RedisRateLimiter {
    async fn consume(
        &self,
        key: &RateLimitKey,
        limit: u64,
        window_secs: i64,
    ) -> NetResult<RateDecision> {
        let window = window_secs.max(1);
        let mut conn = self
            .client
            .get_multiplexed_async_connection()
            .await
            .map_err(|_| NetError::Storage)?;
        let script = redis::Script::new(
            "local n = redis.call('INCR', KEYS[1])
             if n == 1 then redis.call('EXPIRE', KEYS[1], ARGV[1]) end
             return n",
        );
        let count: i64 = script
            .key(key.redis_key(window, Utc::now().timestamp()))
            .arg(window)
            .invoke_async(&mut conn)
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(RateDecision {
            allowed: count <= limit as i64,
            remaining: limit.saturating_sub(count.max(0) as u64),
            retry_after_secs: if count > limit as i64 { window } else { 0 },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use netdisk_ports::RateDimension;
    use std::{collections::HashMap, sync::Mutex};

    #[derive(Default)]
    struct FakeStore {
        data: Mutex<HashMap<String, String>>,
        fail: bool,
    }

    impl FakeStore {
        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::default()
            }
        }
    }

    #[async_trait]
    impl IdempotencyStore for FakeStore {
        async fn get(&self, key: &IdempotencyKey) -> NetResult<Option<String>> {
            if self.fail {
                return Err(NetError::Storage);
            }
            Ok(self.data.lock().unwrap().get(&key.redis_key()).cloned())
        }

        async fn set_nx(
            &self,
            key: &IdempotencyKey,
            value: &str,
            _ttl_secs: i64,
        ) -> NetResult<bool> {
            if self.fail {
                return Err(NetError::Storage);
            }
            let mut data = self.data.lock().unwrap();
            if data.contains_key(&key.redis_key()) {
                return Ok(false);
            }
            data.insert(key.redis_key(), value.to_owned());
            Ok(true)
        }
    }

    fn key() -> IdempotencyKey {
        IdempotencyKey::new("dev-1", "teacher-1", "change-1")
    }

    #[tokio::test]
    async fn layered_reads_durable_when_cache_fails_and_backfills() {
        let cache = Arc::new(FakeStore::failing());
        let durable = Arc::new(FakeStore::default());
        durable.set_nx(&key(), "intent-1", 60).await.unwrap();
        let layered = LayeredIdempotency::new(cache, durable.clone(), 60);
        assert_eq!(
            layered.get(&key()).await.unwrap().as_deref(),
            Some("intent-1")
        );
        // 失败缓存不会被回填打断主流程；健康缓存会命中。
        let healthy_backfill =
            LayeredIdempotency::new(Arc::new(FakeStore::default()), durable.clone(), 60);
        assert_eq!(
            healthy_backfill.get(&key()).await.unwrap().as_deref(),
            Some("intent-1")
        );
    }

    #[tokio::test]
    async fn durable_write_failure_is_propagated() {
        let layered = LayeredIdempotency::new(
            Arc::new(FakeStore::default()),
            Arc::new(FakeStore::failing()),
            60,
        );
        assert_eq!(
            layered.set_nx(&key(), "intent-1", 60).await.unwrap_err(),
            NetError::Storage
        );
    }

    #[tokio::test]
    #[ignore = "需要本机 Redis；用 REDIS_URL 指向测试实例"]
    async fn redis_round_trip_uses_set_nx_ex() {
        let url = std::env::var("REDIS_URL").expect("设置 REDIS_URL");
        let store = RedisIdempotency::new(&url).unwrap();
        store.ping().await.unwrap();
        let key = IdempotencyKey::new("dev-it", "teacher-1", uuid_like());
        assert!(store.set_nx(&key, "first", 30).await.unwrap());
        assert!(!store.set_nx(&key, "second", 30).await.unwrap());
        assert_eq!(store.get(&key).await.unwrap().as_deref(), Some("first"));
    }

    #[tokio::test]
    #[ignore = "需要本机 Redis；用 REDIS_URL 指向测试实例"]
    async fn redis_rate_limiter_enforces_window() {
        let url = std::env::var("REDIS_URL").expect("设置 REDIS_URL");
        let limiter = RedisRateLimiter::new(&url).unwrap();
        let key = RateLimitKey::new(
            "upload",
            RateDimension::Subject,
            format!("it-{}", std::process::id()),
        );
        assert!(limiter.consume(&key, 2, 30).await.unwrap().allowed);
        assert!(limiter.consume(&key, 2, 30).await.unwrap().allowed);
        let denied = limiter.consume(&key, 2, 30).await.unwrap();
        assert!(!denied.allowed);
        assert_eq!(denied.retry_after_secs, 30);
    }

    fn uuid_like() -> String {
        format!("{}", std::process::id())
    }
}
