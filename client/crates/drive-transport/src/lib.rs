//! HTTP 传输适配器：服务端 API + 预签名直传。
//! token 从 TokenProvider 注入，前端不接触；错误只返回稳定码与通用消息。

use std::{path::Path, sync::Arc};

use async_trait::async_trait;
use drafftink_contracts::FileRef;
use drive_ports::{
    CreateUploadRequest, DownloadLink, DriveError, DriveResult, EventPage, FileVersion, HeaderPair,
    NodeMutation, NodeView, PartEtag, PresignedPart, PurgeStats, QuotaView, ShareView,
    TokenProvider, Transport, UploadIntent,
};
use reqwest::{header::AUTHORIZATION, Client, Method, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use url::Url;

pub struct HttpTransport {
    client: Client,
    base: Url,
    tokens: Arc<dyn TokenProvider>,
}

impl HttpTransport {
    pub fn new(base_url: &str, tokens: Arc<dyn TokenProvider>) -> DriveResult<Self> {
        let base = Url::parse(base_url).map_err(|_| DriveError::invalid("服务地址非法"))?;
        let client = Client::builder()
            .build()
            .map_err(|_| DriveError::network("HTTP 客户端初始化失败"))?;
        Ok(Self {
            client,
            base,
            tokens,
        })
    }

    fn endpoint(&self, path: &str) -> DriveResult<Url> {
        self.base
            .join(path.trim_start_matches('/'))
            .map_err(|_| DriveError::invalid("接口路径非法"))
    }

    fn bearer(&self) -> DriveResult<String> {
        let token = self
            .tokens
            .token()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| DriveError::new("E_DRIVE_UNAUTHORIZED", "尚未登录"))?;
        Ok(format!("Bearer {token}"))
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<Value>,
        reviewer: Option<&str>,
    ) -> DriveResult<T> {
        let mut request = self
            .client
            .request(method, url)
            .header(AUTHORIZATION, self.bearer()?);
        if let Some(reviewer) = reviewer {
            if !reviewer.is_empty() {
                request = request.header("X-Drafftink-Reviewer", format!("Bearer {reviewer}"));
            }
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|_| DriveError::network("网络请求失败"))?;
        parse_response(response).await
    }
}

async fn parse_response<T: DeserializeOwned>(response: Response) -> DriveResult<T> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|_| DriveError::network("读取响应失败"))?;
    if !status.is_success() {
        return Err(parse_error(status, &text));
    }
    serde_json::from_str(&text)
        .map_err(|_| DriveError::new("E_DRIVE_INTERNAL", "服务端响应格式非法"))
}

pub(crate) fn parse_error(status: StatusCode, text: &str) -> DriveError {
    if let Ok(payload) = serde_json::from_str::<Value>(text) {
        if let (Some(code), Some(message)) = (
            payload.get("code").and_then(Value::as_str),
            payload.get("message").and_then(Value::as_str),
        ) {
            return DriveError::from_payload(code, message);
        }
    }
    let code = match status {
        StatusCode::UNAUTHORIZED => "E_DRIVE_UNAUTHORIZED",
        StatusCode::FORBIDDEN => "E_DRIVE_FORBIDDEN",
        StatusCode::NOT_FOUND => "E_DRIVE_NOT_FOUND",
        StatusCode::TOO_MANY_REQUESTS => "E_DRIVE_RATE_LIMITED",
        StatusCode::SERVICE_UNAVAILABLE => "E_DRIVE_STORAGE",
        _ => "E_DRIVE_NETWORK",
    };
    DriveError::new(code, format!("请求失败（HTTP {}）", status.as_u16()))
}

fn apply_headers(
    builder: reqwest::RequestBuilder,
    headers: &[HeaderPair],
) -> DriveResult<reqwest::RequestBuilder> {
    let mut builder = builder;
    for pair in headers {
        let name = reqwest::header::HeaderName::from_bytes(pair.name.as_bytes())
            .map_err(|_| DriveError::invalid("预签名头非法"))?;
        let value = reqwest::header::HeaderValue::from_str(&pair.value)
            .map_err(|_| DriveError::invalid("预签名头取值非法"))?;
        builder = builder.header(name, value);
    }
    Ok(builder)
}

fn node_mutation_body(node_id: &str, mutation: &NodeMutation) -> Value {
    match mutation {
        NodeMutation::Rename { name } => json!({
            "nodeId": node_id, "action": "rename", "name": name, "parentId": null
        }),
        NodeMutation::Move { parent_id } => json!({
            "nodeId": node_id, "action": "move", "name": null, "parentId": parent_id
        }),
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn create_upload(&self, req: &CreateUploadRequest) -> DriveResult<UploadIntent> {
        self.json(
            Method::POST,
            self.endpoint("api/drive/uploads")?,
            Some(serde_json::to_value(req).map_err(|_| DriveError::invalid("请求序列化失败"))?),
            None,
        )
        .await
    }

    async fn presign_parts(&self, upload_id: &str) -> DriveResult<Vec<PresignedPart>> {
        self.json(
            Method::GET,
            self.endpoint(&format!("api/drive/uploads/{upload_id}/parts"))?,
            None,
            None,
        )
        .await
    }

    async fn complete_upload(&self, upload_id: &str, parts: &[PartEtag]) -> DriveResult<FileRef> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/uploads/{upload_id}/complete"))?,
            Some(json!({ "parts": parts })),
            None,
        )
        .await
    }

    async fn cancel_upload(&self, upload_id: &str) -> DriveResult<()> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/uploads/{upload_id}/cancel"))?,
            None,
            None,
        )
        .await
    }

    async fn download_url(
        &self,
        file_id: &str,
        version: Option<i64>,
        reviewer_token: Option<&str>,
    ) -> DriveResult<DownloadLink> {
        let mut url = self.endpoint(&format!("api/drive/files/{file_id}/download-url"))?;
        if let Some(version) = version {
            url.query_pairs_mut()
                .append_pair("version", &version.to_string());
        }
        self.json(Method::GET, url, None, reviewer_token).await
    }

    async fn list_nodes(
        &self,
        parent_id: Option<&str>,
        include_deleted: bool,
    ) -> DriveResult<Vec<NodeView>> {
        let mut url = self.endpoint("api/drive/nodes")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(parent) = parent_id {
                pairs.append_pair("parentId", parent);
            }
            if include_deleted {
                pairs.append_pair("includeDeleted", "true");
            }
        }
        self.json(Method::GET, url, None, None).await
    }

    async fn search_nodes(&self, query: &str, limit: i64) -> DriveResult<Vec<NodeView>> {
        let mut url = self.endpoint("api/drive/search")?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("q", query);
            pairs.append_pair("limit", &limit.to_string());
        }
        self.json(Method::GET, url, None, None).await
    }

    async fn mutate_node(&self, node_id: &str, mutation: &NodeMutation) -> DriveResult<NodeView> {
        self.json(
            Method::POST,
            self.endpoint("api/drive/nodes")?,
            Some(node_mutation_body(node_id, mutation)),
            None,
        )
        .await
    }

    async fn delete_node(&self, node_id: &str) -> DriveResult<()> {
        self.json(
            Method::DELETE,
            self.endpoint(&format!("api/drive/nodes/{node_id}"))?,
            None,
            None,
        )
        .await
    }

    async fn restore_node(&self, node_id: &str) -> DriveResult<()> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/nodes/{node_id}/restore"))?,
            None,
            None,
        )
        .await
    }

    async fn purge_node(&self, node_id: &str) -> DriveResult<PurgeStats> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/nodes/{node_id}/purge"))?,
            None,
            None,
        )
        .await
    }

    async fn create_share(
        &self,
        file_id: &str,
        permission: &str,
        ttl_secs: Option<i64>,
    ) -> DriveResult<ShareView> {
        self.json(
            Method::POST,
            self.endpoint("api/drive/shares")?,
            Some(json!({
                "fileId": file_id, "permission": permission, "ttlSeconds": ttl_secs
            })),
            None,
        )
        .await
    }

    async fn revoke_share(&self, jti: &str) -> DriveResult<()> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/shares/{jti}/revoke"))?,
            None,
            None,
        )
        .await
    }

    async fn list_versions(&self, file_id: &str) -> DriveResult<Vec<FileVersion>> {
        self.json(
            Method::GET,
            self.endpoint(&format!("api/drive/files/{file_id}/versions"))?,
            None,
            None,
        )
        .await
    }

    async fn events(&self, since: Option<&str>, limit: i64) -> DriveResult<EventPage> {
        let mut url = self.endpoint("api/drive/events")?;
        {
            let mut pairs = url.query_pairs_mut();
            if let Some(since) = since {
                pairs.append_pair("since", since);
            }
            pairs.append_pair("limit", &limit.to_string());
        }
        self.json(Method::GET, url, None, None).await
    }

    async fn quota(&self) -> DriveResult<QuotaView> {
        self.json(Method::GET, self.endpoint("api/drive/quota")?, None, None)
            .await
    }

    async fn activate_version(&self, file_id: &str, version: i64) -> DriveResult<FileRef> {
        self.json(
            Method::POST,
            self.endpoint(&format!("api/drive/files/{file_id}/versions"))?,
            Some(json!({ "version": version })),
            None,
        )
        .await
    }

    async fn fetch_bytes(&self, url: &str, headers: &[HeaderPair]) -> DriveResult<Vec<u8>> {
        let builder = apply_headers(self.client.get(url), headers)?;
        let response = builder
            .send()
            .await
            .map_err(|_| DriveError::network("下载请求失败"))?;
        if !response.status().is_success() {
            return Err(DriveError::network("下载失败"));
        }
        response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|_| DriveError::network("读取下载内容失败"))
    }

    async fn download_to(
        &self,
        url: &str,
        headers: &[HeaderPair],
        target: &Path,
    ) -> DriveResult<u64> {
        use tokio::io::AsyncWriteExt;
        let builder = apply_headers(self.client.get(url), headers)?;
        let mut response = builder
            .send()
            .await
            .map_err(|_| DriveError::network("下载请求失败"))?;
        if !response.status().is_success() {
            return Err(DriveError::network("下载失败"));
        }
        let mut file = tokio::fs::File::create(target)
            .await
            .map_err(|_| DriveError::storage("创建下载文件失败"))?;
        let mut total = 0u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| DriveError::network("读取下载分块失败"))?
        {
            file.write_all(&chunk)
                .await
                .map_err(|_| DriveError::storage("写入下载文件失败"))?;
            total += chunk.len() as u64;
        }
        file.flush()
            .await
            .map_err(|_| DriveError::storage("刷新下载文件失败"))?;
        Ok(total)
    }

    async fn put_bytes(
        &self,
        url: &str,
        headers: &[HeaderPair],
        bytes: Vec<u8>,
    ) -> DriveResult<String> {
        let builder = apply_headers(self.client.put(url), headers)?;
        let response = builder
            .body(bytes)
            .send()
            .await
            .map_err(|_| DriveError::network("分片上传失败"))?;
        if !response.status().is_success() {
            return Err(DriveError::network("分片上传被拒绝"));
        }
        response
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| DriveError::new("E_DRIVE_CONTENT_HASH_MISMATCH", "服务端未返回 ETag"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_payload_wins_over_status_mapping() {
        let err = parse_error(
            StatusCode::FORBIDDEN,
            r#"{"code":"E_DRIVE_CAPABILITY_EXPIRED","message":"expired"}"#,
        );
        assert_eq!(err.code, "E_DRIVE_CAPABILITY_EXPIRED");
        assert_eq!(err.message, "expired");
        let fallback = parse_error(StatusCode::TOO_MANY_REQUESTS, "not json");
        assert_eq!(fallback.code, "E_DRIVE_RATE_LIMITED");
    }

    #[test]
    fn node_mutation_is_flat_payload() {
        let rename = node_mutation_body(
            "n1",
            &NodeMutation::Rename {
                name: "b.pdf".into(),
            },
        );
        assert_eq!(rename["action"], "rename");
        assert_eq!(rename["name"], "b.pdf");
        let move_op = node_mutation_body("n1", &NodeMutation::Move { parent_id: None });
        assert_eq!(move_op["action"], "move");
        assert!(move_op["parentId"].is_null());
    }

    struct FixedToken;

    impl TokenProvider for FixedToken {
        fn token(&self) -> Option<String> {
            Some("test-token".to_owned())
        }
    }

    #[tokio::test]
    async fn injects_bearer_token_and_returns_nodes() {
        use axum::{
            http::{HeaderMap, StatusCode},
            response::IntoResponse,
            routing::get,
            Json, Router,
        };

        let app = Router::new().route(
            "/api/drive/nodes",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default();
                if auth == "Bearer test-token" {
                    Json(Vec::<NodeView>::new()).into_response()
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"code":"E_DRIVE_UNAUTHORIZED","message":"no"})),
                    )
                        .into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let transport =
            HttpTransport::new(&format!("http://{addr}"), Arc::new(FixedToken)).unwrap();
        assert!(transport.list_nodes(None, false).await.unwrap().is_empty());
    }
}
