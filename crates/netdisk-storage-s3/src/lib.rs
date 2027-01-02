//! Silo（S3 兼容）适配器。字节永不经过 axum：服务端只签发短时 URL 与管理 multipart。
//! 不修改 Silo 源码、不作为 Go 依赖嵌入；只走标准 S3 HTTP API。

mod sign;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use netdisk_ports::{
    error::{NetError, NetResult},
    HeaderPair, ObjectHead, ObjectStore, PartEtag, PresignedPart,
};
use reqwest::{header, Client, Method, Response};

pub use sign::SignConfig;
use sign::{encode_query, presign, sign_headers};

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct S3ObjectStore {
    config: SignConfig,
    client: Client,
    clock: Clock,
}

impl S3ObjectStore {
    pub fn new(config: SignConfig) -> NetResult<Self> {
        let client = Client::builder().build().map_err(|_| NetError::Storage)?;
        Ok(Self {
            config,
            client,
            clock: Arc::new(Utc::now),
        })
    }

    /// 测试注入固定时钟；生产使用 Utc::now。
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    async fn signed_request(
        &self,
        method: Method,
        key: &str,
        params: &[(&str, String)],
        extra_headers: &[(&str, &str)],
        body: &[u8],
    ) -> NetResult<Response> {
        let now = (self.clock)();
        let (authorization, amz_date) = sign_headers(
            &self.config,
            method.as_str(),
            key,
            params,
            extra_headers,
            body,
            now,
        );
        let payload_hash = sign::sha256_hex(body);
        let uri = sign::canonical_uri(&self.config, key);
        let url = format!(
            "{}{uri}?{}",
            sign::endpoint_origin(&self.config.endpoint_host),
            encode_query(params)
        );
        let mut request = self
            .client
            .request(method.clone(), &url)
            .header(header::AUTHORIZATION, authorization)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", payload_hash);
        for (name, value) in extra_headers {
            request = request.header(*name, *value);
        }
        if !body.is_empty() {
            request = request.body(body.to_vec());
        }
        let response = request.send().await.map_err(|_| NetError::Storage)?;
        if !response.status().is_success() {
            // 错误正文不回传给客户端，避免泄露内部实现或凭据线索；仅在 debug 日志中排障可见。
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            tracing::debug!(%status, method = %method, key = %key, %body, "Silo 请求失败");
            return Err(if status == reqwest::StatusCode::NOT_FOUND {
                NetError::NotFound
            } else {
                NetError::Storage
            });
        }
        Ok(response)
    }
}

#[async_trait]
impl ObjectStore for S3ObjectStore {
    async fn initiate_upload(
        &self,
        object_key: &str,
        content_hash: &str,
        _size_bytes: u64,
    ) -> NetResult<String> {
        let response = self
            .signed_request(
                Method::POST,
                object_key,
                &[("uploads", String::new())],
                &[("x-amz-meta-content-sha256", content_hash)],
                &[],
            )
            .await?;
        let body = response.text().await.map_err(|_| NetError::Storage)?;
        extract_xml_tag(&body, "UploadId")
            .map(str::to_owned)
            .ok_or(NetError::Storage)
    }

    async fn presign_upload_part(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        part_number: u32,
        content_hash: &str,
        ttl_secs: i64,
    ) -> NetResult<PresignedPart> {
        let (url, headers) = presign(
            &self.config,
            "PUT",
            object_key,
            &[
                ("partNumber", part_number.to_string()),
                ("uploadId", s3_upload_id.to_owned()),
            ],
            &[("x-amz-meta-content-sha256", content_hash)],
            ttl_secs,
            (self.clock)(),
        );
        Ok(PresignedPart {
            part_number,
            url,
            headers: headers
                .into_iter()
                .map(|(name, value)| HeaderPair { name, value })
                .collect(),
        })
    }

    async fn presign_download(
        &self,
        object_key: &str,
        ttl_secs: i64,
    ) -> NetResult<(String, DateTime<Utc>)> {
        let now = (self.clock)();
        let (url, _) = presign(&self.config, "GET", object_key, &[], &[], ttl_secs, now);
        Ok((url, now + Duration::seconds(ttl_secs)))
    }

    async fn complete_multipart(
        &self,
        object_key: &str,
        s3_upload_id: &str,
        parts: &[PartEtag],
    ) -> NetResult<Option<String>> {
        let mut body = String::from(
            "<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
        );
        for part in parts {
            body.push_str(&format!(
                "<Part><ETag>{}</ETag><PartNumber>{}</PartNumber></Part>",
                xml_escape(&part.etag),
                part.part_number
            ));
        }
        body.push_str("</CompleteMultipartUpload>");
        let response = self
            .signed_request(
                Method::POST,
                object_key,
                &[("uploadId", s3_upload_id.to_owned())],
                &[("content-type", "application/xml")],
                body.as_bytes(),
            )
            .await?;
        let version = response
            .headers()
            .get("x-amz-version-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let text = response.text().await.map_err(|_| NetError::Storage)?;
        // S3 兼容实现可能在 200 响应体里返回 <Error>，不能只看 HTTP 状态码。
        if text.contains("<Error>") {
            tracing::debug!(body = %text, "Silo CompleteMultipartUpload 返回错误");
            return Err(NetError::Storage);
        }
        tracing::debug!(key = %object_key, body = %text, "Silo CompleteMultipartUpload 完成");
        if version.is_some() {
            return Ok(version);
        }
        Ok(extract_xml_tag(&text, "ETag").map(|s| strip_quotes(s).to_owned()))
    }

    async fn abort_upload(&self, object_key: &str, s3_upload_id: &str) -> NetResult<()> {
        self.signed_request(
            Method::DELETE,
            object_key,
            &[("uploadId", s3_upload_id.to_owned())],
            &[],
            &[],
        )
        .await?;
        Ok(())
    }

    async fn delete_object(&self, object_key: &str) -> NetResult<()> {
        // S3 DELETE 对不存在的 Key 也返回 2xx，重试安全。
        self.signed_request(Method::DELETE, object_key, &[], &[], &[])
            .await?;
        Ok(())
    }

    async fn head_object(&self, object_key: &str) -> NetResult<ObjectHead> {
        let response = self
            .signed_request(Method::HEAD, object_key, &[], &[], &[])
            .await?;
        let size_bytes = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or_else(|| {
                tracing::debug!(key = %object_key, headers = ?response.headers(), "Silo HEAD 缺少 Content-Length");
                NetError::Storage
            })?;
        tracing::debug!(key = %object_key, size_bytes, hash = ?response.headers().get("x-amz-meta-content-sha256"), "Silo HEAD 成功");
        Ok(ObjectHead {
            size_bytes,
            content_hash: response
                .headers()
                .get("x-amz-meta-content-sha256")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            version_id: response
                .headers()
                .get("x-amz-version-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
        })
    }
}

fn strip_quotes(value: &str) -> &str {
    value.trim_matches('"')
}

fn extract_xml_tag<'a>(body: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&close)? + start;
    Some(&body[start..end])
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_helpers_are_safe() {
        assert_eq!(
            extract_xml_tag("<a><UploadId>u-1</UploadId></a>", "UploadId"),
            Some("u-1")
        );
        assert_eq!(extract_xml_tag("<a/>", "UploadId"), None);
        assert_eq!(strip_quotes("\"etag-1\""), "etag-1");
        assert_eq!(xml_escape("<&>\""), "&lt;&amp;&gt;&quot;");
    }
}
