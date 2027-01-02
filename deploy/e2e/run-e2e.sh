#!/usr/bin/env bash
# 真实栈端到端验证：真实 PostgreSQL + Silo(S3) + Redis + 独立 HTTP drafftink-id。
#
# 前置：本机 Podman 已启动 postgres、silo、redis，且 bucket 已创建。
# 凭据优先取 E2E_* 环境变量；未设置时从项目根 .env 推导（PG 用 DATABASE_URL，Silo 用 SILO_ROOT_*）。
# 示例：
#   E2E_SILO_SECRET_KEY='<silo root password>' ./deploy/e2e/run-e2e.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

if [ -f .env ]; then
  set -a
  # shellcheck disable=SC1091
  . ./.env
  set +a
fi

export E2E_DATABASE_URL="${E2E_DATABASE_URL:-${DATABASE_URL:-}}"
export E2E_REDIS_URL="${E2E_REDIS_URL:-redis://127.0.0.1:6379/0}"
export E2E_SILO_ENDPOINT_HOST="${E2E_SILO_ENDPOINT_HOST:-http://127.0.0.1:9000}"
export E2E_SILO_PUBLIC_ENDPOINT_HOST="${E2E_SILO_PUBLIC_ENDPOINT_HOST:-$E2E_SILO_ENDPOINT_HOST}"
export E2E_SILO_BUCKET="${E2E_SILO_BUCKET:-drafftink}"
export E2E_SILO_REGION="${E2E_SILO_REGION:-us-east-1}"
export E2E_SILO_ACCESS_KEY="${E2E_SILO_ACCESS_KEY:-${SILO_ROOT_USER:-}}"
export E2E_SILO_SECRET_KEY="${E2E_SILO_SECRET_KEY:-${SILO_ROOT_PASSWORD:-}}"
export REDIS_URL="$E2E_REDIS_URL"

: "${E2E_DATABASE_URL:?请在 .env 或环境中提供 E2E_DATABASE_URL}"
: "${E2E_SILO_ACCESS_KEY:?请在 .env 或环境中提供 E2E_SILO_ACCESS_KEY}"
: "${E2E_SILO_SECRET_KEY:?请在 .env 或环境中提供 E2E_SILO_SECRET_KEY}"

echo "==> 真实 Redis 幂等与限流集成用例"
cargo test -p netdisk-storage-redis --release -- --ignored --nocapture

echo "==> 真实 PG + Silo + Redis + ID 全栈端到端用例"
cargo test -p netdisk-api --test e2e --release -- --ignored --nocapture
