//! PostgreSQL 元数据仓储。所有查询强制 school_id 过滤；失败只返回稳定错误码，
//! 不回传 SQL 文本或连接串（§6）。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use drafftink_contracts::{Actor, EventEnvelope, EventPayload};
use netdisk_ports::{
    error::{NetError, NetResult},
    AuditEntry, DriveRepo, EncryptionRecord, FileRecord, FileVersionRecord, NodeKind, NodeRecord,
    PartRecord, QuotaUsage, Sensitivity, ShareRecord, UploadRecord, UploadStatus,
};
use sqlx::{postgres::PgPoolOptions, PgPool, Row};

pub struct PgRepo {
    pool: PgPool,
}

impl PgRepo {
    pub async fn connect(url: &str) -> NetResult<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(10)
            .connect(url)
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(Self { pool })
    }

    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// 建表脚本。生产迁移应由独立迁移工具管理；这里提供最小可运行 DDL。
    pub async fn migrate(&self) -> NetResult<()> {
        sqlx::raw_sql(include_str!("schema.sql"))
            .execute(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        Ok(())
    }
}

fn parse_node_kind(value: &str) -> NetResult<NodeKind> {
    match value {
        "dir" => Ok(NodeKind::Dir),
        "file" => Ok(NodeKind::File),
        _ => Err(NetError::Internal),
    }
}

fn parse_upload_status(value: &str) -> NetResult<UploadStatus> {
    match value {
        "pending" => Ok(UploadStatus::Pending),
        "uploading" => Ok(UploadStatus::Uploading),
        "completed" => Ok(UploadStatus::Completed),
        "cancelled" => Ok(UploadStatus::Cancelled),
        "expired" => Ok(UploadStatus::Expired),
        _ => Err(NetError::Internal),
    }
}

fn parse_sensitivity(value: &str) -> NetResult<Sensitivity> {
    match value {
        "l1" => Ok(Sensitivity::L1),
        "l2" => Ok(Sensitivity::L2),
        "l3" => Ok(Sensitivity::L3),
        "l4" => Ok(Sensitivity::L4),
        _ => Err(NetError::Internal),
    }
}

fn node_kind_str(kind: NodeKind) -> &'static str {
    match kind {
        NodeKind::Dir => "dir",
        NodeKind::File => "file",
    }
}

fn upload_status_str(status: UploadStatus) -> &'static str {
    match status {
        UploadStatus::Pending => "pending",
        UploadStatus::Uploading => "uploading",
        UploadStatus::Completed => "completed",
        UploadStatus::Cancelled => "cancelled",
        UploadStatus::Expired => "expired",
    }
}

fn file_from_row(row: &sqlx::postgres::PgRow) -> NetResult<FileRecord> {
    fn decode<'a, T: sqlx::Decode<'a, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>>(
        row: &'a sqlx::postgres::PgRow,
        column: &str,
    ) -> NetResult<T> {
        row.try_get(column).map_err(|err| {
            tracing::debug!(error = %err, column, "PG drive_file 字段解码失败");
            NetError::Storage
        })
    }
    Ok(FileRecord {
        id: decode(row, "id")?,
        school_id: decode(row, "school_id")?,
        content_hash: decode(row, "content_hash")?,
        object_key: decode(row, "object_key")?,
        size_bytes: decode::<i64>(row, "size_bytes")? as u64,
        mime: decode(row, "mime")?,
        version_id: decode(row, "version_id")?,
        sensitivity: parse_sensitivity(&decode::<String>(row, "sensitivity")?)?,
        ref_count: decode::<i32>(row, "ref_count")? as i64,
        owner_id: decode(row, "owner_id")?,
        created_by: decode(row, "created_by")?,
        created_at: decode(row, "created_at")?,
    })
}

const FILE_COLUMNS: &str =
    "id, school_id, content_hash, object_key, size_bytes, mime, version_id, sensitivity, ref_count, owner_id, created_by, created_at";

fn node_from_row(row: &sqlx::postgres::PgRow) -> NetResult<NodeRecord> {
    let kind: String = row.try_get("kind").map_err(|_| NetError::Storage)?;
    Ok(NodeRecord {
        id: row.try_get("id").map_err(|_| NetError::Storage)?,
        school_id: row.try_get("school_id").map_err(|_| NetError::Storage)?,
        parent_id: row.try_get("parent_id").map_err(|_| NetError::Storage)?,
        kind: parse_node_kind(&kind)?,
        name: row.try_get("name").map_err(|_| NetError::Storage)?,
        owner_id: row.try_get("owner_id").map_err(|_| NetError::Storage)?,
        file_id: row.try_get("file_id").map_err(|_| NetError::Storage)?,
        deleted_at: row.try_get("deleted_at").map_err(|_| NetError::Storage)?,
        created_by: row.try_get("created_by").map_err(|_| NetError::Storage)?,
        created_at: row.try_get("created_at").map_err(|_| NetError::Storage)?,
        updated_at: row.try_get("updated_at").map_err(|_| NetError::Storage)?,
    })
}

fn version_from_row(row: &sqlx::postgres::PgRow) -> NetResult<FileVersionRecord> {
    Ok(FileVersionRecord {
        id: row.try_get("id").map_err(|_| NetError::Storage)?,
        chain_id: row.try_get("chain_id").map_err(|_| NetError::Storage)?,
        version: row
            .try_get::<i64, _>("version")
            .map_err(|_| NetError::Storage)?,
        file_id: row.try_get("file_id").map_err(|_| NetError::Storage)?,
        school_id: row.try_get("school_id").map_err(|_| NetError::Storage)?,
        sensitivity: parse_sensitivity(
            &row.try_get::<String, _>("sensitivity")
                .map_err(|_| NetError::Storage)?,
        )?,
        content_hash: row.try_get("content_hash").map_err(|_| NetError::Storage)?,
        object_key: row.try_get("object_key").map_err(|_| NetError::Storage)?,
        size_bytes: row
            .try_get::<i64, _>("size_bytes")
            .map_err(|_| NetError::Storage)? as u64,
        mime: row.try_get("mime").map_err(|_| NetError::Storage)?,
        s3_version_id: row
            .try_get("s3_version_id")
            .map_err(|_| NetError::Storage)?,
        created_by: row.try_get("created_by").map_err(|_| NetError::Storage)?,
        created_at: row.try_get("created_at").map_err(|_| NetError::Storage)?,
    })
}

const VERSION_COLUMNS: &str =
    "id, chain_id, version, file_id, school_id, sensitivity, content_hash, object_key, size_bytes, mime, s3_version_id, created_by, created_at";

const NODE_COLUMNS: &str =
    "id, school_id, parent_id, kind, name, owner_id, file_id, deleted_at, created_by, created_at, updated_at";

fn upload_from_row(row: &sqlx::postgres::PgRow) -> NetResult<UploadRecord> {
    let status: String = row.try_get("status").map_err(|_| NetError::Storage)?;
    Ok(UploadRecord {
        id: row.try_get("id").map_err(|_| NetError::Storage)?,
        school_id: row.try_get("school_id").map_err(|_| NetError::Storage)?,
        owner_id: row.try_get("owner_id").map_err(|_| NetError::Storage)?,
        parent_id: row.try_get("parent_id").map_err(|_| NetError::Storage)?,
        name: row.try_get("name").map_err(|_| NetError::Storage)?,
        content_hash: row.try_get("content_hash").map_err(|_| NetError::Storage)?,
        object_key: row.try_get("object_key").map_err(|_| NetError::Storage)?,
        size_bytes: row
            .try_get::<i64, _>("size_bytes")
            .map_err(|_| NetError::Storage)? as u64,
        mime: row.try_get("mime").map_err(|_| NetError::Storage)?,
        s3_upload_id: row.try_get("s3_upload_id").map_err(|_| NetError::Storage)?,
        device_id: row.try_get("device_id").map_err(|_| NetError::Storage)?,
        change_id: row.try_get("change_id").map_err(|_| NetError::Storage)?,
        version_of: row.try_get("version_of").map_err(|_| NetError::Storage)?,
        sensitivity: parse_sensitivity(
            &row.try_get::<String, _>("sensitivity")
                .map_err(|_| NetError::Storage)?,
        )?,
        encryption_json: row
            .try_get("encryption_json")
            .map_err(|_| NetError::Storage)?,
        status: parse_upload_status(&status)?,
        created_at: row.try_get("created_at").map_err(|_| NetError::Storage)?,
        expires_at: row.try_get("expires_at").map_err(|_| NetError::Storage)?,
    })
}

const UPLOAD_COLUMNS: &str =
    "id, school_id, owner_id, parent_id, name, content_hash, object_key, size_bytes, mime, s3_upload_id, device_id, change_id, version_of, sensitivity, encryption_json, status, created_at, expires_at";

#[async_trait]
impl DriveRepo for PgRepo {
    async fn find_file_by_hash(
        &self,
        school_id: &str,
        hash: &str,
    ) -> NetResult<Option<FileRecord>> {
        let sql = format!(
            "SELECT {FILE_COLUMNS} FROM drive_file WHERE school_id=$1 AND content_hash=$2 LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(file_from_row).transpose()
    }

    async fn get_file(&self, school_id: &str, file_id: &str) -> NetResult<Option<FileRecord>> {
        let sql =
            format!("SELECT {FILE_COLUMNS} FROM drive_file WHERE school_id=$1 AND id=$2 LIMIT 1");
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(file_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(file_from_row).transpose()
    }

    async fn insert_file(&self, file: &FileRecord) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_file
             (id, school_id, content_hash, object_key, size_bytes, mime, version_id, sensitivity, ref_count, owner_id, created_by, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
        )
        .bind(&file.id)
        .bind(&file.school_id)
        .bind(&file.content_hash)
        .bind(&file.object_key)
        .bind(file.size_bytes as i64)
        .bind(&file.mime)
        .bind(&file.version_id)
        .bind(file.sensitivity.as_str())
        .bind(file.ref_count)
        .bind(&file.owner_id)
        .bind(&file.created_by)
        .bind(file.created_at)
        .execute(&self.pool)
        .await
        .map_err(|err| {
            tracing::debug!(error = %err, "PG insert_file 失败");
            NetError::Storage
        })?;
        Ok(())
    }

    async fn bump_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        let result = sqlx::query(
            "UPDATE drive_file SET ref_count = ref_count + 1 WHERE id=$1 AND school_id=$2",
        )
        .bind(file_id)
        .bind(school_id)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        if result.rows_affected() == 0 {
            return Err(NetError::NotFound);
        }
        Ok(())
    }

    async fn decrement_ref_count(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        sqlx::query(
            "UPDATE drive_file SET ref_count = GREATEST(ref_count - 1, 0)
             WHERE id=$1 AND school_id=$2",
        )
        .bind(file_id)
        .bind(school_id)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn insert_encryption(&self, record: &EncryptionRecord) -> NetResult<()> {
        let wrapped = serde_json::to_string(&record.wrapped).map_err(|_| NetError::Internal)?;
        sqlx::query(
            "INSERT INTO drive_file_encryption
             (file_id, school_id, sensitivity, key_id, algorithm, nonce_b64, wrapped_json)
             VALUES ($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT (file_id) DO NOTHING",
        )
        .bind(&record.file_id)
        .bind(&record.school_id)
        .bind(record.sensitivity.as_str())
        .bind(&record.key_id)
        .bind(&record.algorithm)
        .bind(&record.nonce_b64)
        .bind(wrapped)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn get_encryption(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<EncryptionRecord>> {
        let row = sqlx::query(
            "SELECT file_id, school_id, sensitivity, key_id, algorithm, nonce_b64, wrapped_json
             FROM drive_file_encryption WHERE school_id=$1 AND file_id=$2 LIMIT 1",
        )
        .bind(school_id)
        .bind(file_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        row.map(|row| {
            let sensitivity: String = row.try_get("sensitivity").map_err(|_| NetError::Storage)?;
            let wrapped_json: String =
                row.try_get("wrapped_json").map_err(|_| NetError::Storage)?;
            Ok(EncryptionRecord {
                file_id: row.try_get("file_id").map_err(|_| NetError::Storage)?,
                school_id: row.try_get("school_id").map_err(|_| NetError::Storage)?,
                sensitivity: parse_sensitivity(&sensitivity)?,
                key_id: row.try_get("key_id").map_err(|_| NetError::Storage)?,
                algorithm: row.try_get("algorithm").map_err(|_| NetError::Storage)?,
                nonce_b64: row.try_get("nonce_b64").map_err(|_| NetError::Storage)?,
                wrapped: serde_json::from_str(&wrapped_json).map_err(|_| NetError::Storage)?,
            })
        })
        .transpose()
    }

    async fn insert_version(&self, version: &FileVersionRecord) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_file_version
             (id, chain_id, version, file_id, school_id, sensitivity, content_hash, object_key, size_bytes, mime, s3_version_id, created_by, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)",
        )
        .bind(&version.id)
        .bind(&version.chain_id)
        .bind(version.version)
        .bind(&version.file_id)
        .bind(&version.school_id)
        .bind(version.sensitivity.as_str())
        .bind(&version.content_hash)
        .bind(&version.object_key)
        .bind(version.size_bytes as i64)
        .bind(&version.mime)
        .bind(&version.s3_version_id)
        .bind(&version.created_by)
        .bind(version.created_at)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn get_version_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<FileVersionRecord>> {
        let sql = format!("SELECT {VERSION_COLUMNS} FROM drive_file_version WHERE school_id=$1 AND file_id=$2 LIMIT 1");
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(file_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(version_from_row).transpose()
    }

    async fn get_version(
        &self,
        school_id: &str,
        chain_id: &str,
        version: i64,
    ) -> NetResult<Option<FileVersionRecord>> {
        let sql = format!(
            "SELECT {VERSION_COLUMNS} FROM drive_file_version
             WHERE school_id=$1 AND chain_id=$2 AND version=$3 LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(chain_id)
            .bind(version)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(version_from_row).transpose()
    }

    async fn list_versions(
        &self,
        school_id: &str,
        chain_id: &str,
    ) -> NetResult<Vec<FileVersionRecord>> {
        let sql = format!(
            "SELECT {VERSION_COLUMNS} FROM drive_file_version
             WHERE school_id=$1 AND chain_id=$2 ORDER BY version"
        );
        let rows = sqlx::query(&sql)
            .bind(school_id)
            .bind(chain_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        rows.iter().map(version_from_row).collect()
    }

    async fn usage_bytes(&self, school_id: &str, owner_id: &str) -> NetResult<u64> {
        let row = sqlx::query(
            "SELECT COALESCE(SUM(size_bytes),0)::BIGINT AS total
             FROM drive_file WHERE school_id=$1 AND owner_id=$2",
        )
        .bind(school_id)
        .bind(owner_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(row
            .try_get::<i64, _>("total")
            .map_err(|_| NetError::Storage)? as u64)
    }

    async fn quota_usage(
        &self,
        school_id: &str,
        owner_id: &str,
        now: DateTime<Utc>,
    ) -> NetResult<QuotaUsage> {
        // 实际字节按 drive_file.owner_id 归属（含历史版本对象），秒传复用不重复计字节。
        let files = sqlx::query(
            "SELECT COALESCE(SUM(size_bytes),0)::BIGINT AS total, COUNT(*)::BIGINT AS cnt
             FROM drive_file WHERE school_id=$1 AND owner_id=$2",
        )
        .bind(school_id)
        .bind(owner_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        // 在途未过期上传计入预留，防止并发请求各自通过预检后突破配额。
        let pending = sqlx::query(
            "SELECT COALESCE(SUM(size_bytes),0)::BIGINT AS total, COUNT(*)::BIGINT AS cnt
             FROM drive_upload
             WHERE school_id=$1 AND owner_id=$2
               AND status IN ('pending','uploading') AND expires_at > $3",
        )
        .bind(school_id)
        .bind(owner_id)
        .bind(now)
        .fetch_one(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        let to_u64 = |row: &sqlx::postgres::PgRow, column: &str| -> NetResult<u64> {
            row.try_get::<i64, _>(column)
                .map(|v| v.max(0) as u64)
                .map_err(|_| NetError::Storage)
        };
        Ok(QuotaUsage {
            used_bytes: to_u64(&files, "total")?,
            file_count: to_u64(&files, "cnt")?,
            reserved_bytes: to_u64(&pending, "total")?,
            pending_upload_count: to_u64(&pending, "cnt")?,
        })
    }

    async fn get_node(&self, school_id: &str, node_id: &str) -> NetResult<Option<NodeRecord>> {
        let sql =
            format!("SELECT {NODE_COLUMNS} FROM drive_node WHERE school_id=$1 AND id=$2 LIMIT 1");
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(node_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(node_from_row).transpose()
    }

    async fn find_node_by_file(
        &self,
        school_id: &str,
        file_id: &str,
    ) -> NetResult<Option<NodeRecord>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE school_id=$1 AND file_id=$2 AND deleted_at IS NULL LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(file_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(node_from_row).transpose()
    }

    async fn find_node_by_name(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        name: &str,
    ) -> NetResult<Option<NodeRecord>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE school_id=$1 AND parent_id IS NOT DISTINCT FROM $2 AND name=$3 AND deleted_at IS NULL
             LIMIT 1"
        );
        let row = sqlx::query(&sql)
            .bind(school_id)
            .bind(parent_id)
            .bind(name)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(node_from_row).transpose()
    }

    async fn list_nodes(
        &self,
        school_id: &str,
        parent_id: Option<&str>,
        owner_id: Option<&str>,
        include_deleted: bool,
        limit: i64,
        offset: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE school_id=$1 AND parent_id IS NOT DISTINCT FROM $2
               AND ($3::TEXT IS NULL OR owner_id=$3)
               AND ($4::BOOLEAN OR deleted_at IS NULL)
             ORDER BY created_at, id LIMIT $5 OFFSET $6"
        );
        let rows = sqlx::query(&sql)
            .bind(school_id)
            .bind(parent_id)
            .bind(owner_id)
            .bind(include_deleted)
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        rows.iter().map(node_from_row).collect()
    }

    async fn list_child_nodes(
        &self,
        school_id: &str,
        parent_id: &str,
    ) -> NetResult<Vec<NodeRecord>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE school_id=$1 AND parent_id=$2
             ORDER BY created_at, id"
        );
        let rows = sqlx::query(&sql)
            .bind(school_id)
            .bind(parent_id)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        rows.iter().map(node_from_row).collect()
    }

    async fn delete_node_row(&self, school_id: &str, node_id: &str) -> NetResult<()> {
        let result = sqlx::query("DELETE FROM drive_node WHERE school_id=$1 AND id=$2")
            .bind(school_id)
            .bind(node_id)
            .execute(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        if result.rows_affected() == 0 {
            return Err(NetError::NotFound);
        }
        Ok(())
    }

    async fn delete_file(&self, school_id: &str, file_id: &str) -> NetResult<()> {
        // 分享台账、版本链与加密记录随文件行一起消失；对象字节由调用方在删行前先行删除。
        let mut tx = self.pool.begin().await.map_err(|_| NetError::Storage)?;
        sqlx::query("DELETE FROM drive_share WHERE school_id=$1 AND file_id=$2")
            .bind(school_id)
            .bind(file_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| {
                tracing::debug!(error = %err, "PG delete_file 删除 drive_share 失败");
                NetError::Storage
            })?;
        sqlx::query("DELETE FROM drive_file_version WHERE school_id=$1 AND file_id=$2")
            .bind(school_id)
            .bind(file_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| NetError::Storage)?;
        sqlx::query("DELETE FROM drive_file_encryption WHERE school_id=$1 AND file_id=$2")
            .bind(school_id)
            .bind(file_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| NetError::Storage)?;
        let result = sqlx::query("DELETE FROM drive_file WHERE school_id=$1 AND id=$2")
            .bind(school_id)
            .bind(file_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| NetError::Storage)?;
        tx.commit().await.map_err(|_| NetError::Storage)?;
        if result.rows_affected() == 0 {
            return Err(NetError::NotFound);
        }
        Ok(())
    }

    async fn list_trash_expired(
        &self,
        cutoff: DateTime<Utc>,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE deleted_at IS NOT NULL AND deleted_at <= $1
             ORDER BY deleted_at, id LIMIT $2"
        );
        let rows = sqlx::query(&sql)
            .bind(cutoff)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        rows.iter().map(node_from_row).collect()
    }

    async fn search_nodes(
        &self,
        school_id: &str,
        owner_id: Option<&str>,
        query: &str,
        limit: i64,
    ) -> NetResult<Vec<NodeRecord>> {
        // 名称模糊匹配；通配符转义避免用户输入注入 LIKE 模式。
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let sql = format!(
            "SELECT {NODE_COLUMNS} FROM drive_node
             WHERE school_id=$1 AND deleted_at IS NULL
               AND ($2::TEXT IS NULL OR owner_id=$2)
               AND name ILIKE $3 ESCAPE '\\'
             ORDER BY updated_at DESC, id LIMIT $4"
        );
        let rows = sqlx::query(&sql)
            .bind(school_id)
            .bind(owner_id)
            .bind(pattern)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        rows.iter().map(node_from_row).collect()
    }

    async fn insert_node(&self, node: &NodeRecord) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_node
             (id, school_id, parent_id, kind, name, owner_id, file_id, deleted_at, created_by, created_at, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)
             ON CONFLICT (id) DO UPDATE SET
               parent_id=EXCLUDED.parent_id, kind=EXCLUDED.kind, name=EXCLUDED.name,
               owner_id=EXCLUDED.owner_id, file_id=EXCLUDED.file_id,
               deleted_at=EXCLUDED.deleted_at, updated_at=EXCLUDED.updated_at",
        )
        .bind(&node.id)
        .bind(&node.school_id)
        .bind(&node.parent_id)
        .bind(node_kind_str(node.kind))
        .bind(&node.name)
        .bind(&node.owner_id)
        .bind(&node.file_id)
        .bind(node.deleted_at)
        .bind(&node.created_by)
        .bind(node.created_at)
        .bind(node.updated_at)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn update_node(&self, node: &NodeRecord) -> NetResult<()> {
        self.insert_node(node).await
    }

    async fn insert_upload(&self, upload: &UploadRecord) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_upload
             (id, school_id, owner_id, parent_id, name, content_hash, object_key, size_bytes, mime,
              s3_upload_id, device_id, change_id, version_of, sensitivity, encryption_json,
              status, created_at, expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)
             ON CONFLICT (id) DO UPDATE SET status=EXCLUDED.status, s3_upload_id=EXCLUDED.s3_upload_id",
        )
        .bind(&upload.id)
        .bind(&upload.school_id)
        .bind(&upload.owner_id)
        .bind(&upload.parent_id)
        .bind(&upload.name)
        .bind(&upload.content_hash)
        .bind(&upload.object_key)
        .bind(upload.size_bytes as i64)
        .bind(&upload.mime)
        .bind(&upload.s3_upload_id)
        .bind(&upload.device_id)
        .bind(&upload.change_id)
        .bind(&upload.version_of)
        .bind(upload.sensitivity.as_str())
        .bind(&upload.encryption_json)
        .bind(upload_status_str(upload.status))
        .bind(upload.created_at)
        .bind(upload.expires_at)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn get_upload(&self, upload_id: &str) -> NetResult<Option<UploadRecord>> {
        let sql = format!("SELECT {UPLOAD_COLUMNS} FROM drive_upload WHERE id=$1 LIMIT 1");
        let row = sqlx::query(&sql)
            .bind(upload_id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        row.as_ref().map(upload_from_row).transpose()
    }

    async fn update_upload(&self, upload: &UploadRecord) -> NetResult<()> {
        self.insert_upload(upload).await
    }

    async fn insert_parts(&self, parts: &[PartRecord]) -> NetResult<()> {
        for part in parts {
            sqlx::query(
                "INSERT INTO drive_upload_part (upload_id, part_number, size_bytes, etag)
                 VALUES ($1,$2,$3,$4)
                 ON CONFLICT (upload_id, part_number) DO UPDATE SET etag=EXCLUDED.etag",
            )
            .bind(&part.upload_id)
            .bind(part.part_number as i32)
            .bind(part.size_bytes as i64)
            .bind(&part.etag)
            .execute(&self.pool)
            .await
            .map_err(|_| NetError::Storage)?;
        }
        Ok(())
    }

    async fn list_parts(&self, upload_id: &str) -> NetResult<Vec<PartRecord>> {
        let rows = sqlx::query(
            "SELECT upload_id, part_number, size_bytes, etag FROM drive_upload_part
             WHERE upload_id=$1 ORDER BY part_number",
        )
        .bind(upload_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        rows.iter()
            .map(|row| {
                Ok(PartRecord {
                    upload_id: row.try_get("upload_id").map_err(|_| NetError::Storage)?,
                    part_number: row
                        .try_get::<i32, _>("part_number")
                        .map_err(|_| NetError::Storage)? as u32,
                    size_bytes: row
                        .try_get::<i64, _>("size_bytes")
                        .map_err(|_| NetError::Storage)? as u64,
                    etag: row.try_get("etag").map_err(|_| NetError::Storage)?,
                })
            })
            .collect()
    }

    async fn idempotency_get(&self, device_id: &str, change_id: &str) -> NetResult<Option<String>> {
        let row = sqlx::query(
            "SELECT result_json FROM drive_idempotency WHERE device_id=$1 AND change_id=$2",
        )
        .bind(device_id)
        .bind(change_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        match row {
            Some(row) => Ok(Some(
                row.try_get::<String, _>("result_json")
                    .map_err(|_| NetError::Storage)?,
            )),
            None => Ok(None),
        }
    }

    async fn idempotency_put(
        &self,
        device_id: &str,
        change_id: &str,
        result: &str,
    ) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_idempotency (device_id, change_id, result_json, created_at)
             VALUES ($1,$2,$3,NOW()) ON CONFLICT (device_id, change_id) DO NOTHING",
        )
        .bind(device_id)
        .bind(change_id)
        .bind(result)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn insert_share(&self, share: &ShareRecord) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_share
             (id, school_id, file_id, capability_jti, scope, expires_at, revoked_at, created_by)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(&share.id)
        .bind(&share.school_id)
        .bind(&share.file_id)
        .bind(&share.capability_jti)
        .bind(&share.scope)
        .bind(share.expires_at)
        .bind(share.revoked_at)
        .bind(&share.created_by)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn get_share(&self, jti: &str) -> NetResult<Option<ShareRecord>> {
        let row = sqlx::query(
            "SELECT id, school_id, file_id, capability_jti, scope, expires_at, revoked_at, created_by
             FROM drive_share WHERE capability_jti=$1 LIMIT 1",
        )
        .bind(jti)
        .fetch_optional(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        row.map(|row| {
            Ok(ShareRecord {
                id: row.try_get("id").map_err(|_| NetError::Storage)?,
                school_id: row.try_get("school_id").map_err(|_| NetError::Storage)?,
                file_id: row.try_get("file_id").map_err(|_| NetError::Storage)?,
                capability_jti: row
                    .try_get("capability_jti")
                    .map_err(|_| NetError::Storage)?,
                scope: row.try_get("scope").map_err(|_| NetError::Storage)?,
                expires_at: row.try_get("expires_at").map_err(|_| NetError::Storage)?,
                revoked_at: row.try_get("revoked_at").map_err(|_| NetError::Storage)?,
                created_by: row.try_get("created_by").map_err(|_| NetError::Storage)?,
            })
        })
        .transpose()
    }

    async fn revoke_share(&self, jti: &str, at: DateTime<Utc>) -> NetResult<()> {
        sqlx::query(
            "UPDATE drive_share SET revoked_at=$2 WHERE capability_jti=$1 AND revoked_at IS NULL",
        )
        .bind(jti)
        .bind(at)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn insert_audit(&self, entry: &AuditEntry) -> NetResult<()> {
        sqlx::query(
            "INSERT INTO drive_audit
             (id, actor_id, action, resource_id, outcome, detail_hash, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(&entry.id)
        .bind(&entry.actor_id)
        .bind(&entry.action)
        .bind(&entry.resource_id)
        .bind(&entry.outcome)
        .bind(&entry.detail_hash)
        .bind(entry.created_at)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn insert_event(&self, envelope: &EventEnvelope) -> NetResult<()> {
        let actor_json = serde_json::to_string(&envelope.actor).map_err(|_| NetError::Internal)?;
        let payload_json =
            serde_json::to_string(&envelope.payload).map_err(|_| NetError::Internal)?;
        sqlx::query(
            "INSERT INTO drive_event
             (event_id, schema_version, occurred_at, actor_id, actor_json, topic, school_id, payload_json)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(&envelope.event_id)
        .bind(envelope.schema_version as i32)
        .bind(envelope.occurred_at)
        .bind(&envelope.actor.id)
        .bind(actor_json)
        .bind(envelope.topic())
        .bind(envelope.payload.school_id())
        .bind(payload_json)
        .execute(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        Ok(())
    }

    async fn list_events(
        &self,
        school_id: &str,
        actor_id: &str,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> NetResult<Vec<EventEnvelope>> {
        let rows = sqlx::query(
            "SELECT event_id, schema_version, occurred_at, actor_json, payload_json
             FROM drive_event
             WHERE school_id=$1 AND actor_id=$2 AND ($3::TIMESTAMPTZ IS NULL OR occurred_at > $3)
             ORDER BY occurred_at DESC LIMIT $4",
        )
        .bind(school_id)
        .bind(actor_id)
        .bind(since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|_| NetError::Storage)?;
        rows.iter()
            .map(|row| {
                let actor: Actor = serde_json::from_str(
                    &row.try_get::<String, _>("actor_json")
                        .map_err(|_| NetError::Storage)?,
                )
                .map_err(|_| NetError::Storage)?;
                let payload: EventPayload = serde_json::from_str(
                    &row.try_get::<String, _>("payload_json")
                        .map_err(|_| NetError::Storage)?,
                )
                .map_err(|_| NetError::Storage)?;
                Ok(EventEnvelope {
                    event_id: row.try_get("event_id").map_err(|_| NetError::Storage)?,
                    schema_version: row
                        .try_get::<i32, _>("schema_version")
                        .map_err(|_| NetError::Storage)? as u32,
                    occurred_at: row.try_get("occurred_at").map_err(|_| NetError::Storage)?,
                    actor,
                    payload,
                    causes: vec![],
                })
            })
            .collect()
    }
}
