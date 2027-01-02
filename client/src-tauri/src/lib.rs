//! Tauri 薄封装：command 注册、事件推送、路径白名单。
//! 不写业务逻辑，不把 token 或文件字节交给前端。

use std::{
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

use drafftink_contracts::FileRef;
use drive_core::DriveClient;
use drive_ports::{
    DriveError, DriveResult, EventPage, FileVersion, NodeMutation, NodeView, PathPolicy, PendingOp,
    PendingOpKind, ProgressEvent, ProgressSink, PurgeStats, QuotaView, Sensitivity, ShareView,
    TokenProvider, UploadTask,
};
use drive_storage_sqlite::SqliteRepo;
use drive_transport::HttpTransport;
use serde::Serialize;
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Debug, Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
}

impl From<DriveError> for CommandError {
    fn from(value: DriveError) -> Self {
        Self {
            code: value.code,
            message: value.message,
        }
    }
}

type Client = DriveClient<SqliteRepo, HttpTransport, DesktopPaths, TauriSink>;

struct TokenCell(Arc<Mutex<String>>);

impl TokenProvider for TokenCell {
    fn token(&self) -> Option<String> {
        let value = self.0.lock().ok()?.clone();
        if value.is_empty() {
            None
        } else {
            Some(value)
        }
    }
}

/// 路径白名单：只允许应用数据目录下的 uploads/downloads，拒绝绝对路径与 `..`。
struct DesktopPaths {
    root: PathBuf,
    upload_root: PathBuf,
    download_root: PathBuf,
}

impl DesktopPaths {
    fn new(root: PathBuf) -> DriveResult<Self> {
        let upload_root = root.join("uploads");
        let download_root = root.join("downloads");
        std::fs::create_dir_all(&upload_root)
            .map_err(|_| DriveError::storage("创建上传目录失败"))?;
        std::fs::create_dir_all(&download_root)
            .map_err(|_| DriveError::storage("创建下载目录失败"))?;
        Ok(Self {
            root,
            upload_root,
            download_root,
        })
    }

    fn safe_join(base: &Path, relative: &str) -> DriveResult<PathBuf> {
        let relative = Path::new(relative);
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(DriveError::invalid("只允许白名单内的相对路径"));
        }
        Ok(base.join(relative))
    }
}

impl PathPolicy for DesktopPaths {
    fn resolve_inbound(&self, relative: &str) -> DriveResult<PathBuf> {
        let path = Self::safe_join(&self.upload_root, relative)?;
        if !path.is_file() {
            return Err(DriveError::new("E_DRIVE_NOT_FOUND", "待上传文件不存在"));
        }
        Ok(path)
    }

    fn resolve_outbound(&self, relative: &str) -> DriveResult<PathBuf> {
        let path = Self::safe_join(&self.download_root, relative)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| DriveError::storage("创建下载目录失败"))?;
        }
        Ok(path)
    }

    fn to_relative(&self, absolute: &Path) -> DriveResult<String> {
        absolute
            .strip_prefix(&self.root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .map_err(|_| DriveError::invalid("路径不在白名单内"))
    }
}

struct TauriSink {
    app: tauri::AppHandle,
}

impl ProgressSink for TauriSink {
    fn emit(&self, event: &ProgressEvent) {
        let _ = self.app.emit("drive://progress", event);
    }
}

struct AppState {
    runtime: Mutex<Option<Arc<Client>>>,
    tokens: Arc<TokenCell>,
    paths: Arc<DesktopPaths>,
    app: tauri::AppHandle,
}

fn runtime(state: &AppState) -> DriveResult<Arc<Client>> {
    state
        .runtime
        .lock()
        .map_err(|_| DriveError::storage("运行时锁损坏"))?
        .clone()
        .ok_or_else(|| DriveError::new("E_DRIVE_UNAUTHORIZED", "请先配置服务地址与 token"))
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

/// 只取文件名，拒绝绝对路径与 `..`，避免把用户选中的整条路径带进白名单。
fn safe_basename(path: &Path) -> DriveResult<String> {
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .filter(|v| !v.is_empty() && !v.contains("..") && !v.contains('/') && !v.contains('\\'))
        .ok_or_else(|| DriveError::invalid("文件名非法"))?;
    Ok(name.to_owned())
}

/// 避免静默覆盖 uploads / downloads 目录里的同名文件。
fn unique_file_name(dir: &Path, name: &str) -> DriveResult<String> {
    if !dir.join(name).exists() {
        return Ok(name.to_owned());
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && ext.len() <= 10 => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    for index in 1..1000u32 {
        let candidate = format!("{stem}-{index}{ext}");
        if !dir.join(&candidate).exists() {
            return Ok(candidate);
        }
    }
    Err(DriveError::storage("无法分配唯一文件名"))
}

#[tauri::command]
async fn pick_upload_files(state: State<'_, AppState>) -> Result<Vec<String>, CommandError> {
    let app = state.app.clone();
    let upload_root = state.paths.upload_root.clone();
    let (sender, receiver) = oneshot::channel();
    app.dialog()
        .file()
        .set_directory(&upload_root)
        .set_title("选择要上传到网盘的文件")
        .pick_files(move |picked| {
            let _ = sender.send(picked);
        });
    let picked = receiver
        .await
        .map_err(|_| CommandError::from(DriveError::cancelled()))?
        .ok_or_else(|| CommandError::from(DriveError::cancelled()))?;
    let mut names = Vec::new();
    for file in picked {
        let source = file
            .into_path()
            .map_err(|_| CommandError::from(DriveError::invalid("无法读取所选文件路径")))?;
        let name = unique_file_name(&upload_root, &safe_basename(&source)?)?;
        let target = upload_root.join(&name);
        let source_copy = source.clone();
        let target_copy = target.clone();
        tokio::task::spawn_blocking(move || {
            if source_copy == target_copy {
                return Ok(());
            }
            std::fs::copy(&source_copy, &target_copy)
                .map(|_| ())
                .map_err(|_| DriveError::storage("复制文件到 uploads 目录失败"))
        })
        .await
        .map_err(|_| CommandError::from(DriveError::storage("后台复制失败")))??;
        names.push(name);
    }
    Ok(names)
}

#[tauri::command]
async fn save_download_target(
    state: State<'_, AppState>,
    suggested_name: Option<String>,
) -> Result<String, CommandError> {
    let app = state.app.clone();
    let download_root = state.paths.download_root.clone();
    let mut builder = app
        .dialog()
        .file()
        .set_directory(&download_root)
        .set_title("选择下载保存位置");
    if let Some(name) = suggested_name.filter(|v| !v.is_empty()) {
        builder = builder.set_file_name(safe_basename(Path::new(&name))?);
    }
    let (sender, receiver) = oneshot::channel();
    builder.save_file(move |picked| {
        let _ = sender.send(picked);
    });
    let picked = receiver
        .await
        .map_err(|_| CommandError::from(DriveError::cancelled()))?
        .ok_or_else(|| CommandError::from(DriveError::cancelled()))?
        .into_path()
        .map_err(|_| CommandError::from(DriveError::invalid("无法读取保存路径")))?;
    let file_name = safe_basename(&picked)?;
    let parent = picked
        .parent()
        .ok_or_else(|| CommandError::from(DriveError::invalid("保存路径非法")))?;
    let canonical_parent = parent
        .canonicalize()
        .map_err(|_| CommandError::from(DriveError::invalid("保存目录不存在")))?;
    let canonical_root = download_root
        .canonicalize()
        .map_err(|_| CommandError::from(DriveError::storage("下载目录不存在")))?;
    let relative = canonical_parent
        .strip_prefix(&canonical_root)
        .map_err(|_| CommandError::from(DriveError::invalid("只能保存到 downloads 白名单目录")))?;
    let target = relative
        .join(file_name)
        .to_string_lossy()
        .replace('\\', "/");
    Ok(target.trim_start_matches('/').to_owned())
}

#[tauri::command]
async fn configure(
    state: State<'_, AppState>,
    base_url: String,
    token: String,
) -> Result<(), CommandError> {
    *state
        .tokens
        .0
        .lock()
        .map_err(|_| CommandError::from(DriveError::storage("token 锁损坏")))? = token;
    let transport = Arc::new(HttpTransport::new(&base_url, state.tokens.clone())?);
    let db_path = state.paths.root.join("drive.sqlite3");
    let repo = Arc::new(SqliteRepo::open(&db_path)?);
    let sink = Arc::new(TauriSink {
        app: state.app.clone(),
    });
    let device_path = state.paths.root.join("device_id");
    let device_id = if device_path.exists() {
        std::fs::read_to_string(&device_path).unwrap_or_else(|_| Uuid::new_v4().to_string())
    } else {
        let id = Uuid::new_v4().to_string();
        let _ = std::fs::write(&device_path, &id);
        id
    };
    let client = Arc::new(DriveClient::new(
        repo,
        transport,
        state.paths.clone(),
        sink,
        device_id,
    ));
    *state
        .runtime
        .lock()
        .map_err(|_| CommandError::from(DriveError::storage("运行时锁损坏")))? = Some(client);
    Ok(())
}

#[tauri::command]
async fn list_nodes(
    state: State<'_, AppState>,
    parent_id: Option<String>,
    include_deleted: bool,
) -> Result<Vec<NodeView>, CommandError> {
    Ok(runtime(&state)?
        .list_nodes(parent_id.as_deref(), include_deleted)
        .await?)
}

#[tauri::command]
async fn cached_nodes(
    state: State<'_, AppState>,
    parent_id: Option<String>,
    include_deleted: bool,
) -> Result<Vec<NodeView>, CommandError> {
    Ok(runtime(&state)?
        .cached_nodes(parent_id.as_deref(), include_deleted)
        .await?)
}

#[tauri::command]
async fn search_nodes(
    state: State<'_, AppState>,
    query: String,
    limit: Option<i64>,
) -> Result<Vec<NodeView>, CommandError> {
    Ok(runtime(&state)?
        .search_nodes(&query, limit.unwrap_or(50))
        .await?)
}

#[tauri::command]
async fn list_local_files(state: State<'_, AppState>) -> Result<Vec<String>, CommandError> {
    let paths = &state.paths.upload_root;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(paths)
        .map_err(|_| CommandError::from(DriveError::storage("读取上传目录失败")))?
    {
        let entry = entry.map_err(|_| CommandError::from(DriveError::storage("读取目录项失败")))?;
        if entry.path().is_file() {
            out.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    out.sort();
    Ok(out)
}

#[tauri::command]
async fn upload(
    state: State<'_, AppState>,
    relative_path: String,
    parent_id: Option<String>,
    sensitivity: String,
    version_of: Option<String>,
) -> Result<FileRef, CommandError> {
    let client = runtime(&state)?;
    let file = client
        .upload(
            &relative_path,
            parent_id.as_deref(),
            parse_sensitivity(&sensitivity)?,
            version_of.as_deref(),
            CancellationToken::new(),
        )
        .await?;
    let _ = client.list_nodes(None, false).await;
    Ok(file)
}

#[tauri::command]
async fn resume_upload(
    state: State<'_, AppState>,
    local_id: String,
) -> Result<FileRef, CommandError> {
    Ok(runtime(&state)?
        .resume_upload(&local_id, CancellationToken::new())
        .await?)
}

#[tauri::command]
async fn cancel_upload(state: State<'_, AppState>, local_id: String) -> Result<(), CommandError> {
    Ok(runtime(&state)?.cancel_upload(&local_id).await?)
}

#[tauri::command]
async fn uploads(state: State<'_, AppState>) -> Result<Vec<UploadTask>, CommandError> {
    Ok(runtime(&state)?.uploads().await?)
}

#[tauri::command]
async fn download(
    state: State<'_, AppState>,
    file_id: String,
    relative_target: String,
    version: Option<i64>,
    reviewer_token: Option<String>,
) -> Result<(), CommandError> {
    Ok(runtime(&state)?
        .download(
            &file_id,
            &relative_target,
            version,
            reviewer_token.as_deref(),
            CancellationToken::new(),
        )
        .await?)
}

/// 用系统默认程序打开文件。只接受 downloads 白名单内的相对路径，
/// 防止把任意路径交给系统 shell。
fn open_with_system_app(path: &Path) -> DriveResult<()> {
    #[cfg(target_os = "windows")]
    let program = "explorer";
    #[cfg(target_os = "macos")]
    let program = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let program = "xdg-open";
    std::process::Command::new(program)
        .arg(path)
        .spawn()
        .map_err(|_| DriveError::storage("无法调用系统默认程序打开文件"))?;
    Ok(())
}

/// 下载文件到 downloads 沙箱（同名自动加序号），再用系统默认程序打开。
/// 返回实际落盘的相对路径；L3+ 由 Rust core 解密后落盘，字节不经过前端。
#[tauri::command]
async fn download_and_open(
    state: State<'_, AppState>,
    file_id: String,
    suggested_name: String,
    version: Option<i64>,
    reviewer_token: Option<String>,
) -> Result<String, CommandError> {
    let client = runtime(&state)?;
    let target = unique_file_name(
        &state.paths.download_root,
        &safe_basename(Path::new(&suggested_name))?,
    )?;
    client
        .download(
            &file_id,
            &target,
            version,
            reviewer_token.as_deref(),
            CancellationToken::new(),
        )
        .await?;
    let resolved = state.paths.resolve_outbound(&target)?;
    open_with_system_app(&resolved)?;
    Ok(target)
}

#[tauri::command]
async fn create_share(
    state: State<'_, AppState>,
    file_id: String,
    permission: String,
    ttl_seconds: Option<i64>,
) -> Result<ShareView, CommandError> {
    Ok(runtime(&state)?
        .share(&file_id, &permission, ttl_seconds)
        .await?)
}

#[tauri::command]
async fn revoke_share(state: State<'_, AppState>, jti: String) -> Result<(), CommandError> {
    Ok(runtime(&state)?.revoke_share(&jti).await?)
}

#[tauri::command]
async fn list_versions(
    state: State<'_, AppState>,
    file_id: String,
) -> Result<Vec<FileVersion>, CommandError> {
    Ok(runtime(&state)?.versions(&file_id).await?)
}

#[tauri::command]
async fn activate_version(
    state: State<'_, AppState>,
    file_id: String,
    version: i64,
) -> Result<FileRef, CommandError> {
    Ok(runtime(&state)?.activate_version(&file_id, version).await?)
}

#[tauri::command]
async fn events(
    state: State<'_, AppState>,
    since: Option<String>,
    limit: Option<i64>,
) -> Result<EventPage, CommandError> {
    Ok(runtime(&state)?
        .events(since.as_deref(), limit.unwrap_or(50))
        .await?)
}

#[tauri::command]
async fn quota(state: State<'_, AppState>) -> Result<QuotaView, CommandError> {
    Ok(runtime(&state)?.quota().await?)
}

#[tauri::command]
async fn purge_node(
    state: State<'_, AppState>,
    node_id: String,
) -> Result<PurgeStats, CommandError> {
    Ok(runtime(&state)?.purge_node(&node_id).await?)
}

#[tauri::command]
async fn queue_rename(
    state: State<'_, AppState>,
    node_id: String,
    name: String,
) -> Result<(), CommandError> {
    runtime(&state)?
        .queue_op(
            PendingOpKind::Rename,
            &node_id,
            serde_json::json!({ "name": name }),
        )
        .await?;
    Ok(())
}

#[tauri::command]
async fn queue_delete(state: State<'_, AppState>, node_id: String) -> Result<(), CommandError> {
    runtime(&state)?
        .queue_op(PendingOpKind::Delete, &node_id, serde_json::json!({}))
        .await?;
    Ok(())
}

#[tauri::command]
async fn queue_restore(state: State<'_, AppState>, node_id: String) -> Result<(), CommandError> {
    runtime(&state)?
        .queue_op(PendingOpKind::Restore, &node_id, serde_json::json!({}))
        .await?;
    Ok(())
}

#[tauri::command]
async fn pending_ops(state: State<'_, AppState>) -> Result<Vec<PendingOp>, CommandError> {
    Ok(runtime(&state)?.pending_ops().await?)
}

#[tauri::command]
async fn replay_pending(state: State<'_, AppState>) -> Result<usize, CommandError> {
    Ok(runtime(&state)?.replay_pending().await?)
}

#[tauri::command]
async fn rename_node(
    state: State<'_, AppState>,
    node_id: String,
    name: String,
) -> Result<NodeView, CommandError> {
    Ok(runtime(&state)?
        .mutate_node(&node_id, &NodeMutation::Rename { name })
        .await?)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let root = app
                .path()
                .app_data_dir()
                .map_err(|_| "无法定位应用数据目录")?;
            let paths = Arc::new(DesktopPaths::new(root).map_err(|e| e.message)?);
            app.manage(AppState {
                runtime: Mutex::new(None),
                tokens: Arc::new(TokenCell(Arc::new(Mutex::new(String::new())))),
                paths,
                app: app.handle().clone(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            configure,
            list_nodes,
            cached_nodes,
            search_nodes,
            list_local_files,
            pick_upload_files,
            save_download_target,
            upload,
            resume_upload,
            cancel_upload,
            uploads,
            download,
            download_and_open,
            create_share,
            revoke_share,
            list_versions,
            activate_version,
            events,
            quota,
            purge_node,
            queue_rename,
            queue_delete,
            queue_restore,
            pending_ops,
            replay_pending,
            rename_node
        ])
        .run(tauri::generate_context!())
        .expect("启动网盘客户端失败");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_policy_rejects_traversal_and_absolute() {
        let dir = std::env::temp_dir().join(format!("drive-bridge-{}", Uuid::new_v4()));
        let paths = DesktopPaths::new(dir.clone()).unwrap();
        assert!(paths.resolve_inbound("../secret.txt").is_err());
        assert!(paths.resolve_outbound("/etc/passwd").is_err());
        assert!(paths.resolve_outbound("a/b.txt").is_ok());
        assert_eq!(
            paths.to_relative(&dir.join("downloads/a.txt")).unwrap(),
            "downloads/a.txt"
        );
    }

    #[test]
    fn sensitivity_parser_is_default_deny() {
        assert_eq!(parse_sensitivity("l3").unwrap(), Sensitivity::L3);
        assert!(parse_sensitivity("L3").is_err());
        assert!(parse_sensitivity("l9").is_err());
    }
}
