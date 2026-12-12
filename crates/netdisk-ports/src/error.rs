//! 稳定错误码。§5：码稳定，调用方按 code 分支；§6：消息不含密钥或连接串。

use drafftink_contracts::{ContractError, ErrorPayload};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum NetError {
    #[error("E_DRIVE_UNAUTHORIZED: 身份未通过验证")]
    Unauthorized,
    #[error("E_DRIVE_FORBIDDEN: 动作未被授权")]
    Forbidden,
    #[error("E_DRIVE_SCOPE_DENIED: 数据域不匹配")]
    ScopeDenied,
    #[error("E_DRIVE_NOT_FOUND: 资源不存在")]
    NotFound,
    #[error("E_DRIVE_INVALID_ARGUMENT: 参数无效")]
    InvalidArgument,
    #[error("E_DRIVE_QUOTA_EXCEEDED: 配额不足")]
    QuotaExceeded,
    #[error("E_DRIVE_UPLOAD_CONFLICT: 上传状态冲突")]
    UploadConflict,
    #[error("E_DRIVE_CAPABILITY_EXPIRED: 分享卡券无效或已过期")]
    CapabilityExpired,
    #[error("E_DRIVE_CONTENT_HASH_MISMATCH: 内容哈希校验失败")]
    ContentHashMismatch,
    #[error("E_DRIVE_NAME_CONFLICT: 同目录同名节点已存在")]
    NameConflict,
    #[error("E_DRIVE_RATE_LIMITED: 请求过于频繁，请稍后重试")]
    RateLimited,
    #[error("E_DRIVE_STORAGE: 存储后端不可用")]
    Storage,
    #[error("E_DRIVE_INTERNAL: 内部错误")]
    Internal,
}

impl NetError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized => "E_DRIVE_UNAUTHORIZED",
            Self::Forbidden => "E_DRIVE_FORBIDDEN",
            Self::ScopeDenied => "E_DRIVE_SCOPE_DENIED",
            Self::NotFound => "E_DRIVE_NOT_FOUND",
            Self::InvalidArgument => "E_DRIVE_INVALID_ARGUMENT",
            Self::QuotaExceeded => "E_DRIVE_QUOTA_EXCEEDED",
            Self::UploadConflict => "E_DRIVE_UPLOAD_CONFLICT",
            Self::CapabilityExpired => "E_DRIVE_CAPABILITY_EXPIRED",
            Self::ContentHashMismatch => "E_DRIVE_CONTENT_HASH_MISMATCH",
            Self::NameConflict => "E_DRIVE_NAME_CONFLICT",
            Self::RateLimited => "E_DRIVE_RATE_LIMITED",
            Self::Storage => "E_DRIVE_STORAGE",
            Self::Internal => "E_DRIVE_INTERNAL",
        }
    }

    pub fn payload(&self) -> ErrorPayload {
        ErrorPayload {
            code: self.code().to_owned(),
            message: self.to_string(),
        }
    }
}

impl From<ContractError> for NetError {
    fn from(value: ContractError) -> Self {
        match value {
            ContractError::ScopeDenied => Self::ScopeDenied,
            ContractError::CapabilityExpired
            | ContractError::Expired
            | ContractError::AudienceMismatch
            | ContractError::IssuerMismatch => Self::Unauthorized,
            _ => Self::InvalidArgument,
        }
    }
}

pub type NetResult<T> = Result<T, NetError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_and_messages_are_redacted() {
        let all = [
            NetError::Unauthorized,
            NetError::Forbidden,
            NetError::ScopeDenied,
            NetError::NotFound,
            NetError::InvalidArgument,
            NetError::QuotaExceeded,
            NetError::UploadConflict,
            NetError::CapabilityExpired,
            NetError::ContentHashMismatch,
            NetError::NameConflict,
            NetError::RateLimited,
            NetError::Storage,
            NetError::Internal,
        ];
        let mut codes: Vec<&str> = all.iter().map(NetError::code).collect();
        codes.sort_unstable();
        let n = codes.len();
        codes.dedup();
        assert_eq!(n, codes.len());
        for err in all {
            let p = err.payload();
            let lower = p.message.to_ascii_lowercase();
            assert!(!lower.contains("secret"));
            assert!(!lower.contains("password"));
            assert!(!lower.contains("postgres"));
            assert!(!lower.contains("minio"));
        }
    }
}
