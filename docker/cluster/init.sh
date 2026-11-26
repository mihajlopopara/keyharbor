#!/bin/sh
# Forms the 3 primary + 3 replica cluster once all nodes answer. Idempotent.
set -e
nodes=""
for i in 1 2 3 4 5 6; do
  h="redis-cluster-$i"
  until redis-cli -h "$h" ping >/dev/null 2>&1; do sleep 0.5; done
  nodes="$nodes $(getent hosts "$h" | awk '{print $1}'):6379"
done
if redis-cli -h redis-cluster-1 cluster info | grep -q 'cluster_state:ok'; then
  echo "cluster already formed"; exit 0
fi
yes yes | redis-cli --cluster create $nodes --cluster-replicas 1
until redis-cli -h redis-cluster-1 cluster info | grep -q 'cluster_state:ok'; do sleep 0.5; done
echo "cluster ready"
