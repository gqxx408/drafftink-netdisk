//! Android A 阶段 UniFFI facade。
//! Kotlin 只负责 SAF、通知和 UI；业务编排、加解密、SQLite 与 HTTP 都留在 Rust。

use std::{
    collections::HashMap,
    fmt,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

use drafftink_contracts::FileRef;
use drive_core::DriveClient;
use drive_ports::{
    DriveError, DriveResult, NodeKind, NodeView, PathPolicy, ProgressEvent, ProgressSink,
    Sensitivity, TokenProvider,
};
use drive_storage_sqlite::SqliteRepo;
use drive_transport::HttpTransport;
use tokio_util::sync::CancellationToken;
use uniffi::Object;

uniffi::setup_scaffolding!();

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFileRef {
    pub file_id: String,
    pub content_hash: String,
    pub size_bytes: u64,
    pub mime: String,
}

fn ffi_file_ref(value: &FileRef) -> FfiFileRef {
    FfiFileRef {
        file_id: value.file_id.clone(),
        content_hash: value.content_hash.clone(),
        size_bytes: value.size_bytes,
        mime: value.mime.clone(),
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiNode {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file_id: Option<String>,
    pub size_bytes: u64,
    pub mime: String,
    pub sensitivity: String,
    pub updated_at: String,
}

impl From<&NodeView> for FfiNode {
    fn from(value: &NodeView) -> Self {
        Self {
            id: value.id.clone(),
            name: value.name.clone(),
            kind: match value.kind {
                NodeKind::Dir => "dir".to_owned(),
                NodeKind::File => "file".to_owned(),
            },
            file_id: value.file.as_ref().map(|f| f.file_id.clone()),
            size_bytes: value
                .file
                .as_ref()
                .map(|f| f.size_bytes)
                .unwrap_or_default(),
            mime: value
                .file
                .as_ref()
                .map(|f| f.mime.clone())
                .unwrap_or_default(),
            sensitivity: format!("{:?}", value.sensitivity),
            updated_at: value.updated_at.to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiProgress {
    pub task_id: String,
    pub status: String,
    pub uploaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
}

impl From<&ProgressEvent> for FfiProgress {
    fn from(value: &ProgressEvent) -> Self {
        Self {
            task_id: value.task_id.clone(),
            status: format!("{:?}", value.status),
            uploaded_bytes: value.uploaded_bytes,
            total_bytes: value.total_bytes,
            message: value.message.clone(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPaths {
    pub root: String,
    pub uploads: String,
    pub downloads: String,
}

#[derive(Debug, Clone, uniffi::Error)]
pub enum FfiError {
    Drive { code: String, detail: String },
}

impl fmt::Display for FfiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Drive { code, detail } => write!(f, "{code}: {detail}"),
        }
    }
}

impl std::error::Error for FfiError {}

impl From<DriveError> for FfiError {
    fn from(value: DriveError) -> Self {
        Self::Drive {
            code: value.code,
            detail: value.message,
        }
    }
}

#[uniffi::export(callback_interface)]
pub trait TokenSource: Send + Sync {
    fn token(&self) -> Option<String>;
}

#[uniffi::export(callback_interface)]
pub trait ProgressReporter: Send + Sync {
    fn on_progress(&self, event: FfiProgress);
}

struct TokenAdapter(Box<dyn TokenSource>);

impl TokenProvider for TokenAdapter {
    fn token(&self) -> Option<String> {
        self.0.token().filter(|token| !token.is_empty())
    }
}

struct ProgressAdapter(Box<dyn ProgressReporter>);

impl ProgressSink for ProgressAdapter {
    fn emit(&self, event: &ProgressEvent) {
        self.0.on_progress(FfiProgress::from(event));
    }
}

struct AndroidPaths {
    root: PathBuf,
    uploads: PathBuf,
    downloads: PathBuf,
}

impl AndroidPaths {
    fn new(root: PathBuf) -> DriveResult<Self> {
        let uploads = root.join("uploads");
        let downloads = root.join("downloads");
        std::fs::create_dir_all(&uploads).map_err(|_| DriveError::storage("创建 uploads 失败"))?;
        std::fs::create_dir_all(&downloads)
            .map_err(|_| DriveError::storage("创建 downloads 失败"))?;
        Ok(Self {
            root,
            uploads,
            downloads,
        })
    }

    fn safe_join(base: &Path, relative: &str) -> DriveResult<PathBuf> {
        let path = Path::new(relative);
        if path.is_absolute()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(DriveError::invalid("只允许沙箱内的相对路径"));
        }
        Ok(base.join(path))
    }

    fn ffi_paths(&self) -> FfiPaths {
        FfiPaths {
            root: self.root.to_string_lossy().into_owned(),
            uploads: self.uploads.to_string_lossy().into_owned(),
            downloads: self.downloads.to_string_lossy().into_owned(),
        }
    }
}

impl PathPolicy for AndroidPaths {
    fn resolve_inbound(&self, relative: &str) -> DriveResult<PathBuf> {
        let path = Self::safe_join(&self.uploads, relative)?;
        if !path.is_file() {
            return Err(DriveError::new("E_DRIVE_NOT_FOUND", "待上传文件不存在"));
        }
        Ok(path)
    }

    fn resolve_outbound(&self, relative: &str) -> DriveResult<PathBuf> {
        let path = Self::safe_join(&self.downloads, relative)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| DriveError::storage("创建下载目录失败"))?;
        }
        Ok(path)
    }

    fn to_relative(&self, absolute: &Path) -> DriveResult<String> {
        absolute
            .strip_prefix(&self.root)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .map_err(|_| DriveError::invalid("路径不在沙箱内"))
    }
}

type AndroidClient = DriveClient<SqliteRepo, HttpTransport, AndroidPaths, ProgressAdapter>;

#[derive(Object)]
pub struct AndroidDrive {
    core: Arc<AndroidClient>,
    paths: Arc<AndroidPaths>,
    cancels: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

#[uniffi::export]
impl AndroidDrive {
    #[uniffi::constructor]
    pub fn new(
        app_files_dir: String,
        base_url: String,
        tokens: Box<dyn TokenSource>,
        reporter: Box<dyn ProgressReporter>,
    ) -> Result<Arc<Self>, FfiError> {
        let root = PathBuf::from(app_files_dir);
        std::fs::create_dir_all(&root).map_err(|_| DriveError::storage("创建应用目录失败"))?;
        let paths = Arc::new(AndroidPaths::new(root)?);
        let db_path = paths.root.join("drive.sqlite3");
        let repo = Arc::new(SqliteRepo::open(&db_path)?);
        let transport = Arc::new(HttpTransport::new(
            &base_url,
            Arc::new(TokenAdapter(tokens)),
        )?);
        let sink = Arc::new(ProgressAdapter(reporter));
        let device_path = paths.root.join("device_id");
        let device_id = if device_path.exists() {
            std::fs::read_to_string(&device_path).unwrap_or_else(|_| "android".to_owned())
        } else {
            let id = format!("android-{}", std::process::id());
            let _ = std::fs::write(&device_path, &id);
            id
        };
        let core = Arc::new(DriveClient::new(
            repo,
            transport,
            paths.clone(),
            sink,
            device_id,
        ));
        Ok(Arc::new(Self {
            core,
            paths,
            cancels: Arc::new(Mutex::new(HashMap::new())),
        }))
    }

    pub fn paths(&self) -> FfiPaths {
        self.paths.ffi_paths()
    }

    /// 把 Kotlin 已写入 app cache 的文件复制进 uploads 沙箱，返回相对路径。
    pub fn import_file(&self, source_abs: String, target_name: String) -> Result<String, FfiError> {
        let source = PathBuf::from(source_abs);
        if !source.is_file() {
            return Err(DriveError::new("E_DRIVE_NOT_FOUND", "源文件不存在").into());
        }
        let name = Path::new(&target_name)
            .file_name()
            .and_then(|value| value.to_str())
            .filter(|value| !value.is_empty() && !value.contains(".."))
            .ok_or_else(|| DriveError::invalid("文件名非法"))?;
        let target = AndroidPaths::safe_join(&self.paths.uploads, name)?;
        let final_target = if target.exists() {
            let stem = Path::new(name)
                .file_stem()
                .and_then(|v| v.to_str())
                .unwrap_or(name);
            let ext = Path::new(name)
                .extension()
                .and_then(|v| v.to_str())
                .map(|v| format!(".{v}"))
                .unwrap_or_default();
            let mut candidate = target.clone();
            let mut index = 1u32;
            while candidate.exists() && index < 1000 {
                candidate = self.paths.uploads.join(format!("{stem}-{index}{ext}"));
                index += 1;
            }
            candidate
        } else {
            target
        };
        std::fs::copy(&source, &final_target)
            .map_err(|_| DriveError::storage("复制到 uploads 失败"))?;
        let relative = final_target
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| DriveError::storage("相对路径生成失败"))?
            .to_owned();
        Ok(relative)
    }

    pub async fn list_nodes(&self, include_deleted: bool) -> Result<Vec<FfiNode>, FfiError> {
        let nodes = self.core.list_nodes(None, include_deleted).await?;
        Ok(nodes.iter().map(FfiNode::from).collect())
    }

    pub async fn upload(
        &self,
        task_id: String,
        relative_path: String,
        sensitivity: String,
        parent_id: Option<String>,
    ) -> Result<FfiFileRef, FfiError> {
        let sensitivity = parse_sensitivity(&sensitivity)?;
        let cancel = CancellationToken::new();
        self.cancels
            .lock()
            .map_err(|_| DriveError::storage("取消表锁损坏"))?
            .insert(task_id.clone(), cancel.clone());
        let result = self
            .core
            .upload(
                &relative_path,
                parent_id.as_deref(),
                sensitivity,
                None,
                cancel,
            )
            .await;
        self.cancels
            .lock()
            .map_err(|_| DriveError::storage("取消表锁损坏"))?
            .remove(&task_id);
        let file = result?;
        let _ = self.core.list_nodes(None, false).await;
        Ok(ffi_file_ref(&file))
    }

    pub fn cancel(&self, task_id: String) {
        if let Ok(map) = self.cancels.lock() {
            if let Some(token) = map.get(&task_id) {
                token.cancel();
            }
        }
    }

    pub async fn resume_upload(&self, local_id: String) -> Result<FfiFileRef, FfiError> {
        let cancel = CancellationToken::new();
        self.cancels
            .lock()
            .map_err(|_| DriveError::storage("取消表锁损坏"))?
            .insert(local_id.clone(), cancel.clone());
        let result = self.core.resume_upload(&local_id, cancel).await;
        self.cancels
            .lock()
            .map_err(|_| DriveError::storage("取消表锁损坏"))?
            .remove(&local_id);
        Ok(ffi_file_ref(&result?))
    }

    pub async fn download(
        &self,
        file_id: String,
        relative_target: String,
        version: Option<i64>,
        reviewer_token: Option<String>,
    ) -> Result<(), FfiError> {
        self.core
            .download(
                &file_id,
                &relative_target,
                version,
                reviewer_token.as_deref(),
                CancellationToken::new(),
            )
            .await?;
        Ok(())
    }

    pub async fn replay_pending(&self) -> Result<u64, FfiError> {
        Ok(self.core.replay_pending().await? as u64)
    }
}

fn parse_sensitivity(raw: &str) -> DriveResult<Sensitivity> {
    match raw {
        "l1" => Ok(Sensitivity::L1),
        "l2" => Ok(Sensitivity::L2),
        "l3" => Ok(Sensitivity::L3),
        "l4" => Ok(Sensitivity::L4),
        _ => Err(DriveError::invalid("敏感级非法")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_policy_rejects_traversal() {
        let root = std::env::temp_dir().join(format!("android-uniffi-{}", std::process::id()));
        let paths = AndroidPaths::new(root.clone()).unwrap();
        assert!(paths.resolve_inbound("../secret").is_err());
        assert!(paths.resolve_outbound("/etc/passwd").is_err());
        assert_eq!(
            paths.to_relative(&root.join("downloads/a.txt")).unwrap(),
            "downloads/a.txt"
        );
    }

    #[test]
    fn sensitivity_is_default_deny() {
        assert_eq!(parse_sensitivity("l1").unwrap(), Sensitivity::L1);
        assert!(parse_sensitivity("L1").is_err());
    }
}
