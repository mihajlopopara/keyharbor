#!/bin/sh
# Demo Redis Cluster for trying KeyHarbor from this computer (not used by tests).
# Six nodes (3 primaries + 3 replicas) in one container on ports 17001-17006.
# They announce 127.0.0.1, and docker-compose publishes the same ports on the
# host, so the addresses in CLUSTER SLOTS and MOVED work from the host as-is.
set -e
for port in 17001 17002 17003 17004 17005 17006; do
  redis-server --port "$port" --cluster-enabled yes \
    --cluster-config-file "/data/nodes-$port.conf" --cluster-node-timeout 3000 \
    --cluster-announce-ip 127.0.0.1 --protected-mode no \
    --save "" --appendonly no --daemonize yes --logfile "/data/node-$port.log"
done
for port in 17001 17002 17003 17004 17005 17006; do
  until redis-cli -p "$port" ping >/dev/null 2>&1; do sleep 0.2; done
done
redis-cli --cluster create 127.0.0.1:17001 127.0.0.1:17002 127.0.0.1:17003 \
  127.0.0.1:17004 127.0.0.1:17005 127.0.0.1:17006 --cluster-replicas 1 --cluster-yes
echo "demo cluster ready on 127.0.0.1:17001-17006"
exec tail -F /data/node-17001.log
