//! 客户端纯逻辑层：同步状态机、分片计划、冲突命名与重试判定。零 I/O。

use drive_ports::{DriveError, DriveResult, UploadStatus};

pub const DEFAULT_PART_SIZE: u64 = 8 * 1024 * 1024;

/// 分片计划：与服务端 part_plan 口径一致，最后一片为剩余字节。
pub fn part_plan(size_bytes: u64, part_size: u64) -> Vec<(u32, u64)> {
    if size_bytes == 0 || part_size == 0 {
        return Vec::new();
    }
    let mut parts = Vec::new();
    let mut offset = 0u64;
    let mut number = 1u32;
    while offset < size_bytes {
        let len = part_size.min(size_bytes - offset);
        parts.push((number, len));
        offset += len;
        number += 1;
    }
    parts
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadEvent {
    Start,
    Hashed,
    Granted,
    PartUploaded,
    Completing,
    Finished,
    Failed,
    Retry,
    Cancel,
}

/// 显式状态机：取消在终态之外都允许；终态不可自行跳回。
pub fn transition(current: UploadStatus, event: UploadEvent) -> DriveResult<UploadStatus> {
    use UploadEvent as E;
    use UploadStatus as S;
    if event == E::Cancel {
        return match current {
            S::Done | S::Failed | S::Cancelled => Err(DriveError::conflict("终态不可取消")),
            _ => Ok(S::Cancelled),
        };
    }
    let next = match (current, event) {
        (S::Queued, E::Start | E::Retry) => S::Hashing,
        (S::Hashing, E::Hashed) => S::Uploading,
        (S::Uploading, E::Granted | E::PartUploaded) => S::Uploading,
        (S::Uploading, E::Completing) => S::Completing,
        (S::Completing, E::Finished) => S::Done,
        (_, E::Failed) => S::Failed,
        (S::Failed, E::Retry) => S::Queued,
        (state, evt) => {
            return Err(DriveError::conflict(format!(
                "非法状态迁移：{state:?} + {evt:?}"
            )))
        }
    };
    Ok(next)
}

/// 冲突副本命名：`报告.pdf` → `报告（冲突 2026-12-10-1234）.pdf`。
pub fn conflict_copy_name(name: &str, stamp: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && ext.len() <= 10 => {
            format!("{stem}（冲突 {stamp}）.{ext}")
        }
        _ => format!("{name}（冲突 {stamp}）"),
    }
}

/// 只有明确可恢复的错误才进入重试队列；权限/参数错误不重试。
pub fn is_retriable(code: &str) -> bool {
    matches!(
        code,
        "E_DRIVE_NETWORK"
            | "E_DRIVE_RATE_LIMITED"
            | "E_DRIVE_STORAGE"
            | "E_DRIVE_UPLOAD_CONFLICT"
            | "E_DRIVE_INTERNAL"
            | "5xx"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_plan_handles_boundaries() {
        assert!(part_plan(0, 8).is_empty());
        assert_eq!(part_plan(8, 8), vec![(1, 8)]);
        assert_eq!(part_plan(9, 8), vec![(1, 8), (2, 1)]);
        assert_eq!(part_plan(20, 8), vec![(1, 8), (2, 8), (3, 4)]);
    }

    #[test]
    fn state_machine_enforces_explicit_transitions() {
        assert_eq!(
            transition(UploadStatus::Queued, UploadEvent::Start).unwrap(),
            UploadStatus::Hashing
        );
        assert_eq!(
            transition(UploadStatus::Uploading, UploadEvent::Cancel).unwrap(),
            UploadStatus::Cancelled
        );
        assert!(transition(UploadStatus::Done, UploadEvent::Cancel).is_err());
        assert!(transition(UploadStatus::Queued, UploadEvent::Finished).is_err());
        assert_eq!(
            transition(UploadStatus::Failed, UploadEvent::Retry).unwrap(),
            UploadStatus::Queued
        );
    }

    #[test]
    fn conflict_copy_keeps_extension() {
        assert_eq!(
            conflict_copy_name("报告.pdf", "2026-12-10-1234"),
            "报告（冲突 2026-12-10-1234）.pdf"
        );
        assert_eq!(
            conflict_copy_name("README", "2026-12-10"),
            "README（冲突 2026-12-10）"
        );
    }

    #[test]
    fn retry_policy_is_conservative() {
        assert!(is_retriable("E_DRIVE_NETWORK"));
        assert!(is_retriable("E_DRIVE_RATE_LIMITED"));
        assert!(!is_retriable("E_DRIVE_FORBIDDEN"));
        assert!(!is_retriable("E_DRIVE_INVALID_ARGUMENT"));
    }
}
