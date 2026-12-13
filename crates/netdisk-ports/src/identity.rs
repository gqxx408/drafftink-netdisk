//! 上游身份对接端口（LDAP / OIDC / 企微）。
//!
//! 现有本地身份由 `drafftink-id` 的 RS256/JWKS 承担；本模块只负责把**外部身份源**
//! 认证出的用户映射成本地 `Actor`，再由组装层签发本地 JWT。
//! 安全红线：
//! - 默认拒绝——未命中任何白名单映射的上游身份一律不得获得本地角色；
//! - ID 不信任——上游 subject 只作为映射输入，不直接作为本地 actor id（需加 provider 前缀）；
//! - 无 I/O——本模块只有 trait 与纯映射函数，真实 LDAP/OIDC/企微调用由注入方实现。

use async_trait::async_trait;
use drafftink_contracts::{Actor, ActorRole, Scope};
use serde::{Deserialize, Serialize};

use crate::error::{NetError, NetResult};

/// 上游身份类型。按当前部署环境选择，配置驱动，不做自动探测。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamProviderKind {
    Ldap,
    Oidc,
    WeCom,
}

/// 上游认证后的规范化身份（不含凭据；凭据只在 provider 实现内部短暂存在）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpstreamIdentity {
    pub provider: UpstreamProviderKind,
    /// 上游唯一主体 id（LDAP dn / OIDC sub / 企微 userid）。
    pub subject: String,
    /// 邮箱或账号名，用于域匹配；可为空（企微可能只有 userid）。
    pub principal: Option<String>,
    /// 上游声称的学校标识（如 OIDC tenant / 企微 corp 部门域）。仅作提示，
    /// 真正 school_id 必须来自白名单映射，不直接信任上游声明。
    pub school_hint: Option<String>,
    /// 上游组/部门 DN 列表，用于角色映射。
    pub groups: Vec<String>,
}

/// 上游认证端口。真实实现负责 TLS、凭据校验与超时，失败返回 `NetError::Forbidden`。
#[async_trait]
pub trait UpstreamProvider: Send + Sync {
    fn kind(&self) -> UpstreamProviderKind;
    /// 用上游凭据（密码 / authorization code / 企微 code）换取规范化身份。
    async fn authenticate(&self, credential: &str) -> NetResult<UpstreamIdentity>;
}

/// 单条映射规则：主体域或组 DN 命中时，赋予固定 school_id + role。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityMappingRule {
    /// principal 邮箱后缀（大小写不敏感，如 `school-1.edu.cn`）；
    /// 或组 DN 精确匹配（以 `group:` 前缀区分）。
    pub match_key: String,
    pub school_id: String,
    pub role: ActorRole,
}

/// 映射配置。默认拒绝：规则为空时任何上游身份都不得进入。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityMappingConfig {
    pub rules: Vec<IdentityMappingRule>,
}

impl IdentityMappingConfig {
    /// 把上游身份映射为本地 Actor。
    ///
    /// 匹配顺序（先到先得，确定性）：
    /// 1. `group:<dn>` 规则：上游 groups 精确命中；
    /// 2. 邮箱域规则：principal 的 `@` 后缀与 match_key 相等（忽略大小写）。
    ///
    /// 本地 actor id 加 provider 前缀，避免不同来源的相同 subject 撞号。
    /// 未命中任何规则 → `NetError::Forbidden`（默认拒绝）。
    pub fn map(&self, identity: &UpstreamIdentity) -> NetResult<Actor> {
        // 两轮匹配实现文档承诺的优先级：组规则（更具体）优先于邮箱域规则。
        let group_match = self.rules.iter().find(|r| {
            r.match_key
                .strip_prefix("group:")
                .is_some_and(|dn| identity.groups.iter().any(|g| g == dn))
        });
        let domain_match = self.rules.iter().find(|r| {
            !r.match_key.starts_with("group:")
                && identity
                    .principal
                    .as_deref()
                    .and_then(|p| p.rsplit_once('@'))
                    .is_some_and(|(_, domain)| domain.eq_ignore_ascii_case(&r.match_key))
        });
        let matched = group_match.or(domain_match).ok_or(NetError::Forbidden)?;

        if matched.school_id.is_empty() || identity.subject.is_empty() {
            return Err(NetError::Forbidden);
        }
        let prefix = match identity.provider {
            UpstreamProviderKind::Ldap => "ldap",
            UpstreamProviderKind::Oidc => "oidc",
            UpstreamProviderKind::WeCom => "wecom",
        };
        Ok(Actor::new(
            format!("{prefix}:{}", identity.subject),
            matched.role,
            Scope::new(&matched.school_id),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> UpstreamIdentity {
        UpstreamIdentity {
            provider: UpstreamProviderKind::Oidc,
            subject: "s-123".into(),
            principal: Some("teacher@school-1.edu.cn".into()),
            school_hint: Some("evil-school".into()), // 故意给假提示，映射不得信任
            groups: vec!["cn=teachers,ou=school1".into()],
        }
    }

    fn config() -> IdentityMappingConfig {
        IdentityMappingConfig {
            rules: vec![
                IdentityMappingRule {
                    match_key: "school-1.edu.cn".into(),
                    school_id: "school-1".into(),
                    role: ActorRole::Teacher,
                },
                IdentityMappingRule {
                    match_key: "group:cn=admins,ou=school1".into(),
                    school_id: "school-1".into(),
                    role: ActorRole::SchoolAdmin,
                },
            ],
        }
    }

    #[test]
    fn empty_config_denies_everything() {
        let cfg = IdentityMappingConfig::default();
        assert_eq!(cfg.map(&identity()), Err(NetError::Forbidden));
    }

    #[test]
    fn domain_rule_maps_to_local_actor_without_trusting_school_hint() {
        let actor = config().map(&identity()).unwrap();
        assert_eq!(actor.id.as_str(), "oidc:s-123");
        assert_eq!(actor.role, ActorRole::Teacher);
        assert_eq!(actor.scope.school_id, "school-1"); // 不是 evil-school
    }

    #[test]
    fn group_rule_takes_precedence_and_is_exact() {
        let mut id = identity();
        id.groups = vec!["cn=admins,ou=school1".into()];
        let actor = config().map(&id).unwrap();
        assert_eq!(actor.role, ActorRole::SchoolAdmin);

        // 组 DN 必须精确匹配，子串不行；清掉 principal 排除域规则兜底。
        id.groups = vec!["cn=admins,ou=school1,extra".into()];
        id.principal = None;
        assert_eq!(config().map(&id), Err(NetError::Forbidden));
    }

    #[test]
    fn unknown_domain_is_denied() {
        let mut id = identity();
        id.principal = Some("someone@unknown.edu".into());
        assert_eq!(config().map(&id), Err(NetError::Forbidden));
    }

    #[test]
    fn missing_principal_can_still_match_group() {
        let mut id = identity();
        id.principal = None;
        id.groups = vec!["cn=admins,ou=school1".into()];
        assert_eq!(config().map(&id).unwrap().role, ActorRole::SchoolAdmin);
    }
}
