//! AWS SigV4 签名。只实现网盘需要的预签名 GET/PUT 与签名 POST/DELETE/HEAD；
//! 不引入 aws-sdk，保持编译轻量并保留 S3 兼容实现的可替换性。

use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone, Debug)]
pub struct SignConfig {
    /// 服务端内部访问 Silo 的地址；可写 `host:port`（默认 https）或完整 URL。
    pub endpoint_host: String,
    /// 下发给客户端的预签名 URL 地址；未设置时与 endpoint_host 相同。
    pub public_host: Option<String>,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 解析 endpoint：返回 SigV4 Host 头与请求 origin。
/// `host:port` 视为 https，完整 `http(s)://host:port` 保留 scheme。
fn endpoint_parts(raw: &str) -> (String, String) {
    let raw = raw.trim_end_matches('/');
    if let Some(rest) = raw.strip_prefix("https://") {
        (rest.to_owned(), format!("https://{rest}"))
    } else if let Some(rest) = raw.strip_prefix("http://") {
        (rest.to_owned(), format!("http://{rest}"))
    } else {
        (raw.to_owned(), format!("https://{raw}"))
    }
}

/// 内部签名请求的 origin（允许 Docker 内 http）。
pub fn endpoint_origin(raw: &str) -> String {
    endpoint_parts(raw).1
}

fn presign_endpoint(config: &SignConfig) -> (String, String) {
    endpoint_parts(
        config
            .public_host
            .as_deref()
            .unwrap_or(&config.endpoint_host),
    )
}

fn hmac_bytes(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, date: &str, region: &str) -> Vec<u8> {
    let k_date = hmac_bytes(format!("AWS4{secret}").as_bytes(), date.as_bytes());
    let k_region = hmac_bytes(&k_date, region.as_bytes());
    let k_service = hmac_bytes(&k_region, b"s3");
    hmac_bytes(&k_service, b"aws4_request")
}

/// S3 Key 逐段编码，保留目录分隔符。
pub fn encode_key(key: &str) -> String {
    key.split('/')
        .map(urlencoding::encode)
        .collect::<Vec<_>>()
        .join("/")
}

pub fn canonical_uri(config: &SignConfig, key: &str) -> String {
    format!(
        "/{}/{}",
        urlencoding::encode(&config.bucket),
        encode_key(key)
    )
}

/// 按 S3 规则排序并编码查询参数。
pub fn encode_query(pairs: &[(&str, String)]) -> String {
    let mut encoded: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| {
            (
                urlencoding::encode(k).into_owned(),
                urlencoding::encode(v).into_owned(),
            )
        })
        .collect();
    encoded.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    encoded
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn canonical_headers(headers: &[(&str, &str)]) -> (String, String) {
    let mut sorted: Vec<(&str, &str)> = headers.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let canonical = sorted
        .iter()
        .map(|(k, v)| format!("{}:{}\n", k.to_ascii_lowercase(), v.trim()))
        .collect::<String>();
    let signed = sorted
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(";");
    (canonical, signed)
}

fn string_to_sign(amz_date: &str, date: &str, region: &str, canonical_request: &str) -> String {
    let scope = format!("{date}/{region}/s3/aws4_request");
    format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    )
}

fn signature(config: &SignConfig, date: &str, to_sign: &str) -> String {
    let key = signing_key(&config.secret_key, date, &config.region);
    hex::encode(hmac_bytes(&key, to_sign.as_bytes()))
}

/// 预签名 URL。额外 headers 必须随请求一并发送（如内容哈希元数据）。
pub fn presign(
    config: &SignConfig,
    method: &str,
    key: &str,
    extra_params: &[(&str, String)],
    extra_headers: &[(&str, &str)],
    ttl_secs: i64,
    now: DateTime<Utc>,
) -> (String, Vec<(String, String)>) {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = now.format("%Y%m%d").to_string();
    let mut params: Vec<(&str, String)> = vec![
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_owned()),
        (
            "X-Amz-Credential",
            format!(
                "{}/{}/{}/s3/aws4_request",
                config.access_key, date, config.region
            ),
        ),
        ("X-Amz-Date", amz_date.clone()),
        ("X-Amz-Expires", ttl_secs.to_string()),
    ];
    params.extend_from_slice(extra_params);

    let (public_host, public_origin) = presign_endpoint(config);
    let mut headers: Vec<(&str, &str)> = vec![("host", &public_host)];
    headers.extend_from_slice(extra_headers);
    let (canonical_headers_value, signed_headers) = canonical_headers(&headers);
    params.push(("X-Amz-SignedHeaders", signed_headers.clone()));

    let uri = canonical_uri(config, key);
    let canonical_request = format!(
        "{method}\n{uri}\n{}\n{canonical_headers_value}\n{signed_headers}\nUNSIGNED-PAYLOAD",
        encode_query(&params)
    );
    let to_sign = string_to_sign(&amz_date, &date, &config.region, &canonical_request);
    let sig = signature(config, &date, &to_sign);
    let query = format!("{}&X-Amz-Signature={sig}", encode_query(&params));
    (
        format!("{public_origin}{uri}?{query}"),
        headers
            .into_iter()
            .filter(|(k, _)| *k != "host")
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect(),
    )
}

/// 头部签名。返回 Authorization 值与 x-amz-date。
pub fn sign_headers(
    config: &SignConfig,
    method: &str,
    key: &str,
    params: &[(&str, String)],
    extra_headers: &[(&str, &str)],
    body: &[u8],
    now: DateTime<Utc>,
) -> (String, String) {
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(body);
    let (internal_host, _) = endpoint_parts(&config.endpoint_host);
    let mut headers: Vec<(&str, &str)> = vec![
        ("host", &internal_host),
        ("x-amz-content-sha256", &payload_hash),
        ("x-amz-date", &amz_date),
    ];
    headers.extend_from_slice(extra_headers);
    let (canonical_headers_value, signed_headers) = canonical_headers(&headers);
    let canonical_request = format!(
        "{method}\n{}\n{}\n{canonical_headers_value}\n{signed_headers}\n{payload_hash}",
        canonical_uri(config, key),
        encode_query(params)
    );
    let to_sign = string_to_sign(&amz_date, &date, &config.region, &canonical_request);
    let sig = signature(config, &date, &to_sign);
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{date}/{}/s3/aws4_request, SignedHeaders={signed_headers}, Signature={sig}",
        config.access_key, config.region
    );
    (authorization, amz_date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn config() -> SignConfig {
        SignConfig {
            endpoint_host: "silo.internal:9000".into(),
            public_host: None,
            bucket: "drafftink".into(),
            region: "us-east-1".into(),
            access_key: "AKIAEXAMPLE".into(),
            secret_key: "not-a-real-secret".into(),
        }
    }

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 6, 12, 0, 0).unwrap()
    }

    #[test]
    fn presign_is_deterministic_and_contains_required_scope() {
        let (url, headers) = presign(
            &config(),
            "PUT",
            "d/school-1/ab/abcdef",
            &[("partNumber", "1".into()), ("uploadId", "u-1".into())],
            &[("x-amz-meta-content-sha256", &"a".repeat(64))],
            600,
            now(),
        );
        assert!(url.starts_with("https://silo.internal:9000/drafftink/d/school-1/ab/abcdef?"));
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Expires=600"));
        assert!(url.contains("X-Amz-Date=20261206T120000Z"));
        assert!(
            url.contains("X-Amz-Credential=AKIAEXAMPLE%2F20261206%2Fus-east-1%2Fs3%2Faws4_request")
        );
        assert!(url.contains("X-Amz-Signature="));
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "x-amz-meta-content-sha256");
        let again = presign(
            &config(),
            "PUT",
            "d/school-1/ab/abcdef",
            &[("partNumber", "1".into()), ("uploadId", "u-1".into())],
            &[("x-amz-meta-content-sha256", &"a".repeat(64))],
            600,
            now(),
        );
        assert_eq!(url, again.0);
    }

    #[test]
    fn header_signature_covers_method_body_and_headers() {
        let (auth, date) = sign_headers(
            &config(),
            "POST",
            "d/s/a",
            &[("uploadId", "u-1".into())],
            &[("content-type", "application/xml")],
            b"<xml/>",
            now(),
        );
        assert_eq!(date, "20261206T120000Z");
        assert!(auth.contains("Credential=AKIAEXAMPLE/20261206/us-east-1/s3/aws4_request"));
        assert!(auth.contains("SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date"));
        let other = sign_headers(
            &config(),
            "DELETE",
            "d/s/a",
            &[("uploadId", "u-1".into())],
            &[("content-type", "application/xml")],
            b"<xml/>",
            now(),
        );
        assert_ne!(auth, other.0);
    }

    #[test]
    fn presign_uses_public_http_endpoint_without_changing_internal_host() {
        let mut config = config();
        config.endpoint_host = "http://silo:9000".into();
        config.public_host = Some("http://localhost:9000".into());
        let (url, _) = presign(&config, "GET", "d/s/a", &[], &[], 600, now());
        assert!(url.starts_with("http://localhost:9000/drafftink/d/s/a?"));
        assert_eq!(endpoint_origin(&config.endpoint_host), "http://silo:9000");
        let (auth, _) = sign_headers(&config, "GET", "d/s/a", &[], &[], b"", now());
        assert!(auth.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
    }
}
