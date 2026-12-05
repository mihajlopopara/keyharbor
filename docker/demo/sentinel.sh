#!/bin/sh
# Demo Redis Sentinel for trying KeyHarbor from this computer (not used by tests).
# One container: primary on 16401, replica on 16402, three sentinels on
# 26401-26403 watching "demo-master". Everything announces 127.0.0.1 and
# docker-compose publishes the same ports on the host, so the master address
# the sentinels report works from the host, also after a failover.
set -e
redis-server --port 16401 --protected-mode no --save "" --appendonly no \
  --daemonize yes --logfile /data/primary.log
redis-server --port 16402 --protected-mode no --save "" --appendonly no \
  --replicaof 127.0.0.1 16401 --daemonize yes --logfile /data/replica.log
until redis-cli -p 16401 ping >/dev/null 2>&1; do sleep 0.2; done
for port in 26401 26402 26403; do
  cat > "/data/sentinel-$port.conf" <<CONF
port $port
protected-mode no
sentinel announce-ip 127.0.0.1
sentinel monitor demo-master 127.0.0.1 16401 2
sentinel down-after-milliseconds demo-master 3000
sentinel failover-timeout demo-master 10000
sentinel parallel-syncs demo-master 1
CONF
  redis-sentinel "/data/sentinel-$port.conf" --daemonize yes --logfile "/data/sentinel-$port.log"
done
echo "demo sentinel ready: sentinels 127.0.0.1:26401-26403, master name demo-master"
exec tail -F /data/sentinel-26401.log
