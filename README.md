# drafftink-netdisk（校本网盘服务端 + 桌面客户端）

按 `drafftink-校本网盘设计文档.md` 落地的服务端与 Tauri 桌面客户端。遵循既有红线：

- 大文件不经过 axum：服务端只做鉴权、元数据、审计与短时预签名 URL；
- 字节与语义分离：Silo 只存对象字节，PostgreSQL 存文件树与权限；
- 跨产品 DTO 与事件复用 `../drafftink-contracts`，身份复用 `../drafftink-id`；
- 稳定错误码 `E_DRIVE_*`，错误消息不含密钥、连接串或 Silo 凭据；
- 默认拒绝：`school_id` 在所有仓储查询中强制过滤，动作能力按角色显式放行。

## 里程碑状态

| 里程碑 | 状态 | 说明 |
|---|---|---|
| M0 contracts + id | 已完成（前置工作区） | `FileRef`/`file.*` 事件、`AccessClaims` 校验 helper、`drafftink-id` 验签与卡券撤销表 |
| M1 单文件直传 + PG 元数据 | 已完成 | 上传意图/秒传、分片预签名、完成/取消、下载 URL、文件树、审计与事件、分享卡券 |
| M2 分片断点续传 / 版本 / 回收站 | 已完成 | Redis 幂等快路径 + PG 持久层回退；应用级版本链（列表/激活/按版本下载）；客户端 SQLite 持久化 upload_id/ETag，支持重连续传 |
| M3 权限 / 配额 / 审计 | **已完成**：Redis 双维度限流；L3+ AES-256-GCM 封装加密、独立密钥环与轮换、禁止分享、双人复核下载与审计；RBAC+ABAC、配额预检、真实占用查询与在途预留已具备。搜索索引本产品未建立，事件正文只含 ID/哈希 |
| M4 五产品互联 | 进行中：contracts 的 `FileRef` / `WhiteboardCardPayload` 与 `drafftink-drive-link` 已就绪；camera（展台拍照）、drn（`.drn` 快照 + IM 白板快照卡）、行政（`photoFileRef`/`leaveFileRef`/`importFileRef`）已接入；网盘侧提供 `GET /api/drive/refs/{id}` 跨产品引用解析；错题本与组卷链路待接 |
| M5 部署 / 监控 / 压测 | 部分完成：Silo pin release、生产默认安全基线（TLS 反代 / 强凭据 / Redis 密码）已落地；备份恢复演练、指标告警与压测待实现 |

桌面客户端已完成：`client/` 是独立 Cargo workspace，包含 `drive-ports` / `drive-domain` / `drive-core` / `drive-storage-sqlite` / `drive-transport` / `src-tauri`（bridge）与 Vue 3 + Pinia 前端。M4/M5 仍待实现。

## crate 结构

| crate | 职责 | I/O |
|---|---|---|
| `netdisk-ports` | DTO、trait 与稳定错误码，零 FFI | 无 |
| `netdisk-domain` | 对象 Key、分片计划、权限/配额/名称规则 | 无（纯函数） |
| `netdisk-core` | 上传下载编排、取消语义、幂等、审计与事件 | 通过 ports trait 注入 |
| `netdisk-storage-pg` | PostgreSQL 元数据仓储（运行时查询，含 DDL） | sqlx |
| `netdisk-storage-redis` | 幂等快路径（SET NX EX）与分层回退；双维度固定窗口限流（Lua 原子 INCR+EXPIRE） | redis |
| `netdisk-crypto` | L3+ 独立 KEK 环（可轮换）、AES-256-GCM DEK 封装/解封，AAD 绑定租户/主体/哈希 | aes-gcm |
| `netdisk-storage-s3` | S3 SigV4 预签名、multipart 完成/取消、HEAD | reqwest |
| `netdisk-storage-memory` | 与生产适配器同行为的内存实现，仅测试/演示 | 内存 |
| `netdisk-api` | axum 路由、Bearer 验签、错误码映射、可执行文件 | 装配层 |
| `drafftink-drive-link` | 跨产品轻量客户端：上传字节（意图/秒传/预签名分片/complete → `FileRef`）、创建分享卡券、凭 Bearer 或 capability 解析 `FileRef`；供 camera / drn 等产品复用（`DRIVE_BASE_URL` + `DRIVE_TOKEN`） | reqwest |

## 运行

```bash
export DATABASE_URL='postgres://...@127.0.0.1:5432/netdisk'
export ID_BASE_URL='http://127.0.0.1:8081'                 # drafftink-id 服务地址
export ID_SERVICE_TOKEN='<服务账号 access token，用于查询卡券撤销状态>'
export NETDISK_KEY_DIR='<L3+ 独立 AES KEK 目录>'
export SILO_ENDPOINT_HOST='127.0.0.1:9000'
export SILO_BUCKET='drafftink'
export SILO_ACCESS_KEY='<服务端密钥管理注入>'
export SILO_SECRET_KEY='<服务端密钥管理注入>'
export NETDISK_MIGRATE=1                                   # 首次启动建表
export NETDISK_BIND='127.0.0.1:8080'
# 可选：配置后 Redis 作为幂等快路径；连不上自动退化为只用 PG
# 非本机 Redis 必须带密码（redis://:<password>@host:6379/0）或使用 rediss://
export NETDISK_REDIS_URL='redis://:<REDIS_PASSWORD>@127.0.0.1:6379/0'
export NETDISK_IDEM_TTL_SECS=604800
# 限流默认开启（配置 Redis 后）；阈值按动作分档，例：上传 30/分钟/主体、60/分钟/IP
export NETDISK_RATE_WINDOW_SECS=60
export NETDISK_RATE_UPLOAD_SUBJECT=30
export NETDISK_RATE_UPLOAD_IP=60
export NETDISK_RATE_FAIL_CLOSED=0        # Redis 故障时默认放行；严格环境设 1（且必须配置 Redis）
export NETDISK_TRASH_RETENTION_DAYS=30   # 回收站保留天数；超期节点由服务端每小时定时彻底清理
cargo run --release -p netdisk-api
```

`NETDISK_AUDIENCE` 默认 `drive`，必须与身份服务签发的 `aud` 一致。身份验签走共享 `drafftink-id-client`：只从 `ID_BASE_URL` 拉取 JWKS 公钥验签，卡券签发与撤销全部经身份服务 HTTP 接口完成——本服务不持有任何身份私钥材料，也不留本地卡券台账，分享撤销以身份服务为真相源、即时生效。`ID_SERVICE_TOKEN` 未配置时，所有分享下载一律拒绝（无法确认撤销状态即视为已撤销）。

## Docker Compose

```bash
cp .env.example .env
# 必须替换所有 CHANGE_ME 占位值，尤其是 REDIS_PASSWORD / POSTGRES_PASSWORD / SILO_ROOT_USER / SILO_ROOT_PASSWORD
# 生成强随机密码：openssl rand -hex 24（仅 [A-Za-z0-9]，可直接拼进 redis:// URL）
docker compose --env-file .env run --rm silo-init   # 确认外部 Silo bucket 存在
docker compose --env-file .env up -d --build
docker compose --env-file .env logs -f netdisk-api
```

Compose 不再带任何可上线的默认密码：PG/Silo/Redis 凭据缺失或仍是 `CHANGE_ME` 占位时启动即报错，服务端 `Config::validate` 也会拒绝占位凭据、公网明文预签名端点与无密码的远程 Redis。Redis 强制 `requirepass`，`NETDISK_REDIS_URL` 自动带密码；`NETDISK_RATE_FAIL_CLOSED` 默认 `1`（Redis 故障拒绝请求），`netdisk-api` 只绑定 `127.0.0.1:8080`，对外发布统一走 TLS 反代。

PG 与 Silo 默认使用 Podman 上已部署的实例：Compose 容器通过 `host.docker.internal` 访问宿主机端口（`POSTGRES_HOST` / `SILO_HOST`），直接运行二进制时改为 `localhost`。Compose 默认只启动 `netdisk-api`、Redis 和一次性的 `silo-init`；旧的 Compose 内置 PG/Silo 保留在 `local` profile 中，需要时用 `docker compose --profile local --env-file .env up -d` 启动。

镜像最终只打包 release 二进制与 CA 证书，以非 root 用户运行。`.env` 含密钥且已被 `.gitignore` 排除，绝不入库。

**Rust 从哪里来？** Dockerfile 分两种构建模式，由 `.env` 的 `NETDISK_BUILD_TARGET` 决定：

| 模式 | Rust 来源 | 命令 |
|---|---|---|
| `runtime`（默认推荐用于 CI） | Docker 拉取 `RUST_IMAGE` 基础镜像（默认 `rust:1-bookworm`），镜像自带 `rustc` / `cargo` / `cc`，Dockerfile 不 apt 安装 Rust | `NETDISK_BUILD_TARGET=runtime docker compose up -d --build` |
| `runtime-host`（本机快捷模式） | 不在镜像里获取 Rust；宿主机先 release 编译，Docker 只 `COPY target/release/netdisk-api` | `cargo build --release -p netdisk-api && docker compose up -d --build` |

Windows 主机注意：`runtime-host` 必须是 Linux ELF 二进制。请在 WSL 里执行 `cargo build --release -p netdisk-api`，不要把 `target/release/netdisk-api.exe` 打包进 Debian 镜像；或者直接用 `runtime` 模式让 Rust 基础镜像在容器里编译。

### Podman 镜像

本机已有 Rust 1.100.1 镜像时，先显式打 tag，再用 `--pull=never` 避免联网拉取：

```bash
podman tag docker.io/library/rust:1-bookworm localhost/rust:1.100.1
MSYS_NO_PATHCONV=1 podman build \
  --progress=plain --pull=never --target runtime \
  --build-context contracts=../drafftink-contracts \
  --build-context id=../drafftink-id \
  --build-arg RUST_IMAGE=localhost/rust:1.100.1 \
  --build-arg DEBIAN_IMAGE=docker.io/library/debian:bookworm-slim \
  -t localhost/drafftink-netdisk:latest .
```

`--build-context` 提供两个父目录 path 依赖；Dockerfile 会把它们放到 `/src` 的父目录，匹配 `Cargo.toml` 中的 `../drafftink-contracts` 与 `../drafftink-id`。

运行镜像时不再挂载任何身份密钥目录——验签只需 `ID_BASE_URL` 可达的身份服务。服务账号令牌从密钥管理系统注入：

```bash
# 示例：export ID_URL="http://127.0.0.1:8081"  ID_SVC="<服务账号 token>"

MSYS_NO_PATHCONV=1 podman run -d --name netdisk-api \\
  --network host --env-file .env \\
  -e NETDISK_BIND=0.0.0.0:8080 -e NETDISK_MIGRATE=1 \\
  -e ID_BASE_URL="${ID_URL}" -e ID_SERVICE_TOKEN="${ID_SVC}" \\
  -e NETDISK_KEY_DIR=/data/drive-keys \\
  localhost/drafftink-netdisk:latest
```

不要照抄尖括号占位符：`<id-keys-dir>` 在 Bash 里会被解释成输入重定向。Git Bash 下给 Podman 传 Linux 风格路径时加 `MSYS_NO_PATHCONV=1`，否则 `/data/...` 会被转换成 Windows 路径。`.containerignore` 已排除 `.env`、密钥与本地数据库，镜像不包含任何凭据。

构建上下文是服务器目录；两个仓库外路径依赖通过 Compose 的 `additional_contexts` 注入（`../drafftink-contracts`、`../drafftink-id`），避免把父目录整个 800 MB 传进 Docker。基础镜像可用 `.env` 里的 `RUST_IMAGE` / `DEBIAN_IMAGE` 覆盖，便于使用本地镜像源；`.dockerignore` 只放行宿主机已编译的 `netdisk-api`。

`SILO_ENDPOINT_HOST` 是服务端在 Docker 网络内访问 Silo 的地址（默认 `http://host.docker.internal:9000`），`SILO_PUBLIC_ENDPOINT_HOST` 是下发给客户端的预签名 URL 主机（默认 `http://localhost:9000`）。两者分离的签名实现见 `netdisk-storage-s3`。本地 http 只用于开发；生产按下一节启用 TLS 反代，并将公网预签名端点切换为 https。Silo 镜像已 pin 固定 release（`RELEASE.2026-12-07T07-00-00Z`）。

命名卷：`drivekeys`（L3+ KEK）、`redisdata`（幂等与限流），以及 `local` profile 下的 `pgdata`、`silodata`；重建容器不会丢数据。

### 生产安全基线：TLS 反代与凭据

`deploy/nginx/` 提供单一域名的 TLS 反代模板：`/api/*` 与 `/health` 转发到 `netdisk-api:8080`，其余 `/<bucket>/<key>` 路径原样转发到 Silo（默认 `host.docker.internal:9000`，内置 Silo 时设 `SILO_UPSTREAM=silo`）。反代保留原始 `Host` 头并关闭缓冲，使 SigV4 预签名 URL 在 https 域名下依然校验通过；Silo 控制台端口 9001 不暴露。HTTP 80 强制跳转 HTTPS，启用 TLS 1.2/1.3、HSTS 与安全响应头。

```bash
# 1. 放置学校证书（或测试自签证书）到 deploy/certs/，这两个文件已被 .gitignore 排除
mkdir -p deploy/certs
openssl req -x509 -newkey rsa:4096 -nodes -days 365 \
  -keyout deploy/certs/privkey.pem -out deploy/certs/fullchain.pem \
  -subj "/CN=drive.example.edu"

# 2. 在 .env 中设置 NETDISK_PUBLIC_HOST=drive.example.edu，
#    并确认 REDIS_PASSWORD / POSTGRES_PASSWORD / SILO_ROOT_USER / SILO_ROOT_PASSWORD 均为强随机值
# 3. 叠加 TLS 覆盖文件启动（SILO_PUBLIC_ENDPOINT_HOST 自动覆盖为 https://<NETDISK_PUBLIC_HOST>）
NETDISK_PUBLIC_HOST=drive.example.edu \
  docker compose -f docker-compose.yml -f docker-compose.tls.yml --profile tls up -d --build
```

服务端启动守卫（`Config::validate`）会拒绝：模板占位凭据、Silo access/secret 相同、公网 `http://` 预签名端点、无密码/非 TLS 的远程 Redis、`NETDISK_RATE_FAIL_CLOSED=1` 但未配 Redis。受控内网若确需临时放行明文端点或无密码 Redis，可显式设置 `NETDISK_ALLOW_INSECURE_PUBLIC_ENDPOINT=1` / `NETDISK_ALLOW_INSECURE_REDIS=1`，但不得用于公网部署；守卫只输出违规原因，绝不打印凭据值。

## API

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/health` | 健康检查 |
| POST | `/api/drive/uploads` | 申请上传意图；`sensitivity` 默认 `l1`，L3+ 返回 `encryption` 授权；命中 `content_hash` 且敏感级一致时秒传 |
| GET | `/api/drive/uploads/{id}/parts` | 分片预签名 PUT URL（含 `x-amz-meta-content-sha256`） |
| POST | `/api/drive/uploads/{id}/complete` | 提交 ETag 列表；复核大小与哈希后落库并发布事件 |
| POST | `/api/drive/uploads/{id}/cancel` | 取消未完成上传，调用 S3 AbortMultipartUpload；幂等 |
| GET | `/api/drive/files/{id}/download-url` | 短时下载 URL，可带 `?capability=<jwt>` 与 `?version=<n>`；L3+ 必须额外带 `X-Drafftink-Reviewer: Bearer <复核人 token>` |
| GET | `/api/drive/files/{id}/share-download?capability=<jwt>` | **免 Bearer** 仅凭分享能力卡券换短时下载 URL（供 IM 白板快照卡深链接收端直接拉取快照）；校验资源绑定、学校数据域、撤销即时生效，L3+ 拒绝 |
| GET | `/api/drive/refs/{id}` | 跨产品引用解析：Bearer 或 `?capability=<jwt>`，只返回权威 `FileRef`（不签发下载 URL、不读字节）；校验学校数据域、卡券撤销即时生效，L3+ 拒绝 |
| GET | `/api/drive/files/{id}/versions` | 列出版本链（`chainId` 稳定，逐版返回 `fileId`/哈希/元数据） |
| POST | `/api/drive/files/{id}/versions` | `{ "version": n }` 激活历史版本；旧版本对象保留可再次切回 |
| GET | `/api/drive/nodes` | 目录列表，支持 `parentId/includeDeleted/limit/offset` |
| POST | `/api/drive/nodes` | `createDir` / `rename` / `move` |
| DELETE | `/api/drive/nodes/{id}` | 逻辑删除，进入回收站 |
| POST | `/api/drive/nodes/{id}/restore` | 从回收站恢复 |
| POST | `/api/drive/nodes/{id}/purge` | **永久删除**（不可逆）：目录递归整棵子树；共享对象只递减 `ref_count`，最后一个引用被释放时先删 Silo 对象再删元数据行；返回 `purgedNodes`/`deletedObjects`/`freedBytes` |
| POST | `/api/drive/shares` | 签发能力卡券并发布 `file.shared` |
| POST | `/api/drive/shares/{jti}/revoke` | 即时撤销，共用身份服务撤销表 |
| GET | `/api/drive/events` | 订阅本人可见事件，支持 `since`/`limit` |
| GET | `/api/drive/quota` | 返回本主体的真实配额快照：`quotaBytes`/`usedBytes`/`reservedBytes`/`availableBytes`/`fileCount`/`pendingUploadCount` |
| GET | `/api/drive/search` | 全库文件名搜索（`q` 必填，`limit` 默认 50）：按主体可见性过滤，活跃文件节点子串匹配（大小写不敏感）；L3+ 文件与目录名不进结果，空查询返回空 |

## 关键取舍与已知边界

1. **内容哈希复核**：multipart ETag 不作为秒传依据。上传 PUT 时把客户端计算的 SHA-256 写进 `x-amz-meta-content-sha256`，完成时**先 `CompleteMultipartUpload` 再 HEAD** 校验大小与元数据哈希（真实 Silo 在合并前 HEAD 会返回 404，且 CompleteMultipartUpload 可能以 200 响应体返回 `<Error>`，两者都已处理）；校验失败立即删除对象避免孤儿，Silo 404 映射为 `NetError::NotFound`。若 Silo 目标 release 不支持该元数据，需要改为服务端按 Key 下载后计算哈希的兜底路径。
2. **幂等**：`device_id + actor_id + change_id` 先读 Redis 快路径、再读 PG 持久层，命中回填 Redis；写入先落 PG 再更新 Redis，Redis 故障自动降级且不影响主流程。重放返回同一 `UploadIntent`。
2a. **搜索**：`GET /api/drive/search` 是运行时 `ILIKE` 查询（无独立索引），通配符转义防注入；可见性与文件树一致（管理员/教务全校、其余仅本人）；按红线 L3+ 文件名与目录名不进结果。全文/内容搜索留待压测阶段评估 trigram/FTS 与 L3+ 边界。
3. **配额**：按角色静态预算（`quota_bytes`），上传预检与 `GET /api/drive/quota` 共用同一口径——`usedBytes` 为 `drive_file.owner_id` 归属的全部文件行（含历史版本对象，秒传复用不重复计字节），`reservedBytes` 为 `pending`/`uploading` 且未过期的在途上传，`availableBytes = quotaBytes - usedBytes - reservedBytes`（饱和减法）。未完成/取消/过期的上传不占预留，秒传免增字节。真正的班级/学校三级配额与超额结算仍待实现。
4. **版本与回收站**：应用级 `drive_file_version` 表是唯一版本口径，`FileRef.version_id` 为 `vN`；`chain_id` 稳定，节点可切到任意历史版本。上传带 `versionOf` 即续写版本链（秒传也形成版本，不重复存字节）。Silo 的 `x-amz-version-id` 仅作可选元数据 `s3VersionId` 记录，**绝不依赖** Silo 的版本/对象锁能力。回收站保留期默认 30 天（`NETDISK_TRASH_RETENTION_DAYS`），服务端每小时执行 `purge_expired_trash`：目录递归整棵子树，共享对象只递减 `ref_count`，最后一个引用释放时先删 Silo 对象（DELETE 幂等可重试）再删节点行、最后事务删除 `drive_share`/版本/加密/文件行（真实 PG 存在 `drive_node.file_id → drive_file(id)` 与 `drive_share.file_id → drive_file(id)` 外键，写入时亦须先落 `drive_file` 与 `drive_file_version` 再插 `drive_node`），全程按记录自身 `school_id` 处理并写系统级审计（`node.purge.auto`）。
5. **Silo 合规**：只走 S3 HTTP API，不改源码、不随产品分发二进制；`ObjectStore` trait 保留可替换性。
6. **身份**：已跟随 `drafftink-id` 切到 RS256/JWKS，与 id 共享密钥环目录并校验 `aud=drive`。上游 LDAP/OIDC/企微的**端口与映射层已就位**（`netdisk-ports/src/identity.rs`）：`UpstreamProvider` trait + `UpstreamIdentity` DTO + `IdentityMappingConfig` 默认拒绝映射（组规则优先于邮箱域，本地 actor id 加 provider 前缀，不信任上游 school_hint），5 个映射测试覆盖拒绝/优先级/撞号。真实 LDAP/OIDC/企微 provider 实现与 token 兑换端点未接（需外部服务配置），当前本地 JWT 仍只由 `drafftink-id` 签发。
7. **限流**：axum 中间件按 `主体 + 客户端 IP` 双维度计数，任一超限返回 `E_DRIVE_RATE_LIMITED` / 429 与 `Retry-After`；上传/下载/分享/节点操作分档。验签失败的 token 按 SHA-256 摘要做匿名维度计数，绝不把 token 明文写进 Redis key。Redis 故障默认放行，开启 `NETDISK_RATE_FAIL_CLOSED=1` 时则拒绝启动/请求。健康检查不限流。
8. **L3+ 加密**：KEK 存于独立 `NETDISK_KEY_DIR`（0600，可轮换，旧密钥保留解封在途文件），与 `ID_KEY_DIR`/Silo 凭据隔离；每文件随机 DEK，AES-256-GCM，AAD 绑定 `school_id + owner_id + content_hash`。PostgreSQL 只存封装态 `wrappedJson`、keyId 与内容 nonce，明文 DEK 只出现在授权响应且 `Debug` 脱敏。grant 自带 `aad` 字段，客户端 core 必须先用它加密字节再 PUT 到预签名 URL（已实现）；秒传复用原 DEK，不重新生成。**L3+ 采用整文件单块 AES-256-GCM 加密**（明文上限 5 GiB，服务端只下发 1 个 part，客户端一次加密后上传、下载时一次解密），服务端校验 Silo 对象大小为 `明文 + 16` 字节 GCM tag；避免多分片复用同一 GCM nonce 的安全风险。L3+ 禁止分享卡券；下载必须有同校、不同主体且具备相应角色的复核人签名 token，审计动作串包含复核人 ID；L4 只允许校级/资产角色上传，复核收紧到教务/校管。事件正文不含敏感级、文件名或 DEK。
9. **客户端**：前端只发 invoke，不持有 Silo 凭据、不读原始字节、不保存长期 token（仅在设置页写入一次，之后只存 Rust 层）。Tauri bridge 的路径白名单只允许应用数据目录下的 uploads/downloads，拒绝绝对路径与 `..`；大文件分片直连 Silo，字节不经过 IPC。L3+ 解密在 Rust core 内完成后再落盘。

## 客户端运行

```bash
cd client
npm install
npm run tauri dev        # 前端 1420 + Tauri 窗口；先在设置页填服务地址与 token
npm run tauri:build      # release 编译 + 打包（会先跑 npm run build）
```

客户端通过 `client/.cargo/config.toml` 把 `target-dir` 指向仓库根的 `target/`，与服务端共用编译缓存；Rust 侧仍保留独立 `Cargo.lock`。

设置页的「原生选择文件」会打开系统文件对话框，Rust 层把所选文件复制到应用数据目录下的 `uploads/`（同名自动加序号，不覆盖），随后仍从该目录列表选择相对路径上传；下载可用「另存为」打开系统保存对话框，但路径被限制在 `downloads/` 白名单内。预览页的「下载并打开」把文件下载到 `downloads/`（同名加序号）后用系统默认程序打开——只放行白名单内路径，L3+ 解密在 Rust core 内完成，字节不经过前端 IPC。顶栏搜索框回车触发全库搜索（结果页显示命中数，清空恢复目录视图）。断点续传状态、分片 ETag、节点缓存与离线操作队列存在 `drive.sqlite3`（rusqlite bundled + WAL）。侧栏「存储用量」通过 `GET /api/drive/quota` 展示真实占用、在途预留与可用空间，并在连接、上传、续传与取消后自动刷新。

### Android A 阶段

`client/bindings/android-uniffi` 复用同一个 `drive-core`，通过 UniFFI 暴露 `AndroidDrive` facade；Kotlin/Compose 最小壳在 `client/android`，只负责 SAF 选文件、Keystore 中的 token、进度展示与 FileProvider 打开下载文件。闭环是「SAF 选文件 → 复制进 uploads → Rust 上传 → 进度回调 → 下载进 downloads → 打开/分享」。

```bash
cd client/android
gradle :app:assembleDebug       # preBuild 自动执行 cargo ndk release 构建
SKIP_RUST_BUILD=1 gradle :app:assembleDebug   # 已手工放好 jniLibs 时
```

Android A 阶段不含前台服务、分享卡券 UI、版本面板与 ODF 原生渲染；详见 `client/android/README.md`。Kotlin 绑定已生成并提交，修改 Rust facade 后按该 README 刷新。

## 验证（全部 release）

```bash
# 服务端
cargo fmt --all
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release          # 全部通过；ignored 用例需真实外部服务，见下
cargo build --workspace --release

# 真实栈端到端（默认 ignored，CI 不依赖外部服务）
./deploy/e2e/run-e2e.sh
```

`deploy/e2e/run-e2e.sh` 从 `.env` 推导 `E2E_*`（PG、Silo、Redis）并执行：
- `netdisk-storage-redis` 的真实 Redis `SET NX EX` 幂等与 Lua 限流原子计数；
- `netdisk-api --test e2e`：真实 PostgreSQL + Silo(S3) + Redis + 独立 HTTP `drafftink-id` 的 3 个用例——9 MiB 多分片预签名直传/逐字节下载/秒传/版本链/真实配额/搜索与跨校隔离/ID 卡券签发与撤销/回收站恢复与永久删除/事件脱敏、Redis 幂等重放与限流 429+Retry-After、L3+ 整文件 AES-256-GCM 加密上传与双人复核下载解密及禁止分享。
- 也可手工指定 `E2E_DATABASE_URL`、`E2E_REDIS_URL`、`E2E_SILO_ENDPOINT_HOST`、`E2E_SILO_BUCKET`、`E2E_SILO_ACCESS_KEY`、`E2E_SILO_SECRET_KEY` 后运行 `cargo test -p netdisk-api --test e2e --release -- --ignored --nocapture`。

```bash
# 客户端（独立 workspace）
cd client
cargo fmt --all
cargo clippy --workspace --all-targets --release -- -D warnings
cargo test --workspace --release          # 全部通过
cargo build --workspace --release
npm ci && npm run build                   # vue-tsc --noEmit + vite build
```

## 发布与 tag

`Release` workflow 支持手动触发（`nightly` / `stable`），自动生成并推送 tag：

```
nightly-YYYYMMDD-N
stable-YYYYMMDD-N
```

`N` 是当天、该 channel 的构建次数，从 `1` 开始。发布产物包括 Windows MSI/EXE、Linux DEB/RPM、macOS DMG、Android APK 与三平台 `netdisk-api` 二进制；nightly 标为 prerelease。

`RPM` 必须签名，发布前需要在仓库 Secrets 中配置：

| Secret | 说明 |
|---|---|
| `RPM_SIGNING_KEY` | `gpg --armor --export-secret-keys <KEYID> | base64 -w0` 的单行结果 |
| `RPM_SIGNING_PASSPHRASE` | 私钥口令；无口令可留空 |
| `RPM_SIGNING_NAME` | 签名身份，通常是 `Name <email>` |

普通 push 的 CI 也会跑全平台构建，但未配置签名 secret 时只产出未签名 RPM 并给出 warning；只有 Release workflow 强制要求签名 secret。

测试覆盖：对象 Key 去标识化与路径穿越拒绝、角色权限矩阵、配额溢出、真实占用与在途预留、全库搜索（可见性/L3+ 排除/通配符转义/空查询）、分片计划、幂等重放与分层回退、取消语义、哈希不一致拒绝、跨租户拒绝、秒传引用、版本链列表/激活/按版本下载/秒传续版、永久删除（对象释放/共享引用保留/目录递归/保留期清理/权限拒绝）、分享撤销即时生效、限流 429/Retry-After/IP 维度/fail-open 与 fail-closed、L3+ 密钥轮换与 AAD 篡改拒绝/双人复核/禁止分享/事件脱敏、HTTP 层鉴权/错误码/主流程与版本路由、生产配置守卫（占位凭据/公网明文预签名端点/无密码远程 Redis/fail-closed 依赖）。`REDIS_URL` 指向测试实例后可运行被忽略的 Redis SET NX EX 与限流原子计数集成用例；真实 PG/Silo/Redis + 独立 HTTP `drafftink-id` 的端到端用例见 `deploy/e2e/run-e2e.sh`，专门覆盖内存在线适配器无法暴露的真实约束（真实 Silo multipart 合并顺序与 `<Error>` 响应、PG 外键写入/删除顺序、`INT4` 解码、L3+ 16 字节 GCM tag 与单块加密口径）。客户端测试覆盖状态机非法迁移、分片边界、冲突命名、重试白名单、SQLite 队列与 ETag 持久化、token 注入、错误码解析、L3+ 加密解密与路径穿越拒绝。
