//! # drafftink-drive-link
//!
//! 跨产品接入校本网盘的**轻量客户端**（P5）：把本地字节上传到网盘并创建能力卡券分享，
//! 供 camera（展台拍照）、drn（笔记 `.drn` 快照）等产品直接复用，避免各端重复实现
//! 「上传意图 → 预签名 PUT → 完成 → FileRef / 分享」协议。
//!
//! 约束与网盘服务端一致：
//! - 身份令牌由宿主产品注入（`aud=drive` 的 access token），不经前端；
//! - 字节直传预签名 URL，不经过网盘 axum；请求只携带 `FileRef` 与能力卡券 ID；
//! - 默认 L1 敏感级；`L3+` 需要客户端封装加密，本轻量客户端明确拒绝而非明文上传。

use std::time::Duration;

use drafftink_contracts::{Capability, FileRef};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// 环境变量：网盘服务地址（如 `http://127.0.0.1:8080`）。
pub const ENV_BASE_URL: &str = "DRIVE_BASE_URL";
/// 环境变量：`aud=drive` 的 access token（由宿主产品登录态注入）。
pub const ENV_TOKEN: &str = "DRIVE_TOKEN";

const DEFAULT_PART_SIZE: u64 = 8 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error("E_DRIVE_LINK_CONFIG: {0}")]
    Config(String),
    #[error("E_DRIVE_LINK_NETWORK: {0}")]
    Network(String),
    #[error("E_DRIVE_LINK_PROTOCOL: {0}")]
    Protocol(String),
    #[error("E_DRIVE_{code}: {message}")]
    Server {
        status: u16,
        code: String,
        message: String,
    },
}

impl LinkError {
    /// 便于上层按稳定码分支的机器码。
    pub fn code(&self) -> &str {
        match self {
            LinkError::Config(_) => "E_DRIVE_LINK_CONFIG",
            LinkError::Network(_) => "E_DRIVE_LINK_NETWORK",
            LinkError::Protocol(_) => "E_DRIVE_LINK_PROTOCOL",
            LinkError::Server { code, .. } => code,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveLinkConfig {
    pub base_url: String,
    pub token: String,
}

impl DriveLinkConfig {
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self, LinkError> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_owned();
        let token = token.into().trim().to_owned();
        if base_url.is_empty() || token.is_empty() {
            return Err(LinkError::Config(
                "DRIVE_BASE_URL 与 DRIVE_TOKEN 均不能为空".into(),
            ));
        }
        Ok(Self { base_url, token })
    }

    /// 从环境变量读取（`DRIVE_BASE_URL` / `DRIVE_TOKEN`）。
    pub fn from_env() -> Result<Self, LinkError> {
        let base = std::env::var(ENV_BASE_URL).unwrap_or_default();
        let token = std::env::var(ENV_TOKEN).unwrap_or_default();
        Self::new(base, token)
    }
}

#[derive(Clone, Debug)]
pub struct UploadFile<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub bytes: &'a [u8],
    pub parent_id: Option<&'a str>,
    /// `l1`（默认）/ `l2`；`l3`/`l4` 需要客户端加密，本客户端拒绝。
    pub sensitivity: Option<&'a str>,
    /// 幂等键（同设备 + 同 change_id 重放返回同一上传意图）；缺省每次随机。
    pub change_id: Option<&'a str>,
}

impl<'a> UploadFile<'a> {
    pub fn new(name: &'a str, mime: &'a str, bytes: &'a [u8]) -> Self {
        Self {
            name,
            mime,
            bytes,
            parent_id: None,
            sensitivity: None,
            change_id: None,
        }
    }

    pub fn with_parent(mut self, parent_id: &'a str) -> Self {
        self.parent_id = Some(parent_id);
        self
    }

    pub fn with_sensitivity(mut self, sensitivity: &'a str) -> Self {
        self.sensitivity = Some(sensitivity);
        self
    }

    fn validate(&self) -> Result<(), LinkError> {
        if self.name.trim().is_empty() || self.mime.trim().is_empty() {
            return Err(LinkError::Config("文件名与 MIME 不能为空".into()));
        }
        if self.bytes.is_empty() {
            return Err(LinkError::Config("不能上传空文件".into()));
        }
        if self.name.contains(['/', '\\']) || self.name.contains("..") {
            return Err(LinkError::Config("文件名不得包含路径分隔符或 ../".into()));
        }
        if let Some(s) = self.sensitivity {
            if !matches!(s, "l1" | "l2" | "l3" | "l4") {
                return Err(LinkError::Config(format!("未知敏感级别: {s}")));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareInfo {
    pub jti: String,
    pub file_id: String,
    pub capability_token: String,
    pub permission: Capability,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Clone, Debug)]
pub struct UploadOutcome {
    pub file: FileRef,
    pub share: Option<ShareInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadIntent {
    upload_id: String,
    #[serde(default)]
    part_size: u64,
    #[serde(default)]
    part_count: u32,
    instant_file: Option<FileRef>,
    encryption: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PresignedPart {
    part_number: u32,
    url: String,
    #[serde(default)]
    headers: Vec<HeaderPair>,
}

#[derive(Deserialize)]
struct HeaderPair {
    name: String,
    value: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PartEtag {
    part_number: u32,
    etag: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadLink {
    url: String,
    file: FileRef,
    encryption: Option<Value>,
}

#[derive(Deserialize)]
struct ErrorPayload {
    code: String,
    message: String,
}

/// 上传字节到校本网盘的客户端。
#[derive(Clone)]
pub struct DriveLinkClient {
    http: Client,
    base_url: String,
    token: String,
    device_id: String,
}

impl std::fmt::Debug for DriveLinkClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // token 是凭据：Debug 只显示服务地址与设备标识，绝不输出 token。
        f.debug_struct("DriveLinkClient")
            .field("base_url", &self.base_url)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

impl DriveLinkClient {
    pub fn new(cfg: DriveLinkConfig, device_id: impl Into<String>) -> Result<Self, LinkError> {
        let http = Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| LinkError::Network("HTTP 客户端初始化失败".into()))?;
        Ok(Self {
            http,
            base_url: cfg.base_url,
            token: cfg.token,
            device_id: device_id.into(),
        })
    }

    pub fn from_env(device_id: impl Into<String>) -> Result<Self, LinkError> {
        Self::new(DriveLinkConfig::from_env()?, device_id)
    }

    /// 只凭分享能力卡券下载/打开快照的客户端：无需配置 `DRIVE_TOKEN`（接收端免登录）。
    pub fn capability_only(
        base_url: impl Into<String>,
        device_id: impl Into<String>,
    ) -> Result<Self, LinkError> {
        let base_url = base_url.into().trim().trim_end_matches('/').to_owned();
        if base_url.is_empty() {
            return Err(LinkError::Config("DRIVE_BASE_URL 不能为空".into()));
        }
        let http = Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|_| LinkError::Network("HTTP 客户端初始化失败".into()))?;
        Ok(Self {
            http,
            base_url,
            token: String::new(),
            device_id: device_id.into(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url, path.trim_start_matches('/'))
    }

    async fn parse<T: DeserializeOwned>(response: reqwest::Response) -> Result<T, LinkError> {
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|_| LinkError::Network("读取响应失败".into()))?;
        if !status.is_success() {
            if let Ok(payload) = serde_json::from_str::<ErrorPayload>(&text) {
                return Err(LinkError::Server {
                    status: status.as_u16(),
                    code: payload.code,
                    message: payload.message,
                });
            }
            let code = match status {
                StatusCode::UNAUTHORIZED => "E_DRIVE_UNAUTHORIZED",
                StatusCode::FORBIDDEN => "E_DRIVE_FORBIDDEN",
                StatusCode::NOT_FOUND => "E_DRIVE_NOT_FOUND",
                StatusCode::CONFLICT => "E_DRIVE_CONFLICT",
                StatusCode::TOO_MANY_REQUESTS => "E_DRIVE_RATE_LIMITED",
                _ => "E_DRIVE_NETWORK",
            };
            return Err(LinkError::Server {
                status: status.as_u16(),
                code: code.to_owned(),
                message: format!("请求失败（HTTP {}）", status.as_u16()),
            });
        }
        serde_json::from_str(&text)
            .map_err(|_| LinkError::Protocol("网盘响应 JSON 格式非法".into()))
    }

    async fn send<T: DeserializeOwned>(&self, builder: RequestBuilder) -> Result<T, LinkError> {
        let builder = if self.token.is_empty() {
            builder
        } else {
            builder.bearer_auth(&self.token)
        };
        let response = builder
            .send()
            .await
            .map_err(|e| LinkError::Network(format!("网络请求失败: {e}")))?;
        Self::parse(response).await
    }

    /// 上传一个文件：意图 → 秒传直返 / 预签名分片 PUT → 完成 → `FileRef`。
    ///
    /// 失败时尽力调用 cancel 释放网盘侧预留，不掩盖原始错误。
    pub async fn upload_bytes(&self, file: UploadFile<'_>) -> Result<FileRef, LinkError> {
        file.validate()?;
        if matches!(file.sensitivity, Some("l3" | "l4")) {
            return Err(LinkError::Config(
                "L3+ 敏感级需客户端封装加密，轻量客户端不支持明文上传".into(),
            ));
        }
        let content_hash = sha256_hex(file.bytes);
        let change_id = file
            .change_id
            .map(str::to_owned)
            .unwrap_or_else(|| format!("link-{}", uuid_like()));
        let body = json!({
            "parentId": file.parent_id,
            "name": file.name,
            "sizeBytes": file.bytes.len() as u64,
            "mime": file.mime,
            "contentHash": content_hash,
            "deviceId": self.device_id,
            "changeId": change_id,
            "sensitivity": file.sensitivity.unwrap_or("l1"),
        });
        let intent: UploadIntent = self
            .send(self.http.post(self.url("api/drive/uploads")).json(&body))
            .await?;
        if let Some(ready) = intent.instant_file {
            return Ok(ready);
        }
        if intent.encryption.is_some() {
            self.cancel_quiet(&intent.upload_id).await;
            return Err(LinkError::Protocol(
                "服务端要求 L3+ 加密，本客户端不支持".into(),
            ));
        }
        match self.upload_parts(&intent, file.bytes).await {
            Ok(etags) => {
                let result: Result<FileRef, LinkError> = self
                    .send(
                        self.http
                            .post(
                                self.url(&format!(
                                    "api/drive/uploads/{}/complete",
                                    intent.upload_id
                                )),
                            )
                            .json(&json!({ "parts": etags })),
                    )
                    .await;
                if result.is_err() {
                    self.cancel_quiet(&intent.upload_id).await;
                }
                result
            }
            Err(err) => {
                self.cancel_quiet(&intent.upload_id).await;
                Err(err)
            }
        }
    }

    async fn upload_parts(
        &self,
        intent: &UploadIntent,
        bytes: &[u8],
    ) -> Result<Vec<PartEtag>, LinkError> {
        let parts: Vec<PresignedPart> = self
            .send(
                self.http
                    .get(self.url(&format!("api/drive/uploads/{}/parts", intent.upload_id))),
            )
            .await?;
        let part_size = if intent.part_size == 0 {
            DEFAULT_PART_SIZE
        } else {
            intent.part_size
        };
        let expected = if intent.part_count == 0 {
            1
        } else {
            intent.part_count
        };
        if parts.len() as u32 != expected {
            return Err(LinkError::Protocol(format!(
                "预签名分片数量不符：期望 {expected}，实际 {}",
                parts.len()
            )));
        }
        let mut etags = Vec::with_capacity(parts.len());
        for part in parts {
            let offset =
                (part.part_number.saturating_sub(1) as usize).saturating_mul(part_size as usize);
            if offset >= bytes.len() {
                return Err(LinkError::Protocol(format!(
                    "分片 {} 超出文件大小",
                    part.part_number
                )));
            }
            let end = (offset + part_size as usize).min(bytes.len());
            let chunk = &bytes[offset..end];
            let mut builder = self.http.put(&part.url);
            for header in &part.headers {
                let name = reqwest::header::HeaderName::from_bytes(header.name.as_bytes())
                    .map_err(|_| LinkError::Protocol("预签名头名称非法".into()))?;
                let value = reqwest::header::HeaderValue::from_str(&header.value)
                    .map_err(|_| LinkError::Protocol("预签名头取值非法".into()))?;
                builder = builder.header(name, value);
            }
            let response = builder
                .body(chunk.to_vec())
                .send()
                .await
                .map_err(|_| LinkError::Network("分片上传失败".into()))?;
            if !response.status().is_success() {
                return Err(LinkError::Server {
                    status: response.status().as_u16(),
                    code: "E_DRIVE_UPLOAD_PART".into(),
                    message: format!("分片 {} 上传被拒绝", part.part_number),
                });
            }
            let etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
                .ok_or_else(|| LinkError::Protocol("预签名上传未返回 ETag".into()))?;
            etags.push(PartEtag {
                part_number: part.part_number,
                etag,
            });
        }
        Ok(etags)
    }

    async fn cancel_quiet(&self, upload_id: &str) {
        let _ = self
            .http
            .post(self.url(&format!("api/drive/uploads/{upload_id}/cancel")))
            .bearer_auth(&self.token)
            .send()
            .await;
    }

    /// 为文件创建能力卡券式分享（默认 `viewer`）。
    pub async fn create_share(
        &self,
        file_id: &str,
        permission: Option<&str>,
        ttl_seconds: Option<i64>,
    ) -> Result<ShareInfo, LinkError> {
        if file_id.trim().is_empty() {
            return Err(LinkError::Config("file_id 不能为空".into()));
        }
        let permission = permission.unwrap_or("viewer");
        if !matches!(permission, "viewer" | "commenter" | "editor") {
            return Err(LinkError::Config(format!("未知分享权限: {permission}")));
        }
        let body = json!({
            "fileId": file_id,
            "permission": permission,
            "ttlSeconds": ttl_seconds,
        });
        self.send(self.http.post(self.url("api/drive/shares")).json(&body))
            .await
    }

    /// 一步完成「上传 + 可选分享」：`share_ttl_seconds = Some(ttl)` 时同时签发查看卡券。
    pub async fn upload_and_share(
        &self,
        file: UploadFile<'_>,
        share_ttl_seconds: Option<i64>,
    ) -> Result<UploadOutcome, LinkError> {
        let file = self.upload_bytes(file).await?;
        let share = match share_ttl_seconds {
            Some(ttl) => Some(
                self.create_share(&file.file_id, Some("viewer"), Some(ttl))
                    .await?,
            ),
            None => None,
        };
        Ok(UploadOutcome { file, share })
    }

    /// 校验跨产品 `FileRef`：取回网盘侧权威引用，不下载文件字节、不签发下载 URL。
    ///
    /// `expected_sha256` 可用于核对深链携带的 `docHash` 或业务记录的哈希。
    pub async fn resolve_file_ref(
        &self,
        file_id: &str,
        expected_sha256: Option<&str>,
    ) -> Result<FileRef, LinkError> {
        if file_id.trim().is_empty() {
            return Err(LinkError::Config("file_id 不能为空".into()));
        }
        let reference: FileRef = self
            .send(
                self.http
                    .get(self.url(&format!("api/drive/refs/{file_id}"))),
            )
            .await?;
        Self::check_ref(&reference, file_id, expected_sha256)?;
        Ok(reference)
    }

    /// 仅凭分享能力卡券解析引用（接收端免登录），用于核验深链引用与撤销状态。
    pub async fn resolve_file_ref_by_capability(
        &self,
        file_id: &str,
        capability_token: &str,
        expected_sha256: Option<&str>,
    ) -> Result<FileRef, LinkError> {
        if file_id.trim().is_empty() || capability_token.trim().is_empty() {
            return Err(LinkError::Config("file_id 与 capability 不能为空".into()));
        }
        let url = format!(
            "{}?capability={}",
            self.url(&format!("api/drive/refs/{file_id}")),
            urlencode(capability_token)
        );
        let reference: FileRef = self.send(self.http.get(url)).await?;
        Self::check_ref(&reference, file_id, expected_sha256)?;
        Ok(reference)
    }

    fn check_ref(
        reference: &FileRef,
        file_id: &str,
        expected_sha256: Option<&str>,
    ) -> Result<(), LinkError> {
        if !reference.is_well_formed() || reference.file_id != file_id {
            return Err(LinkError::Protocol(
                "网盘返回的 FileRef 格式非法或与请求 file_id 不一致".into(),
            ));
        }
        if let Some(expected) = expected_sha256 {
            if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(LinkError::Config(
                    "expected_sha256 必须是 64 位十六进制 SHA-256".into(),
                ));
            }
            if reference.content_hash != expected {
                return Err(LinkError::Protocol(format!(
                    "FileRef.content_hash 与期望不符: 期望 {expected}, 实际 {}",
                    reference.content_hash
                )));
            }
        }
        Ok(())
    }

    /// 仅凭分享能力卡券下载网盘文件字节（无需 Bearer 身份 token）。
    ///
    /// 先换短时预签名下载 URL，再直连对象存储取字节，按 `FileRef.content_hash`
    /// 及调用方提供的 `expected_sha256`（如白板卡 `docHash`）双重校验内容完整性。
    pub async fn download_with_capability(
        &self,
        file_id: &str,
        capability_token: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Vec<u8>, LinkError> {
        if file_id.trim().is_empty() || capability_token.trim().is_empty() {
            return Err(LinkError::Config("file_id 与 capability 不能为空".into()));
        }
        if let Some(expected) = expected_sha256 {
            if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(LinkError::Config(
                    "expected_sha256 必须是 64 位十六进制 SHA-256".into(),
                ));
            }
        }
        let url = format!(
            "{}?capability={}",
            self.url(&format!("api/drive/files/{file_id}/share-download")),
            urlencode(capability_token)
        );
        let link: DownloadLink = self.send(self.http.get(url)).await?;
        if link.encryption.is_some() {
            return Err(LinkError::Protocol(
                "L3+ 加密文件需独立解密流程，轻量客户端不支持".into(),
            ));
        }
        if link.file.file_id != file_id {
            return Err(LinkError::Protocol(
                "下载响应的 FileRef 与请求 file_id 不一致".into(),
            ));
        }
        let response = self
            .http
            .get(&link.url)
            .send()
            .await
            .map_err(|_| LinkError::Network("对象存储下载失败".into()))?;
        if !response.status().is_success() {
            return Err(LinkError::Server {
                status: response.status().as_u16(),
                code: "E_DRIVE_DOWNLOAD_FAILED".into(),
                message: format!("下载被拒绝（HTTP {}）", response.status().as_u16()),
            });
        }
        let bytes = response
            .bytes()
            .await
            .map_err(|_| LinkError::Network("读取下载内容失败".into()))?
            .to_vec();
        let actual = sha256_hex(&bytes);
        if actual != link.file.content_hash {
            return Err(LinkError::Protocol(format!(
                "下载内容与网盘 FileRef.content_hash 不符: 期望 {}, 实际 {}",
                link.file.content_hash, actual
            )));
        }
        if let Some(expected) = expected_sha256 {
            if actual != expected {
                return Err(LinkError::Protocol(format!(
                    "下载内容与深链 docHash 不符: 期望 {expected}, 实际 {actual}"
                )));
            }
        }
        Ok(bytes)
    }
}

fn urlencode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

fn uuid_like() -> String {
    // 不引入 uuid 依赖：用随机时间纳秒 + 进程 id 拼接幂等 change_id。
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{now:x}-{}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, State},
        http::{HeaderMap, StatusCode},
        response::IntoResponse,
        routing::{get, post, put},
        Json, Router,
    };
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    };

    #[derive(Default)]
    struct MockState {
        multipart: bool,
        instant: bool,
        require_l3: bool,
        fail_complete: AtomicBool,
        seen_auth: Mutex<Vec<String>>,
        seen_upload: Mutex<Option<Value>>,
        seen_share: Mutex<Option<Value>>,
        completed_parts: Mutex<Option<Value>>,
        cancelled: Mutex<Vec<String>>,
        uploaded_bodies: Mutex<Vec<Vec<u8>>>,
    }

    /// 由于预签名地址要在监听后才确定端口，测试用固定占位端口替换：测试里用 2 个独立端口不可行，
    /// 因此把 parts 返回的 URL 用请求的 Host 头拼接——这里改用动态端口闭包。
    async fn spawn(instant: bool, multipart: bool, require_l3: bool) -> (String, Arc<MockState>) {
        let state = Arc::new(MockState {
            multipart,
            instant,
            require_l3,
            ..Default::default()
        });
        let state_for_parts = state.clone();
        let app = Router::new()
            .route(
                "/api/drive/uploads",
                post(
                    |State(st): State<Arc<MockState>>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        st.seen_auth.lock().unwrap().push(
                            headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_string(),
                        );
                        *st.seen_upload.lock().unwrap() = Some(body);
                        let instant_file = if st.instant {
                            Some(serde_json::json!({
                                "fileId": "file-instant",
                                "objectKey": "d/school-1/ab/cd/instant",
                                "contentHash": "a".repeat(64),
                                "sizeBytes": 5,
                                "mime": "image/jpeg"
                            }))
                        } else {
                            None
                        };
                        let part_count = if st.multipart { 3 } else { 1 };
                        Json(serde_json::json!({
                            "uploadId": "up-1",
                            "objectKey": "d/school-1/ab/cd/up-1",
                            "partSize": 5,
                            "partCount": part_count,
                            "instantFile": instant_file,
                            "duplicate": false,
                            "encryption": if st.require_l3 { Some(serde_json::json!({"algorithm":"AES-256-GCM"})) } else { None }
                        }))
                    },
                ),
            )
            .route(
                "/api/drive/uploads/{id}/parts",
                get(
                    |State(_st): State<Arc<MockState>>,
                     headers: HeaderMap| async move {
                        // 用 mock 主机的 Host 生成预签名 URL，避免端口未知。
                        let host = headers
                            .get("host")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("127.0.0.1")
                            .to_string();
                        let base = format!("http://{host}");
                        let count = if state_for_parts.multipart { 3u32 } else { 1u32 };
                        let mut parts = Vec::new();
                        for n in 1..=count {
                            parts.push(serde_json::json!({
                                "partNumber": n,
                                "url": format!("{base}/s3/part/{n}"),
                                "headers": [{"name": "x-drive-test", "value": "ok"}]
                            }));
                        }
                        Json(parts)
                    },
                ),
            )
            .route(
                "/s3/part/{n}",
                put(
                    |State(st): State<Arc<MockState>>,
                     Path(n): Path<u32>,
                     headers: HeaderMap,
                     body: axum::body::Bytes| async move {
                        if headers.get("x-drive-test").and_then(|v| v.to_str().ok()) != Some("ok") {
                            return StatusCode::FORBIDDEN.into_response();
                        }
                        st.uploaded_bodies.lock().unwrap().push(body.to_vec());
                        let mut resp = axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .body(axum::body::Body::empty())
                            .unwrap();
                        resp.headers_mut()
                            .insert("etag", format!("\"etag-{n}\"").parse().unwrap());
                        resp
                    },
                ),
            )
            .route(
                "/api/drive/uploads/{id}/complete",
                post(
                    |State(st): State<Arc<MockState>>, Json(body): Json<Value>| async move {
                        if st.fail_complete.load(Ordering::SeqCst) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"code":"E_DRIVE_CONTENT_HASH_MISMATCH","message":"hash mismatch"})),
                            );
                        }
                        *st.completed_parts.lock().unwrap() = Some(body);
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "fileId": "file-1",
                                "objectKey": "d/school-1/ab/cd/file-1",
                                "contentHash": "b".repeat(64),
                                "sizeBytes": 8,
                                "mime": "application/x-drn"
                            })),
                        )
                    },
                ),
            )
            .route(
                "/api/drive/uploads/{id}/cancel",
                post(
                    |State(st): State<Arc<MockState>>, Path(id): Path<String>| async move {
                        st.cancelled.lock().unwrap().push(id);
                        Json(serde_json::json!({"cancelled": true}))
                    },
                ),
            )
            .route(
                "/api/drive/shares",
                post(
                    |State(st): State<Arc<MockState>>, Json(body): Json<Value>| async move {
                        *st.seen_share.lock().unwrap() = Some(body);
                        Json(serde_json::json!({
                            "jti": "jti-1",
                            "fileId": "file-1",
                            "capabilityToken": "cap-token",
                            "permission": "viewer",
                            "expiresAt": "2026-12-28T00:00:00Z"
                        }))
                    },
                ),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), state)
    }

    fn client(base: &str) -> DriveLinkClient {
        DriveLinkClient::new(
            DriveLinkConfig::new(base, "drive-token").unwrap(),
            "device-test",
        )
        .unwrap()
    }

    #[test]
    fn debug_never_leaks_token() {
        let c = client("http://127.0.0.1:1");
        let dbg = format!("{c:?}");
        assert!(!dbg.contains("drive-token"));
        assert!(dbg.contains("device-test"));
    }

    #[tokio::test]
    async fn instant_upload_returns_file_ref_without_parts() {
        let (base, state) = spawn(true, false, false).await;
        let c = client(&base);
        let file = c
            .upload_bytes(UploadFile::new("photo.jpg", "image/jpeg", b"hello"))
            .await
            .unwrap();
        assert_eq!(file.file_id, "file-instant");
        assert_eq!(state.seen_auth.lock().unwrap()[0], "Bearer drive-token");
        let sent = state.seen_upload.lock().unwrap().clone().unwrap();
        assert_eq!(sent["deviceId"], "device-test");
        assert_eq!(sent["sensitivity"], "l1");
        assert_eq!(sent["sizeBytes"], 5);
        assert_eq!(sent["contentHash"], sha256_hex(b"hello"));
    }

    #[tokio::test]
    async fn multipart_upload_puts_parts_with_headers_and_completes() {
        let (base, state) = spawn(false, true, false).await;
        let c = client(&base);
        let bytes = b"0123456789abc"; // 13 bytes, part_size 5 -> 3 个分片
        let file = c
            .upload_bytes(UploadFile::new("board.drn", "application/x-drn", bytes))
            .await
            .unwrap();
        assert_eq!(file.file_id, "file-1");
        // 每片字节切片正确、且都带上了预签名头。
        let bodies = state.uploaded_bodies.lock().unwrap().clone();
        let joined: Vec<u8> = bodies.iter().flatten().copied().collect();
        assert_eq!(joined, bytes.to_vec());
        assert_eq!(bodies[0], b"01234");
        assert_eq!(bodies[1], b"56789");
        assert_eq!(bodies[2], b"abc");
        let parts = state.completed_parts.lock().unwrap().clone().unwrap();
        assert_eq!(parts["parts"][0]["partNumber"], 1);
        assert_eq!(parts["parts"][0]["etag"], "\"etag-1\"");
        assert_eq!(parts["parts"][2]["etag"], "\"etag-3\"");
    }

    #[tokio::test]
    async fn share_is_issued_after_upload_and_payload_is_reference_only() {
        let (base, state) = spawn(false, false, false).await;
        let c = client(&base);
        let outcome = c
            .upload_and_share(
                UploadFile::new("board.drn", "application/x-drn", b"abcd"),
                Some(3600),
            )
            .await
            .unwrap();
        assert_eq!(outcome.file.file_id, "file-1");
        let share = outcome.share.unwrap();
        assert_eq!(share.jti, "jti-1");
        assert_eq!(share.capability_token, "cap-token");
        let sent = state.seen_share.lock().unwrap().clone().unwrap();
        assert_eq!(sent["fileId"], "file-1");
        assert_eq!(sent["permission"], "viewer");
        assert_eq!(sent["ttlSeconds"], 3600);
    }

    #[tokio::test]
    async fn l3_upload_is_rejected_and_upload_cancelled_on_complete_failure() {
        let (base, state) = spawn(false, false, true).await;
        let c = client(&base);
        let err = c
            .upload_bytes(UploadFile::new("a.jpg", "image/jpeg", b"abc").with_sensitivity("l3"))
            .await
            .unwrap_err();
        assert!(matches!(err, LinkError::Config(_)));
        // 服务端要求加密时（即使请求 l1 但返回 encryption）拒绝并 cancel。
        let err2 = c
            .upload_bytes(UploadFile::new("a.jpg", "image/jpeg", b"abc"))
            .await
            .unwrap_err();
        assert!(matches!(err2, LinkError::Protocol(_)));

        let (base2, state2) = spawn(false, false, false).await;
        state2.fail_complete.store(true, Ordering::SeqCst);
        let c2 = client(&base2);
        let err3 = c2
            .upload_bytes(UploadFile::new("a.jpg", "image/jpeg", b"abc"))
            .await
            .unwrap_err();
        assert_eq!(err3.code(), "E_DRIVE_CONTENT_HASH_MISMATCH");
        assert_eq!(*state2.cancelled.lock().unwrap(), vec!["up-1".to_string()]);
        let _ = state;
    }

    #[tokio::test]
    async fn server_error_payload_maps_to_stable_code() {
        let app = Router::new().route(
            "/api/drive/shares",
            post(|| async {
                (
                    StatusCode::FORBIDDEN,
                    Json(serde_json::json!({"code":"E_DRIVE_CAPABILITY_EXPIRED","message":"expired"})),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let c = client(&format!("http://{addr}"));
        let err = c.create_share("file-1", None, None).await.unwrap_err();
        assert_eq!(err.code(), "E_DRIVE_CAPABILITY_EXPIRED");
        assert!(matches!(err, LinkError::Server { status: 403, .. }));
    }

    #[test]
    fn upload_validation_rejects_paths_and_empty() {
        let c = client("http://127.0.0.1:1");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt
            .block_on(c.upload_bytes(UploadFile::new("../x.jpg", "image/png", b"a")))
            .is_err());
        assert!(rt
            .block_on(c.upload_bytes(UploadFile::new("x.jpg", "image/png", b"")))
            .is_err());
        assert!(rt
            .block_on(
                c.upload_bytes(UploadFile::new("x.jpg", "image/png", b"a").with_sensitivity("l9"))
            )
            .is_err());
    }

    #[derive(Default)]
    struct CapMockState {
        bytes: Vec<u8>,
        encrypted: bool,
        seen_capability: Mutex<Option<String>>,
        seen_bearer: Mutex<Option<String>>,
    }

    async fn spawn_capability_mock(encrypted: bool, bytes: Vec<u8>) -> (String, Arc<CapMockState>) {
        let state = Arc::new(CapMockState {
            bytes,
            encrypted,
            ..Default::default()
        });
        let app = Router::new()
            .route(
                "/api/drive/files/{id}/share-download",
                get(
                    |State(st): State<Arc<CapMockState>>,
                     headers: HeaderMap,
                     axum::extract::Query(q): axum::extract::Query<
                        std::collections::HashMap<String, String>,
                     >| async move {
                        *st.seen_bearer.lock().unwrap() = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_owned);
                        let cap = q.get("capability").cloned().unwrap_or_default();
                        *st.seen_capability.lock().unwrap() = Some(cap.clone());
                        if cap.is_empty() {
                            return (
                                StatusCode::UNAUTHORIZED,
                                Json(serde_json::json!({"code":"E_DRIVE_UNAUTHORIZED","message":"missing capability"})),
                            );
                        }
                        let host = headers
                            .get("host")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("127.0.0.1")
                            .to_string();
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "url": format!("http://{host}/s3/download/file-1"),
                                "expiresAt": "2026-12-28T00:00:00Z",
                                "file": {
                                    "fileId": "file-1",
                                    "objectKey": "d/school-1/ab/cd/board.drn",
                                    "contentHash": sha256_hex(&st.bytes),
                                    "sizeBytes": st.bytes.len() as u64,
                                    "mime": "application/x-drn"
                                },
                                "encryption": if st.encrypted { Some(serde_json::json!({"algorithm":"AES-256-GCM"})) } else { None }
                            })),
                        )
                    },
                ),
            )
            .route(
                "/s3/download/{id}",
                get(|State(st): State<Arc<CapMockState>>| async move {
                    st.bytes.clone()
                }),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), state)
    }

    #[tokio::test]
    async fn capability_only_download_verifies_hash_and_needs_no_bearer() {
        let snapshot = b"DRN\x00snapshot-bytes".to_vec();
        let expected = sha256_hex(&snapshot);
        let (base, state) = spawn_capability_mock(false, snapshot.clone()).await;
        let c = DriveLinkClient::capability_only(&base, "drn-receiver").unwrap();
        let got = c
            .download_with_capability("file-1", "cap+jti/1", Some(&expected))
            .await
            .unwrap();
        assert_eq!(got, snapshot);
        assert_eq!(
            state.seen_capability.lock().unwrap().as_deref(),
            Some("cap+jti/1")
        );
        assert!(
            state.seen_bearer.lock().unwrap().is_none(),
            "免登录下载不应带 Bearer"
        );
    }

    #[tokio::test]
    async fn capability_download_rejects_hash_mismatch_and_encrypted_files() {
        let snapshot = b"DRN\x00snapshot".to_vec();
        let (base, _) = spawn_capability_mock(false, snapshot.clone()).await;
        let c = DriveLinkClient::capability_only(&base, "drn").unwrap();
        let err = c
            .download_with_capability("file-1", "cap", Some(&"0".repeat(64)))
            .await
            .unwrap_err();
        assert!(matches!(err, LinkError::Protocol(_)));
        assert!(err.to_string().contains("docHash"));

        let (base2, _) = spawn_capability_mock(true, snapshot).await;
        let c2 = DriveLinkClient::capability_only(&base2, "drn").unwrap();
        let err2 = c2
            .download_with_capability("file-1", "cap", None)
            .await
            .unwrap_err();
        assert!(matches!(err2, LinkError::Protocol(_)));
        assert!(err2.to_string().contains("L3+"));
    }

    #[tokio::test]
    async fn capability_download_rejects_missing_capability() {
        let (base, _) = spawn_capability_mock(false, b"data".to_vec()).await;
        let c = DriveLinkClient::capability_only(&base, "drn").unwrap();
        let err = c
            .download_with_capability("file-1", "", None)
            .await
            .unwrap_err();
        assert!(matches!(err, LinkError::Config(_)));
    }

    async fn spawn_ref_mock(hash: String) -> String {
        let app = Router::new().route(
            "/api/drive/refs/{id}",
            get(
                |Path(id): Path<String>,
                 headers: HeaderMap,
                 axum::extract::Query(q): axum::extract::Query<
                    std::collections::HashMap<String, String>,
                 >| async move {
                    let cap = q.get("capability").map(String::as_str).unwrap_or_default();
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default();
                    if cap.is_empty() && auth != "Bearer drive-token" {
                        return (
                            StatusCode::UNAUTHORIZED,
                            Json(serde_json::json!({"code":"E_DRIVE_UNAUTHORIZED","message":"missing auth"})),
                        );
                    }
                    if cap == "revoked" {
                        return (
                            StatusCode::FORBIDDEN,
                            Json(serde_json::json!({"code":"E_DRIVE_CAPABILITY_EXPIRED","message":"revoked"})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "fileId": id,
                            "objectKey": format!("d/school-1/1234abcd/aa/{hash}"),
                            "contentHash": hash,
                            "sizeBytes": 8,
                            "mime": "image/jpeg",
                            "capabilityJti": if cap.is_empty() { None } else { Some("jti-1") }
                        })),
                    )
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn resolve_file_ref_verifies_bearer_capability_and_hash() {
        let hash = "a".repeat(64);
        let base = spawn_ref_mock(hash.clone()).await;
        let c = client(&base);
        let reference = c.resolve_file_ref("file-1", Some(&hash)).await.unwrap();
        assert!(reference.is_well_formed());
        assert!(reference.belongs_to_school("school-1"));
        assert_eq!(reference.capability_jti, None);

        let cap_client = DriveLinkClient::capability_only(&base, "receiver").unwrap();
        let by_cap = cap_client
            .resolve_file_ref_by_capability("file-1", "cap+jti/1", Some(&hash))
            .await
            .unwrap();
        assert_eq!(by_cap.capability_jti.as_deref(), Some("jti-1"));

        let mismatch = c
            .resolve_file_ref("file-1", Some(&"0".repeat(64)))
            .await
            .unwrap_err();
        assert!(matches!(mismatch, LinkError::Protocol(_)));

        let revoked = cap_client
            .resolve_file_ref_by_capability("file-1", "revoked", None)
            .await
            .unwrap_err();
        assert_eq!(revoked.code(), "E_DRIVE_CAPABILITY_EXPIRED");
    }
}
