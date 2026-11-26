#!/bin/sh
# Sentinel needs a writable config file; build it at start.
cat > /tmp/sentinel.conf <<CONF
port 26379
sentinel resolve-hostnames yes
sentinel announce-hostnames yes
sentinel announce-ip $(hostname)
sentinel monitor kh-master redis-sentinel-primary 6379 2
sentinel down-after-milliseconds kh-master 2000
sentinel failover-timeout kh-master 10000
sentinel parallel-syncs kh-master 1
CONF
until redis-cli -h redis-sentinel-primary ping >/dev/null 2>&1; do sleep 0.5; done
exec redis-sentinel /tmp/sentinel.conf
