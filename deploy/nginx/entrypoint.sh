#!/bin/sh
set -eu

: "${NETDISK_PUBLIC_HOST:?set NETDISK_PUBLIC_HOST}"
: "${SILO_UPSTREAM:?set SILO_UPSTREAM}"
: "${NETDISK_CERT_DIR:=/etc/nginx/certs}"

if [ ! -f "$NETDISK_CERT_DIR/fullchain.pem" ] || [ ! -f "$NETDISK_CERT_DIR/privkey.pem" ]; then
    echo "缺少 TLS 证书：需要 $NETDISK_CERT_DIR/fullchain.pem 与 privkey.pem" >&2
    exit 1
fi

envsubst '${NETDISK_PUBLIC_HOST} ${SILO_UPSTREAM}' \
    < /etc/nginx/netdisk.conf.template \
    > /etc/nginx/conf.d/default.conf

exec nginx -g 'daemon off;'
