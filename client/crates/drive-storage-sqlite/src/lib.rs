//! 本地 SQLite 适配器。用 rusqlite(bundled, WAL)，不引入 sqlx。
//! 所有写操作都在 spawn_blocking 中执行，避免阻塞 tokio runtime。

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use chrono::Utc;
use drive_ports::{DriveError, DriveResult, LocalRepo, NodeView, PendingOp, UploadTask};
use rusqlite::{params, Connection, OptionalExtension};
use tokio::task::spawn_blocking;

pub struct SqliteRepo {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteRepo {
    pub fn open(path: &Path) -> DriveResult<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|_| DriveError::storage("创建数据目录失败"))?;
            }
        }
        let conn = Connection::open(path).map_err(|_| DriveError::storage("打开本地库失败"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS node_cache (
               id TEXT PRIMARY KEY, parent_id TEXT, body TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_node_parent ON node_cache(parent_id);
             CREATE TABLE IF NOT EXISTS upload_queue (
               local_id TEXT PRIMARY KEY, body TEXT NOT NULL, status TEXT NOT NULL, created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS upload_parts (
               upload_id TEXT NOT NULL, part_number INTEGER NOT NULL, etag TEXT NOT NULL,
               PRIMARY KEY (upload_id, part_number)
             );
             CREATE TABLE IF NOT EXISTS pending_ops (
               id TEXT PRIMARY KEY, kind TEXT NOT NULL, node_id TEXT NOT NULL,
               payload TEXT NOT NULL, created_at TEXT NOT NULL
             );",
        )
        .map_err(|_| DriveError::storage("初始化本地库失败"))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

fn lock_err() -> DriveError {
    DriveError::storage("本地库互斥锁损坏")
}

#[async_trait]
impl LocalRepo for SqliteRepo {
    async fn upsert_nodes(&self, nodes: &[NodeView]) -> DriveResult<()> {
        let conn = self.conn.clone();
        let nodes = nodes.to_vec();
        spawn_blocking(move || {
            let mut conn = conn.lock().map_err(|_| lock_err())?;
            let tx = conn.transaction().map_err(|_| DriveError::storage("开启事务失败"))?;
            for node in nodes {
                let body = serde_json::to_string(&node).map_err(|_| DriveError::storage("节点序列化失败"))?;
                tx.execute(
                    "INSERT INTO node_cache (id, parent_id, body, updated_at) VALUES (?1,?2,?3,?4)
                     ON CONFLICT(id) DO UPDATE SET body=excluded.body, updated_at=excluded.updated_at",
                    params![node.id, node.parent_id, body, Utc::now().to_rfc3339()],
                )
                .map_err(|_| DriveError::storage("缓存节点失败"))?;
            }
            tx.commit().map_err(|_| DriveError::storage("提交节点缓存失败"))
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn list_cached_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>> {
        let conn = self.conn.clone();
        let parent_id = parent_id.map(str::to_owned);
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let mut stmt = conn
                .prepare("SELECT body FROM node_cache WHERE parent_id IS ?1")
                .map_err(|_| DriveError::storage("查询缓存失败"))?;
            let rows = stmt
                .query_map(params![parent_id], |row| row.get::<_, String>(0))
                .map_err(|_| DriveError::storage("读取缓存失败"))?;
            let mut out = Vec::new();
            for row in rows {
                let body = row.map_err(|_| DriveError::storage("读取缓存行失败"))?;
                let node: NodeView =
                    serde_json::from_str(&body).map_err(|_| DriveError::storage("缓存解析失败"))?;
                if include_deleted || node.deleted_at.is_none() {
                    out.push(node);
                }
            }
            Ok(out)
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn enqueue_upload(&self, task: &UploadTask) -> DriveResult<()> {
        let conn = self.conn.clone();
        let task = task.clone();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let body =
                serde_json::to_string(&task).map_err(|_| DriveError::storage("任务序列化失败"))?;
            conn.execute(
                "INSERT INTO upload_queue (local_id, body, status, created_at) VALUES (?1,?2,?3,?4)
                 ON CONFLICT(local_id) DO UPDATE SET body=excluded.body, status=excluded.status",
                params![
                    task.local_id,
                    body,
                    status_str(task.status),
                    task.created_at.to_rfc3339()
                ],
            )
            .map_err(|_| DriveError::storage("写入上传队列失败"))?;
            Ok(())
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn update_upload(&self, task: &UploadTask) -> DriveResult<()> {
        self.enqueue_upload(task).await
    }

    async fn get_upload(&self, local_id: &str) -> DriveResult<Option<UploadTask>> {
        let conn = self.conn.clone();
        let local_id = local_id.to_owned();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let body: Option<String> = conn
                .query_row(
                    "SELECT body FROM upload_queue WHERE local_id=?1",
                    params![local_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|_| DriveError::storage("读取上传任务失败"))?;
            body.map(|b| serde_json::from_str(&b).map_err(|_| DriveError::storage("任务解析失败")))
                .transpose()
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn list_uploads(&self) -> DriveResult<Vec<UploadTask>> {
        let conn = self.conn.clone();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let mut stmt = conn
                .prepare("SELECT body FROM upload_queue ORDER BY created_at")
                .map_err(|_| DriveError::storage("查询上传队列失败"))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|_| DriveError::storage("读取上传队列失败"))?;
            let mut out = Vec::new();
            for row in rows {
                let body = row.map_err(|_| DriveError::storage("读取任务行失败"))?;
                out.push(
                    serde_json::from_str::<UploadTask>(&body)
                        .map_err(|_| DriveError::storage("任务解析失败"))?,
                );
            }
            Ok(out)
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn set_part_etag(
        &self,
        upload_id: &str,
        part_number: u32,
        etag: &str,
    ) -> DriveResult<()> {
        let conn = self.conn.clone();
        let upload_id = upload_id.to_owned();
        let etag = etag.to_owned();
        spawn_blocking(move || {
            let mut conn = conn.lock().map_err(|_| lock_err())?;
            let tx = conn
                .transaction()
                .map_err(|_| DriveError::storage("开启事务失败"))?;
            tx.execute(
                "INSERT INTO upload_parts (upload_id, part_number, etag) VALUES (?1,?2,?3)
                 ON CONFLICT(upload_id, part_number) DO UPDATE SET etag=excluded.etag",
                params![upload_id, part_number, etag],
            )
            .map_err(|_| DriveError::storage("记录分片 ETag 失败"))?;
            let body: Option<String> = tx
                .query_row(
                    "SELECT body FROM upload_queue WHERE local_id=?1",
                    params![upload_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|_| DriveError::storage("读取任务失败"))?;
            if let Some(body) = body {
                let mut task: UploadTask =
                    serde_json::from_str(&body).map_err(|_| DriveError::storage("任务解析失败"))?;
                if let Some(part) = task.parts.iter_mut().find(|p| p.part_number == part_number) {
                    part.etag = Some(etag);
                }
                let updated = serde_json::to_string(&task)
                    .map_err(|_| DriveError::storage("任务序列化失败"))?;
                tx.execute(
                    "UPDATE upload_queue SET body=?1 WHERE local_id=?2",
                    params![updated, upload_id],
                )
                .map_err(|_| DriveError::storage("更新任务失败"))?;
            }
            tx.commit()
                .map_err(|_| DriveError::storage("提交分片状态失败"))
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn enqueue_op(&self, op: &PendingOp) -> DriveResult<()> {
        let conn = self.conn.clone();
        let op = op.clone();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let payload = serde_json::to_string(&op.payload).map_err(|_| DriveError::storage("操作序列化失败"))?;
            conn.execute(
                "INSERT INTO pending_ops (id, kind, node_id, payload, created_at) VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(id) DO NOTHING",
                params![op.id, kind_str(op.kind), op.node_id, payload, op.created_at.to_rfc3339()],
            )
            .map_err(|_| DriveError::storage("写入离线队列失败"))?;
            Ok(())
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn list_ops(&self) -> DriveResult<Vec<PendingOp>> {
        let conn = self.conn.clone();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            let mut stmt = conn
                .prepare("SELECT id, kind, node_id, payload, created_at FROM pending_ops ORDER BY created_at")
                .map_err(|_| DriveError::storage("查询离线队列失败"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })
                .map_err(|_| DriveError::storage("读取离线队列失败"))?;
            let mut out = Vec::new();
            for row in rows {
                let (id, kind, node_id, payload, created_at) =
                    row.map_err(|_| DriveError::storage("读取离线操作失败"))?;
                out.push(PendingOp {
                    id,
                    kind: parse_kind(&kind).ok_or_else(|| DriveError::storage("离线操作类型非法"))?,
                    node_id,
                    payload: serde_json::from_str(&payload).map_err(|_| DriveError::storage("离线操作解析失败"))?,
                    created_at: DateTime::parse_from_rfc3339(&created_at)
                        .map_err(|_| DriveError::storage("时间解析失败"))?
                        .with_timezone(&Utc),
                });
            }
            Ok(out)
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }

    async fn remove_op(&self, id: &str) -> DriveResult<()> {
        let conn = self.conn.clone();
        let id = id.to_owned();
        spawn_blocking(move || {
            let conn = conn.lock().map_err(|_| lock_err())?;
            conn.execute("DELETE FROM pending_ops WHERE id=?1", params![id])
                .map_err(|_| DriveError::storage("删除离线操作失败"))?;
            Ok(())
        })
        .await
        .map_err(|_| DriveError::storage("后台任务失败"))?
    }
}

use chrono::DateTime;
use drive_ports::PendingOpKind;

fn status_str(status: drive_ports::UploadStatus) -> &'static str {
    match status {
        drive_ports::UploadStatus::Queued => "queued",
        drive_ports::UploadStatus::Hashing => "hashing",
        drive_ports::UploadStatus::Uploading => "uploading",
        drive_ports::UploadStatus::Completing => "completing",
        drive_ports::UploadStatus::Done => "done",
        drive_ports::UploadStatus::Failed => "failed",
        drive_ports::UploadStatus::Cancelled => "cancelled",
    }
}

fn kind_str(kind: PendingOpKind) -> &'static str {
    match kind {
        PendingOpKind::Rename => "rename",
        PendingOpKind::Move => "move",
        PendingOpKind::Delete => "delete",
        PendingOpKind::Restore => "restore",
    }
}

fn parse_kind(kind: &str) -> Option<PendingOpKind> {
    match kind {
        "rename" => Some(PendingOpKind::Rename),
        "move" => Some(PendingOpKind::Move),
        "delete" => Some(PendingOpKind::Delete),
        "restore" => Some(PendingOpKind::Restore),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use drive_ports::{Sensitivity, UploadPartState, UploadStatus};

    fn task(id: &str) -> UploadTask {
        UploadTask {
            local_id: id.to_owned(),
            relative_path: "a.pdf".to_owned(),
            display_name: "a.pdf".to_owned(),
            parent_id: None,
            content_hash: "a".repeat(64),
            size_bytes: 16,
            mime: "application/pdf".to_owned(),
            sensitivity: Sensitivity::L1,
            version_of: None,
            device_id: "device".to_owned(),
            change_id: id.to_owned(),
            upload_id: Some("server-1".to_owned()),
            encryption: None,
            part_size: 8,
            part_count: 2,
            parts: vec![
                UploadPartState {
                    part_number: 1,
                    etag: None,
                },
                UploadPartState {
                    part_number: 2,
                    etag: None,
                },
            ],
            status: UploadStatus::Queued,
            error_code: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[tokio::test]
    async fn queue_persists_tasks_etags_and_pending_ops() {
        let repo = SqliteRepo::open(Path::new(":memory:")).unwrap();
        repo.enqueue_upload(&task("t1")).await.unwrap();
        assert_eq!(repo.list_uploads().await.unwrap().len(), 1);
        repo.set_part_etag("t1", 2, "etag-2").await.unwrap();
        let loaded = repo.get_upload("t1").await.unwrap().unwrap();
        assert_eq!(loaded.parts[1].etag.as_deref(), Some("etag-2"));

        let op = PendingOp {
            id: "op1".to_owned(),
            kind: PendingOpKind::Rename,
            node_id: "node-1".to_owned(),
            payload: serde_json::json!({"name": "b.pdf"}),
            created_at: Utc::now(),
        };
        repo.enqueue_op(&op).await.unwrap();
        assert_eq!(repo.list_ops().await.unwrap().len(), 1);
        repo.remove_op("op1").await.unwrap();
        assert!(repo.list_ops().await.unwrap().is_empty());
    }
}
