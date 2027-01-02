FROM nginx:1.27-alpine

COPY deploy/nginx/netdisk.conf.template /etc/nginx/netdisk.conf.template
COPY deploy/nginx/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
