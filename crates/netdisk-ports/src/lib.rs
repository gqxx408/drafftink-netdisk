//! # netdisk-ports
//!
//! 校本网盘的 trait 与 DTO。零 I/O、零 FFI：所有数据库、对象存储与身份调用
//! 都通过这里定义的 trait 注入，core 因此可以脱离基础设施做确定性测试。

pub mod dto;
pub mod error;
pub mod identity;
pub mod traits;

pub use dto::*;

pub use error::{NetError, NetResult};
pub use identity::{
    IdentityMappingConfig, IdentityMappingRule, UpstreamIdentity, UpstreamProvider,
    UpstreamProviderKind,
};
pub use traits::{
    CapabilityPort, DriveRepo, EncryptionPort, IdempotencyKey, IdempotencyStore, ObjectStore,
    RateDecision, RateDimension, RateLimitKey, RateLimiter,
};
