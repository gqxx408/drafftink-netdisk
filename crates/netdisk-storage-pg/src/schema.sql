-- 校本网盘元数据最小 schema。ID 采用不透明 TEXT（UUID），不使用自增 BIGSERIAL，
-- 避免跨产品引用暴露可枚举主键。所有表都带 school_id 供 Repo 层与 RLS 强制过滤。

CREATE TABLE IF NOT EXISTS drive_file (
  id            TEXT PRIMARY KEY,
  school_id     TEXT NOT NULL,
  content_hash  TEXT NOT NULL CHECK (length(content_hash) = 64),
  object_key    TEXT NOT NULL,
  size_bytes    BIGINT NOT NULL CHECK (size_bytes >= 0),
  mime          TEXT NOT NULL,
  version_id    TEXT,
  sensitivity   TEXT NOT NULL DEFAULT 'l1' CHECK (sensitivity IN ('l1','l2','l3','l4')),
  ref_count     INTEGER NOT NULL DEFAULT 1,
  owner_id      TEXT NOT NULL,
  created_by    TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drive_file_hash ON drive_file (school_id, content_hash);

-- 应用层版本链：不假定 Silo 支持版本控制，s3_version_id 仅为可选元数据。
CREATE TABLE IF NOT EXISTS drive_file_version (
  id              TEXT PRIMARY KEY,
  school_id       TEXT NOT NULL,
  chain_id        TEXT NOT NULL,
  version         BIGINT NOT NULL CHECK (version > 0),
  file_id         TEXT NOT NULL REFERENCES drive_file(id),
  content_hash    TEXT NOT NULL,
  object_key      TEXT NOT NULL,
  size_bytes      BIGINT NOT NULL,
  mime            TEXT NOT NULL,
  sensitivity     TEXT NOT NULL DEFAULT 'l1' CHECK (sensitivity IN ('l1','l2','l3','l4')),
  s3_version_id   TEXT,
  created_by      TEXT NOT NULL,
  created_at      TIMESTAMPTZ NOT NULL,
  UNIQUE (chain_id, version)
);
CREATE INDEX IF NOT EXISTS idx_drive_version_file ON drive_file_version (school_id, file_id);
CREATE INDEX IF NOT EXISTS idx_drive_version_chain ON drive_file_version (school_id, chain_id, version);

-- L3+ 封装态：明文 DEK 只经授权响应下发，禁止落库。
CREATE TABLE IF NOT EXISTS drive_file_encryption (
  file_id       TEXT PRIMARY KEY REFERENCES drive_file(id),
  school_id     TEXT NOT NULL,
  sensitivity   TEXT NOT NULL CHECK (sensitivity IN ('l3','l4')),
  key_id        TEXT NOT NULL,
  algorithm     TEXT NOT NULL,
  nonce_b64     TEXT NOT NULL,
  wrapped_json  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS drive_node (
  id            TEXT PRIMARY KEY,
  school_id     TEXT NOT NULL,
  parent_id     TEXT REFERENCES drive_node(id),
  kind          TEXT NOT NULL CHECK (kind IN ('dir', 'file')),
  name          TEXT NOT NULL,
  owner_id      TEXT NOT NULL,
  file_id       TEXT REFERENCES drive_file(id),
  deleted_at    TIMESTAMPTZ,
  created_by    TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL,
  updated_at    TIMESTAMPTZ NOT NULL,
  UNIQUE (school_id, parent_id, name, deleted_at)
);
CREATE INDEX IF NOT EXISTS idx_drive_node_list ON drive_node (school_id, parent_id, owner_id);

CREATE TABLE IF NOT EXISTS drive_upload (
  id            TEXT PRIMARY KEY,
  school_id     TEXT NOT NULL,
  owner_id      TEXT NOT NULL,
  parent_id     TEXT,
  name          TEXT NOT NULL,
  content_hash  TEXT NOT NULL,
  object_key    TEXT NOT NULL,
  size_bytes    BIGINT NOT NULL,
  mime          TEXT NOT NULL,
  s3_upload_id  TEXT,
  device_id     TEXT NOT NULL,
  change_id     TEXT NOT NULL,
  version_of    TEXT,
  sensitivity   TEXT NOT NULL DEFAULT 'l1' CHECK (sensitivity IN ('l1','l2','l3','l4')),
  encryption_json TEXT,
  status        TEXT NOT NULL CHECK (status IN ('pending','uploading','completed','cancelled','expired')),
  created_at    TIMESTAMPTZ NOT NULL,
  expires_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drive_upload_owner ON drive_upload (school_id, owner_id, status);

CREATE TABLE IF NOT EXISTS drive_upload_part (
  upload_id     TEXT NOT NULL REFERENCES drive_upload(id) ON DELETE CASCADE,
  part_number   INTEGER NOT NULL,
  size_bytes    BIGINT NOT NULL,
  etag          TEXT,
  PRIMARY KEY (upload_id, part_number)
);

CREATE TABLE IF NOT EXISTS drive_idempotency (
  device_id     TEXT NOT NULL,
  change_id     TEXT NOT NULL,
  result_json   TEXT NOT NULL,
  created_at    TIMESTAMPTZ NOT NULL,
  PRIMARY KEY (device_id, change_id)
);

CREATE TABLE IF NOT EXISTS drive_share (
  id              TEXT PRIMARY KEY,
  school_id       TEXT NOT NULL,
  file_id         TEXT NOT NULL REFERENCES drive_file(id),
  capability_jti  TEXT NOT NULL UNIQUE,
  scope           TEXT NOT NULL,
  expires_at      TIMESTAMPTZ NOT NULL,
  revoked_at      TIMESTAMPTZ,
  created_by      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drive_share_file ON drive_share (school_id, file_id);

CREATE TABLE IF NOT EXISTS drive_audit (
  id            TEXT PRIMARY KEY,
  actor_id      TEXT NOT NULL,
  action        TEXT NOT NULL,
  resource_id   TEXT NOT NULL,
  outcome       TEXT NOT NULL,
  detail_hash   TEXT,
  created_at    TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drive_audit_actor ON drive_audit (actor_id, created_at DESC);

CREATE TABLE IF NOT EXISTS drive_event (
  event_id        TEXT PRIMARY KEY,
  schema_version  INTEGER NOT NULL,
  occurred_at     TIMESTAMPTZ NOT NULL,
  actor_id        TEXT NOT NULL,
  actor_json      TEXT NOT NULL,
  topic           TEXT NOT NULL,
  school_id       TEXT NOT NULL,
  payload_json    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_drive_event_feed ON drive_event (school_id, actor_id, occurred_at DESC);
