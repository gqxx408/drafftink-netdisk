# drafftink-netdisk 开发约定

本项目是校本网盘服务端。背景、里程碑与 API 清单见 [README.md](README.md)，设计红线以 `drafftink-校本网盘设计文档.md` 为准。以下是改动代码时必须保持的不变量。

## 分层：ports → domain → core → storage-* → api

依赖只能沿 `netdisk-ports`（DTO、trait、稳定错误码，零 I/O）→ `netdisk-domain`（对象 Key、分片计划、权限/配额/名称规则，纯函数）→ `netdisk-core`（上传下载编排、取消、幂等、审计、事件）→ `netdisk-storage-*`（pg / redis / s3 / memory 适配器）→ `netdisk-api`（axum 路由与装配）单向流动。

- core 只通过 ports 的 trait 访问存储，不直接依赖 sqlx、redis、reqwest 或 axum；新增能力先加 trait，再做适配器。
- storage-memory 与生产适配器行为对齐，用于测试和 demo；不要让它拥有生产专属分支。
- api 只做鉴权、参数解析、错误码映射和装配，不承载业务规则。

## 字节与语义分离：S3 预签名直传

大文件字节不经过 axum。服务端只签发短时 S3 预签名 URL（上传/下载、分片），客户端直连 Silo；PUT 时把 SHA-256 写入 `x-amz-meta-content-sha256`，完成时用 HEAD 复核大小与哈希。Silo 只走 S3 HTTP API，不改源码、不随产品分发二进制；`ObjectStore` trait 保持可替换，绝不依赖 Silo 的对象锁或版本能力。

## 身份：RS256 密钥环必填

`netdisk-api` 不持有任何身份私钥材料：验签统一走共享 `drafftink-id-client`（从 `ID_BASE_URL` 的 JWKS 拉公钥），审计 `aud=drive` 与 issuer，验签失败返回 `E_DRIVE_UNAUTHORIZED`。卡券签发与撤销经身份服务 HTTP 接口代理，撤销真相源在 `drafftink-id`，分享撤销必须即时生效；`ID_SERVICE_TOKEN` 缺失时分享下载一律拒绝。

## 数据隔离：PG 强制 school_id + RLS

所有元数据表都带 `school_id`，每个仓储查询都必须强制按主体学校的 `school_id` 过滤，禁止由客户端参数决定数据域；core 层同时执行 `assert_school_scope`。数据库侧须启用 PostgreSQL RLS（`tenant_isolation`，按会话 `app.school_id` 隔离）作为第二道防线，不能因为 Repo 已过滤就省略 RLS。跨校访问按“资源不存在”处理，不泄露存在性。

## Redis 可选降级

`NETDISK_REDIS_URL` 未配置时，幂等直接使用 PG 持久层；配置后 Redis 仅作为 SET NX EX 快路径与双维度（主体 + IP）限流计数器，连接失败自动回退 PG / 默认放行，不影响主流程。严格环境可设 `NETDISK_RATE_FAIL_CLOSED=1`（须同时配置 Redis）。限流 key 只能使用 token 的哈希摘要，禁止明文写入 Redis。

## 错误码稳定

调用方按 `code` 分支：统一使用 `E_DRIVE_*`（如 `E_DRIVE_UNAUTHORIZED`、`E_DRIVE_SCOPE_DENIED`、`E_DRIVE_QUOTA_EXCEEDED`、`E_DRIVE_CONTENT_HASH_MISMATCH`、`E_DRIVE_RATE_LIMITED`、`E_DRIVE_STORAGE`）。新增错误码先在 `netdisk-ports` 注册并保持唯一；消息不得包含密钥、连接串、Silo 凭据或 token 明文。

## 验证（全部 release）

```bash
cargo clippy --release --all-targets -- -D warnings
cargo test --release
cargo build --release
```

测试使用 memory adapter，不要求外部 PostgreSQL；真实 Redis 的集成用例按需单独运行。提交前保持 `cargo fmt --all` 已执行。CI 见 `.github/workflows/ci.yml`。
