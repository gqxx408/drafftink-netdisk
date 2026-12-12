//! 纯规则层：不连库、不发网络、不取时钟。
//! 所有结论只依赖入参，便于在 core 与 API 两侧做同一套判定。

use drafftink_contracts::{Actor, ActorRole};
use netdisk_ports::{
    error::{NetError, NetResult},
    quota_bytes, Sensitivity, DEFAULT_PART_SIZE,
};
use sha2::{Digest, Sha256};

/// SHA-256 十六进制、64 位小写。客户端计算，服务端只校验格式。
pub fn is_content_hash(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

/// ID 只允许安全字符，防止拼进对象 Key 后出现路径穿越或日志注入。
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && id != "."
        && id != ".."
}

/// 内容寻址对象 Key：`d/{school_id}/{owner_hash前8}/{hash前2}/{hash}`。
/// owner_hash 由主体 ID 派生，不直接暴露 `sub`；文件名只存 PostgreSQL。
pub fn object_key(school_id: &str, owner_id: &str, content_hash: &str) -> NetResult<String> {
    if !is_safe_id(school_id) || !is_content_hash(content_hash) {
        return Err(NetError::InvalidArgument);
    }
    if owner_id.is_empty() || owner_id.len() > 256 {
        return Err(NetError::InvalidArgument);
    }
    let owner_hash = hex::encode(Sha256::digest(owner_id.as_bytes()));
    Ok(format!(
        "d/{school_id}/{}/{}/{}",
        &owner_hash[..8],
        &content_hash[..2],
        content_hash
    ))
}

/// 节点名：不允许空、路径分隔符、控制字符与相对路径特殊名。
pub fn is_valid_node_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

pub fn is_valid_mime(mime: &str) -> bool {
    !mime.is_empty() && mime.len() <= 127 && mime.chars().all(|c| !c.is_control() && c != ' ')
}

/// 分片计划。8 MiB 固定上限；小文件单片，空文件也按 1 片处理。
pub fn part_plan(size_bytes: u64) -> (u64, u32, Vec<(u32, u64)>) {
    let part_size = size_bytes.clamp(1, DEFAULT_PART_SIZE);
    let count = if size_bytes == 0 {
        1
    } else {
        size_bytes.div_ceil(part_size) as u32
    };
    let mut parts = Vec::with_capacity(count as usize);
    let mut remaining = size_bytes;
    for n in 1..=count {
        let part = remaining.min(part_size);
        parts.push((n, part));
        remaining -= part;
    }
    (part_size, count, parts)
}

/// FileRef.version_id 的版本标签。应用层层号，不依赖 Silo 版本能力。
pub fn version_label(version: i64) -> String {
    format!("v{version}")
}

/// 审计摘要：只摘要 ID 与动作结果，不摘要名称或内容。
pub fn audit_detail_hash(actor_id: &str, action: &str, resource_id: &str, outcome: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(actor_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(action.as_bytes());
    hasher.update(b"\0");
    hasher.update(resource_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(outcome.as_bytes());
    hex::encode(hasher.finalize())
}

fn can_manage_school(actor: &Actor) -> bool {
    matches!(actor.role, ActorRole::SchoolAdmin | ActorRole::Dean)
}

/// 四道闸门之一：动作能力默认拒绝，只有显式允许的角色可通过。
pub fn can_upload(actor: &Actor) -> bool {
    matches!(
        actor.role,
        ActorRole::Student
            | ActorRole::Teacher
            | ActorRole::ClassTeacher
            | ActorRole::Dean
            | ActorRole::SchoolAdmin
            | ActorRole::AssetAdmin
    ) && actor.is_well_formed()
}

pub fn can_download(actor: &Actor, owner_id: &str) -> bool {
    actor.is_well_formed()
        && (actor.id == owner_id
            || can_manage_school(actor)
            || matches!(actor.role, ActorRole::ClassTeacher | ActorRole::Teacher))
}

pub fn can_mutate_node(actor: &Actor, owner_id: &str) -> bool {
    actor.is_well_formed() && (actor.id == owner_id || can_manage_school(actor))
}

pub fn can_share(actor: &Actor, owner_id: &str) -> bool {
    actor.is_well_formed() && (actor.id == owner_id || can_manage_school(actor))
}

/// 数据域闸门：跨校一律拒绝。家长不因 token 里的 student_id 获得他人文件权限。
pub fn assert_school_scope(actor: &Actor, school_id: &str) -> NetResult<()> {
    if !actor.scope.allows_school(school_id) {
        return Err(NetError::ScopeDenied);
    }
    Ok(())
}

/// 配额预检：按角色口径；无角色口径视为 0，绝不放行。
pub fn ensure_quota(role: ActorRole, used: u64, extra: u64) -> NetResult<()> {
    let quota = quota_bytes(role);
    used.checked_add(extra)
        .filter(|total| *total <= quota)
        .ok_or(NetError::QuotaExceeded)?;
    Ok(())
}

/// 上传敏感级：L4 只允许校级管理/资产域；L3 允许常规上传角色。
pub fn can_upload_sensitivity(role: ActorRole, sensitivity: Sensitivity) -> bool {
    match sensitivity {
        Sensitivity::L1 | Sensitivity::L2 | Sensitivity::L3 => matches!(
            role,
            ActorRole::Student
                | ActorRole::Teacher
                | ActorRole::ClassTeacher
                | ActorRole::Dean
                | ActorRole::SchoolAdmin
                | ActorRole::AssetAdmin
        ),
        Sensitivity::L4 => matches!(
            role,
            ActorRole::Dean | ActorRole::SchoolAdmin | ActorRole::AssetAdmin
        ),
    }
}

/// 双人复核人：L3 需教师/班主任/教务/校管，L4 收紧到教务/校管。
pub fn can_review_sensitivity(actor: &Actor, sensitivity: Sensitivity) -> bool {
    if !actor.is_well_formed() {
        return false;
    }
    match sensitivity {
        Sensitivity::L3 => matches!(
            actor.role,
            ActorRole::Teacher | ActorRole::ClassTeacher | ActorRole::Dean | ActorRole::SchoolAdmin
        ),
        Sensitivity::L4 => matches!(actor.role, ActorRole::Dean | ActorRole::SchoolAdmin),
        _ => false,
    }
}

/// 复核必须与下载人不同、同校且具备对应级别能力。
pub fn assert_dual_review(
    requester: &Actor,
    reviewer: Option<&Actor>,
    sensitivity: Sensitivity,
) -> NetResult<()> {
    if !sensitivity.requires_dual_review() {
        return Ok(());
    }
    let reviewer = reviewer.ok_or(NetError::Forbidden)?;
    if reviewer.id == requester.id
        || !can_review_sensitivity(reviewer, sensitivity)
        || !reviewer.scope.allows_school(&requester.scope.school_id)
    {
        return Err(NetError::Forbidden);
    }
    Ok(())
}

/// 拥有者过滤：管理员/教务可看全校，其余只看自己；家长只能看自己。
pub fn visible_owner(actor: &Actor) -> Option<&str> {
    if can_manage_school(actor) {
        None
    } else {
        Some(&actor.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drafftink_contracts::Scope;

    fn actor(role: ActorRole) -> Actor {
        Actor::new("owner-1", role, Scope::new("school-1"))
    }

    #[test]
    fn object_key_is_content_addressed_and_owner_pseudonymized() {
        let hash = "a".repeat(64);
        let key = object_key("school-1", "teacher-1", &hash).unwrap();
        assert!(key.starts_with("d/school-1/"));
        assert!(key.ends_with(&format!("/aa/{hash}")));
        assert!(!key.contains("teacher-1"));
        assert_eq!(key, object_key("school-1", "teacher-1", &hash).unwrap());
        assert_ne!(key, object_key("school-1", "teacher-2", &hash).unwrap());
        assert!(object_key("../etc", "teacher-1", &hash).is_err());
        assert!(object_key("school-1", "teacher-1", "bad").is_err());
    }

    #[test]
    fn node_name_and_mime_reject_unsafe_input() {
        assert!(is_valid_node_name("作业-01.pdf"));
        for bad in ["", ".", "..", "a/b", "a\\b", "x\0y"] {
            assert!(!is_valid_node_name(bad), "{bad}");
        }
        assert!(is_valid_mime("application/pdf"));
        assert!(!is_valid_mime(""));
        assert!(!is_valid_mime("text/plain x"));
    }

    #[test]
    fn part_plan_covers_exact_bytes() {
        assert_eq!(part_plan(0), (1, 1, vec![(1, 0)]));
        assert_eq!(part_plan(10), (10, 1, vec![(1, 10)]));
        let (size, count, parts) = part_plan(DEFAULT_PART_SIZE + 3);
        assert_eq!(size, DEFAULT_PART_SIZE);
        assert_eq!(count, 2);
        assert_eq!(parts[0], (1, DEFAULT_PART_SIZE));
        assert_eq!(parts[1], (2, 3));
        assert_eq!(
            parts.iter().map(|p| p.1).sum::<u64>(),
            DEFAULT_PART_SIZE + 3
        );
    }

    #[test]
    fn version_label_uses_application_layer_numbering() {
        assert_eq!(version_label(1), "v1");
        assert_eq!(version_label(12), "v12");
    }

    #[test]
    fn sensitivity_rules_are_default_deny() {
        assert!(!Sensitivity::L1.requires_encryption());
        assert!(Sensitivity::L3.requires_encryption());
        assert!(Sensitivity::L4.requires_encryption());
        assert!(Sensitivity::L2.allows_public_share());
        assert!(!Sensitivity::L3.allows_public_share());
        assert!(can_upload_sensitivity(ActorRole::Student, Sensitivity::L3));
        assert!(!can_upload_sensitivity(ActorRole::Student, Sensitivity::L4));
        assert!(can_review_sensitivity(
            &actor(ActorRole::Dean),
            Sensitivity::L4
        ));
        assert!(!can_review_sensitivity(
            &actor(ActorRole::Teacher),
            Sensitivity::L4
        ));
    }

    #[test]
    fn dual_review_requires_distinct_same_school_reviewer() {
        let requester = actor(ActorRole::Student);
        let reviewer = Actor::new("reviewer-1", ActorRole::Teacher, Scope::new("school-1"));
        assert!(assert_dual_review(&requester, Some(&reviewer), Sensitivity::L3).is_ok());
        assert_eq!(
            assert_dual_review(&requester, Some(&requester), Sensitivity::L3),
            Err(NetError::Forbidden)
        );
        assert_eq!(
            assert_dual_review(
                &requester,
                Some(&actor(ActorRole::Student)),
                Sensitivity::L3
            ),
            Err(NetError::Forbidden)
        );
        assert_eq!(
            assert_dual_review(&requester, None, Sensitivity::L3),
            Err(NetError::Forbidden)
        );
        assert!(assert_dual_review(&requester, None, Sensitivity::L2).is_ok());
    }

    #[test]
    fn permission_matrix_is_default_deny() {
        assert!(can_upload(&actor(ActorRole::Student)));
        assert!(!can_upload(&actor(ActorRole::Parent)));
        assert!(can_download(&actor(ActorRole::Teacher), "someone-else"));
        assert!(!can_mutate_node(&actor(ActorRole::Teacher), "someone-else"));
        assert!(can_mutate_node(
            &actor(ActorRole::SchoolAdmin),
            "someone-else"
        ));
        assert!(!can_share(&actor(ActorRole::Parent), "someone-else"));
        assert!(assert_school_scope(&actor(ActorRole::Student), "school-1").is_ok());
        assert_eq!(
            assert_school_scope(&actor(ActorRole::Student), "school-2"),
            Err(NetError::ScopeDenied)
        );
    }

    #[test]
    fn quota_uses_role_budget_and_overflow_is_denied() {
        assert!(ensure_quota(ActorRole::Student, 0, 1).is_ok());
        assert_eq!(
            ensure_quota(ActorRole::Student, quota_bytes(ActorRole::Student), 1),
            Err(NetError::QuotaExceeded)
        );
        assert_eq!(
            ensure_quota(ActorRole::Student, u64::MAX, 1),
            Err(NetError::QuotaExceeded)
        );
    }
}
