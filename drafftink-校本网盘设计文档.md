# 校本网盘设计文档（drafftink-drive）

## 文档说明

### 定位

校本网盘是 drafftink 产品线的统一文件与对象资产底座，负责文件的上传、存储、版本、分享与引用，不负责业务语义。它不替代 IM 的消息存储，也不直接承载在线协同编辑；白板、错题本、题库组卷、IM 与行政模块通过**文件引用**使用它，而不是把字节复制进各自数据库。

### 技术栈

| 层 | 选型 |
|---|---|
| 桌面客户端 | Rust core + Tauri 2 + Vue 3 + TypeScript + Pinia |
| 客户端本地存储 | rusqlite（bundled，WAL）用于缓存、队列与断点续传状态 |
| 服务端 | Rust + axum + Tokio |
| 服务端元数据 | PostgreSQL（文件树、权限、分享、审计） |
| 服务端缓存 | Redis（幂等、限流、任务队列） |
| 对象存储 | Silo（PGSTY 维护的 MinIO 社区分支，S3 兼容） |

### 设计基线

本文沿用 drafftink 五产品互联的既定决策：

- 不共享业务数据库，跨产品只传引用与事件；
- 统一身份由 `drafftink-id` 签发短 token，产品侧只验签；
- 跨语言 DTO 与事件契约收敛到 `drafftink-contracts`；
- 权限采用 RBAC 骨架 + ABAC 数据域约束，四道闸门默认拒绝；
- 敏感数据分级 L1–L4，L3 及以上不进搜索索引、不进事件正文；
- 编译验证一律使用 release：`cargo clippy --release`、`cargo test --release`、`cargo build --release`、前端 `npm run build`。

## 一、Silo 的定位与合规边界

### 1.1 它是什么

Silo 是 PGSTY 在 MinIO 社区版停止社区分发后维护的分支，官方定位为「S3 兼容对象存储」。已核实的事实：

- 保留 S3 API、`MINIO_*` 环境变量、`minio_*` 指标、`x-minio-*` 头、`/minio/*` 路由与磁盘格式（含 `.minio.sys`）；
- 提供 Web Console（默认 `:9001`）与 S3 API（默认 `:9000`），支持多架构容器镜像；
- 许可证为 AGPLv3，无 CLA，贡献保留原作者版权；
- 上游回连路径（更新检查、SUBNET、call-home）被移除，而不是默认关闭；
- 每个 release 提供 SHA-256 校验和、SPDX SBOM、Sigstore 签名清单与构建来源证明。

### 1.2 合规结论

- 本设计**不修改 Silo 源码、不把 Silo 作为 Go 依赖嵌入产品**，仅通过网络使用其 S3 API。项目方立场认为「通过 S3 API 使用 Silo 不构成衍生作品」，但官方同时声明这不是法律意见；如未来需要改动源码或随产品分发二进制，须先做法务复核。
- 若产品方对 AGPL 有顾虑，可在 S3 API 层面保留可替换性：抽象出 `ObjectStore` trait，Silo 只是当前适配器，后续可换其他 S3 兼容实现。
- AGPL 只约束 Silo 本身，不改变本产品 Rust 代码的许可；但运维分发物中若包含 Silo 二进制，其授权与源码提供义务需单独处理。

### 1.3 部署边界

- Silo 只部署在校内网络，S3 API 与 Console 均不暴露公网；Console 仅运维可达，不向师生开放。
- 生产环境 pin 固定 release，按官方 release notes 记录回滚目标；升级前备份数据与配置。
- 不要新旧二进制同时挂载同一数据目录。
- 全链路 TLS；桶策略默认拒绝匿名读写。
- 版本控制、对象锁、生命周期、事件通知等能力**不在设计前提中假定**，部署前按目标 release 的兼容性审计与实测结果确认；即使支持，用户认证也不交给 Silo，最终用户凭据只由 `drafftink-id` 管理。

## 二、总体架构

```text
┌────────────────────────── 客户端（Tauri 2 + Vue 3）─────────────────────────┐
│ Vue 3 UI                                                                    │
│   - 文件列表 / 上传队列 / 分享面板 / 回收站                                  │
│   - 只发 invoke，不接触网络与文件系统                                        │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ IPC：invoke 请求 / emit 事件
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ Rust core（唯一真源，平台无关）                                              │
│   drive-ports / drive-domain / drive-core                                    │
│   drive-storage-sqlite（缓存、上传队列、断点续传状态）                        │
│   drive-transport（HTTP 客户端：预签名上传/下载、分片、取消）                 │
└───────────────────────────────┬──────────────────────────────────────────────┘
                                │ HTTPS（携带 drafftink-id token）
┌───────────────────────────────▼──────────────────────────────────────────────┐
│ 服务端 axum                                                                  │
│   netdisk-api / core / domain / ports / storage-pg / storage-s3              │
│   职责：鉴权、授权、配额、签发短时预签名 URL、元数据、审计、事件发布            │
└──────────┬────────────────────┬────────────────────┬─────────────────────────┘
           │ SQL                │ 幂等 / 限流        │ S3 SDK（服务端凭据）
   ┌───────▼────────┐    ┌───────▼───────┐    ┌──────▼──────────────────────┐
   │ PostgreSQL     │    │ Redis         │    │ Silo（S3 兼容对象存储）       │
   │ 文件树 / 权限   │    │ 队列 / 限流    │    │ 只存对象字节，不存业务语义    │
   │ 分享 / 审计     │    │ change_id     │    │ 内网，Console 仅运维          │
   └────────────────┘    └───────────────┘    └─────────────────────────────┘
```

### 核心原则

1. **大文件不经过 axum。** axum 只做授权与契约签发，返回短期预签名 URL；客户端直连 Silo 上传/下载。
2. **字节与语义分离。** Silo 存字节，PostgreSQL 存文件树、权限、版本与分享；任何产品要找文件，先向 axum 拿 `FileRef`。
3. **用户凭据不下发。** 前端与客户端 core 均不持有 Silo 的 access key；预签名 URL 由服务端按需签发、带短过期时间与大小上限。
4. **离线优先。** 客户端本地 SQLite 记录待上传任务，联网后重放；操作带 `device_id + change_id`，保证幂等。
5. **不共享业务库。** 网盘不读取 IM、错题本、题库等业务表；其他产品也不读取网盘表，只通过 API 与事件交互。

## 三、对象模型与 Key 设计

### 3.1 Silo 对象 Key

采用内容寻址，避免 Key 暴露真实姓名、班级名或路径：

```text
d/{school_id}/{owner_hash}/{content_hash[0:2]}/{content_hash}
```

- `school_id`：学校不透明 ID；
- `owner_hash`：上传者主体 ID 的哈希前 8 位，不直接使用 `sub`；
- `content_hash`：文件内容 SHA-256（客户端计算），同时作为秒传依据；
- 同一内容不同文件名只存一份对象，文件名与目录结构保存在 PostgreSQL。

> 注意：S3 multipart 的 ETag 通常不是内容哈希，**不得**用 ETag 做秒传判定；一律使用客户端计算的 SHA-256。

### 3.2 PostgreSQL 核心表（示意）

```sql
CREATE TABLE drive_node (
  id            BIGSERIAL PRIMARY KEY,
  school_id     TEXT NOT NULL,
  parent_id     BIGINT REFERENCES drive_node(id),
  kind          TEXT NOT NULL CHECK (kind IN ('dir','file')),
  name          TEXT NOT NULL,
  owner_id      TEXT NOT NULL,
  file_id       BIGINT,                 -- kind=file 时指向 drive_file
  deleted_at    TIMESTAMPTZ,
  created_by    TEXT NOT NULL,
  updated_at    TIMESTAMPTZ NOT NULL,
  UNIQUE (parent_id, name, deleted_at)
);

CREATE TABLE drive_file (
  id            BIGSERIAL PRIMARY KEY,
  school_id     TEXT NOT NULL,
  content_hash  TEXT NOT NULL,
  object_key    TEXT NOT NULL,
  size_bytes    BIGINT NOT NULL,
  mime          TEXT NOT NULL,
  version_id    TEXT,                   -- 依赖 Silo 版本能力实测结果
  ref_count     INTEGER NOT NULL DEFAULT 1,
  created_by    TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX ON drive_file (school_id, content_hash);

CREATE TABLE drive_share (
  id            BIGSERIAL PRIMARY KEY,
  file_id       BIGINT NOT NULL REFERENCES drive_file(id),
  capability_jti TEXT NOT NULL UNIQUE,  -- 与 IM 深链卡券共用撤销机制
  scope         TEXT NOT NULL,          -- viewer / commenter
  expires_at    TIMESTAMPTZ NOT NULL,
  revoked_at    TIMESTAMPTZ,
  created_by    TEXT NOT NULL
);

CREATE TABLE drive_audit (
  id            BIGSERIAL PRIMARY KEY,
  actor_id      TEXT NOT NULL,
  action        TEXT NOT NULL,          -- upload/download/share/delete/restore
  resource_id   TEXT NOT NULL,
  outcome       TEXT NOT NULL,
  detail_hash   TEXT,                   -- 只存摘要，不存文件内容与敏感值
  created_at    TIMESTAMPTZ NOT NULL
);
```

### 3.3 跨产品 DTO

收敛到 `drafftink-contracts`，零 I/O：

```text
FileRef {
  file_id, object_key, content_hash,
  size_bytes, mime, version_id, capability_jti?
}
```

事件：`file.uploaded`、`file.shared`、`file.deleted`、`file.version_created`。事件正文只放 ID 与哈希，不放文件名、学生信息或成绩内容。

## 四、客户端设计

### 4.1 crate 分层

| crate | 职责 | 依赖约束 |
|---|---|---|
| `drive-ports` | trait 与 DTO，零 I/O | 不依赖任何实现 |
| `drive-domain` | 同步状态机、冲突判定、配额规则 | 只依赖 ports |
| `drive-core` | 上传下载编排、队列调度、取消语义 | 不依赖 FFI |
| `drive-storage-sqlite` | 本地缓存、上传队列、分片状态 | 实现 ports 的 Repo |
| `drive-transport` | 预签名 HTTP 请求、分片并发、断点续传 | 实现 ports 的 Transport |
| `bridge-tauri` | command 注册、事件推送、路径白名单 | 只做薄封装 |
| Vue 3 UI | 文件列表、虚拟滚动、上传队列、分享面板 | 只发 invoke |

沿用既有验收规范：§4 取消语义使用显式 `CancellationToken`；§5 稳定错误码；§6 错误信息不含密钥；§8 桌面与 Android binding 行为一致（若后续扩展移动端）。

### 4.2 上传流程

1. Rust core 计算文件 SHA-256 与大小，先向服务端 `POST /api/drive/uploads` 申请上传意图。
2. 服务端校验身份、数据域、配额，返回 `upload_id`；若内容哈希已存在则直接返回 `FileRef`，实现秒传。
3. 客户端按分片大小（建议 8–16 MB）请求各分片的预签名 PUT URL；用有界并发上传，记录每个分片的 ETag 到 SQLite。
4. 全部分片成功后调用 `POST /api/drive/uploads/{id}/complete`，服务端完成 multipart 并提交元数据。
5. 失败或取消时调用 `POST /api/drive/uploads/{id}/cancel`，清理服务端未完成上传状态；本地队列保留可重试记录。
6. 上传事件由服务端发布到事件总线；客户端通过 `emit` 收到队列状态变化，不做逐分片事件轰炸，合并为一次通知。

### 4.3 断点续传与离线

- SQLite 持久化 `upload_id`、分片序号、ETag、本地文件相对路径与修改时间；重连后先核对服务端上传状态再续传。
- `change_id` 由客户端生成，`device_id` 随请求上报；服务端按二者做幂等，避免重复建节点。
- 离线时的重命名、移动、删除进入本地操作队列；联网重放时若发现远端已变更，生成冲突副本，不静默覆盖。
- 大文件绝不通过 IPC 传字节；command 只传 `file_id`、相对路径或预签名 URL，前端不读原始文件字节。

### 4.4 Tauri 安全

- `capabilities` 默认拒绝；dialog 只用于「选文件」与「另存为」，不开放任意路径读写。
- 前端不持有 Silo 凭据，也不持有长期 token；token 由 Rust 层从安全存储读取并注入请求头。
- 文件列表使用虚拟滚动，避免万级文件拖垮 DOM。

## 五、服务端设计

### 5.1 crate 分层

| crate | 职责 |
|---|---|
| `netdisk-ports` | trait + DTO，零 I/O |
| `netdisk-domain` | 文件树规则、权限判定、配额与冲突规则 |
| `netdisk-core` | 业务编排，零 FFI |
| `netdisk-storage-pg` | PostgreSQL 实现 Repo，含审计 |
| `netdisk-storage-s3` | S3 SDK 适配器，封装 Silo 差异 |
| `netdisk-api` | axum 路由、鉴权、错误码映射 |

### 5.2 API 要点

| 方法 | 路径 | 说明 |
|---|---|---|
| POST | `/api/drive/uploads` | 申请上传意图，返回 `upload_id` 或秒传 `FileRef` |
| GET | `/api/drive/uploads/{id}/parts` | 获取分片预签名 URL 列表 |
| POST | `/api/drive/uploads/{id}/complete` | 完成上传，提交元数据与事件 |
| POST | `/api/drive/uploads/{id}/cancel` | 取消未完成上传 |
| GET | `/api/drive/files/{id}/download-url` | 签发短时下载 URL |
| GET | `/api/drive/nodes` | 目录列表（支持分页与筛选） |
| POST | `/api/drive/nodes` | 创建目录 / 重命名 / 移动 |
| DELETE | `/api/drive/nodes/{id}` | 逻辑删除，进入回收站 |
| POST | `/api/drive/nodes/{id}/restore` | 从回收站恢复 |
| POST | `/api/drive/shares` | 创建能力卡券式分享 |
| POST | `/api/drive/shares/{jti}/revoke` | 撤销分享 |
| GET | `/api/drive/events` | 订阅本人可见的事件 |

**稳定错误码**：`QUOTA_EXCEEDED`、`UPLOAD_CONFLICT`、`CAPABILITY_EXPIRED`、`SCOPE_DENIED`、`CONTENT_HASH_MISMATCH` 等；错误信息不得包含密钥、完整连接串或 Silo 凭据。

### 5.3 签名与配额

- 预签名 URL 有效期建议 5–15 分钟，绑定 `content_hash`、期望大小与 `upload_id`；下载 URL 绑定 `file_id` 与版本。
- 上传完成时必须复核实际大小与哈希，不一致则拒绝提交并记审计。
- 配额按用户、班级、学校三级预检；上传申请时预留，完成时结算；取消或超时释放预留。
- Redis 记录 `change_id` 与 `upload_id` 状态，防止重放与重复提交；限流按主体与 IP 双维度。

## 六、与现有五个产品的互联

| 产品 | 接入方式 |
|---|---|
| IM | 消息卡片扩展 `file_card`，携带 `FileRef` 与能力卡券；点击经 `drafftink://drive/open?file=<id>&cap=<jti>` 打开。个人文件私发，不在群里公开学生信息。 |
| 白板 drn | `.drn` 不可变快照上传网盘；白板链接卡中的文档哈希改为引用 `FileRef`，延续“默认分享快照”的约束。 |
| 错题本 | 拍照原图与 OCR 输入图存网盘，错题记录只存 `FileRef`；原图永久保留作为公式校对的安全网。 |
| 题库组卷 | 题目图片、音频与导出 PDF/答题卡存网盘；题库 blob 只保留 `content_hash` 与 MIME，沿用 Git LFS 思路，避免 DB 膨胀。 |
| 行政模块 | 请假附件、资产照片、课表导入文件存网盘；沿用行政 RBAC+ABAC 与 L1–L4 敏感分级。 |

所有互联都通过 `drafftink-contracts` 的 DTO 与事件完成；网盘不读其他产品业务表，其他产品也不读 `drive_*` 表。

## 七、权限与合规

### 7.1 四道闸门

1. **身份源**：`drafftink-id` 负责实名、组织关系与离职/毕业状态。
2. **短 token**：`sub` 不透明，`aud` 限定产品，`scope` 携带学校、班级、学科与家长—学生绑定。
3. **服务鉴权**：每个 command 显式校验动作能力（上传、下载、分享、删除），默认拒绝。
4. **数据域过滤**：在 Repo 层或 PostgreSQL 行级安全策略中强制按 `school_id / owner_id / class_ids` 过滤。

### 7.2 分享能力卡券

- 字段：`aud=drive`、`jti`、`exp`、`scope=viewer|commenter`、`resource=file_id`；与 IM 深链卡券共用撤销表。
- 默认不可匿名；过期或被撤销后立即失效；分享不得绕过家长隔离与 L3+ 数据域限制。
- 下载与预览分权：预览返回缩略图或水印版本，原文件下载需更高权限。

### 7.3 敏感分级

- L1：课表、资产照片；L2：作业附件、普通班级通知；L3：成绩单、评语、学生作业原图；L4：健康与人事材料。
- L3+ 字段加密、独立密钥、不进搜索索引、不进事件正文；下载需审计与双人复核场景的显式授权。
- 审计记录「谁、何时、对哪个文件、做了什么、结果」；只存摘要不存内容；日志脱敏且不可篡改。
- 遵守 PIPL 与等保 2.0，未成年人信息单独同意；离职/毕业由身份源触发 token 撤销、分享卡券批量失效与文件归属转移。

## 八、部署与运维

```yaml
# 示意：仅列关键约束，不作为直接可运行的 compose 文件
services:
  silo:
    image: docker.io/pgsty/silo:RELEASE.2026-11-12T00-00-00Z   # pin 固定版本
    ports: ["127.0.0.1:9000:9000", "127.0.0.1:9001:9001"]      # 仅回环 / 内网
    environment:
      MINIO_ROOT_USER: "<从密钥管理注入>"
      MINIO_ROOT_PASSWORD: "<从密钥管理注入>"
    volumes: ["silo-data:/data"]
  postgres:
    image: postgres:16
  redis:
    image: redis:7
  netdisk-api:
    build: ./crates/netdisk-api
    environment:
      SILO_ENDPOINT: "http://silo:9000"
      # 凭据由服务端密钥管理注入，不写入镜像与前端
```

- 备份三件套：Silo 数据目录、PostgreSQL、配置与密钥引用；定期做恢复演练。
- 监控：`minio_*` 指标、Silo `/minio/health/live`、磁盘使用率、上传队列积压、预签名 URL 失败率、审计写入延迟。
- 升级：pin release、读 release notes、记录回滚目标；不要新旧二进制同时挂同一数据目录。
- 容量：按班级与学校设置配额；生命周期清理未完成上传与超期回收站对象（需先实测 Silo 对应能力）。

## 九、里程碑与验收

| 里程碑 | 内容 | 完成判据 |
|---|---|---|
| M0 | `drafftink-contracts` 增加 `FileRef` 与文件事件；`drafftink-id` 接入 | 服务端能验签并解析 scope |
| M1 | 单文件上传/下载、预签名直传、PostgreSQL 元数据 | 大文件不经过 axum，端到端哈希校验通过 |
| M2 | 分片、断点续传、秒传、版本、回收站 | 断网续传与取消语义通过测试 |
| M3 | 权限、分享卡券、配额、审计 | 越权用例全部被拒绝，审计无缺失 |
| M4 | 与 IM / 白板 / 错题本 / 组卷 / 行政互联 | 五条引用链路可用，事件正文无敏感值 |
| M5 | 部署、监控、备份恢复、压测 | 恢复演练通过，release 全量验证通过 |

验收命令统一使用 release：`cargo clippy --workspace --all-targets --release -- -D warnings`、`cargo test --release`、`cargo build --release`，前端 `vue-tsc` 与 `npm run build`。

## 十、风险与对策

| 风险 | 对策 |
|---|---|
| Silo AGPL 合规误判 | 不修改源码、仅 S3 协议集成；保留 `ObjectStore` 抽象；分发含 Silo 二进制时单独法务复核 |
| 预签名 URL 泄露导致越权 | 短过期、绑定哈希与大小、单用途、服务端审计；分享卡券可撤销 |
| 大文件经过 axum 造成瓶颈 | 强制预签名直传，服务端只处理元数据与授权 |
| 误用 multipart ETag 做秒传 | 统一使用客户端 SHA-256，落库前复核 |
| Silo 版本/通知能力未实测即依赖 | 部署前按目标 release 实测；未支持时用应用层版本表与轮询兜底 |
| 离线冲突静默覆盖 | `device_id + change_id` 幂等；冲突生成副本，不覆盖远端 |
| 分享链接绕过家长隔离 | 卡券校验数据域；L3+ 禁止公开分享；撤销即时生效 |
| Silo 与 PG 备份不一致 | 统一备份窗口、记录对象哈希清单、定期恢复演练 |
| 文件内容含敏感个人信息 | 分级加密、不进搜索索引、审计脱敏、最小必要采集 |

## 十一、结论

校本网盘的关键不是再做一个文件管理器，而是把「字节存储」与「业务语义」彻底分开：Silo 只做可靠的对象存储，axum 服务只做授权、元数据与审计，五个产品只持有 `FileRef` 引用。这样既能复用已确定的统一身份、深链卡券与事件契约，又不会把网盘变成新的数据孤岛或权限绕过通道。
