#!/bin/sh
# One Redis Cluster node announcing its compose hostname (reachable by name
# from other containers), so CLUSTER SLOTS/NODES report resolvable endpoints.
exec redis-server --port 6379 --cluster-enabled yes --cluster-config-file /data/nodes.conf \
  --cluster-node-timeout 3000 --appendonly no --save "" \
  --cluster-announce-hostname "$(hostname)" --cluster-preferred-endpoint-type hostname
