#!/usr/bin/env bash
# Generates a throwaway CA, a server cert for "redis-tls.test" and a client cert
# into docker/tls/. Test-only material; never use for real servers.
set -euo pipefail
out="$(dirname "$0")/../docker/tls"
mkdir -p "$out"
cd "$out"
[ -f ca.crt ] && [ -f server.crt ] && [ -f client.crt ] && exit 0
openssl genrsa -out ca.key 2048 2>/dev/null
openssl req -x509 -new -key ca.key -sha256 -days 3650 -subj "/CN=KeyHarbor Test CA" -out ca.crt
openssl genrsa -out server.key 2048 2>/dev/null
openssl req -new -key server.key -subj "/CN=redis-tls.test" -out server.csr
printf "subjectAltName=DNS:redis-tls.test\nextendedKeyUsage=serverAuth\n" > server.ext
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile server.ext -out server.crt 2>/dev/null
openssl genrsa -out client.key 2048 2>/dev/null
openssl req -new -key client.key -subj "/CN=keyharbor-client" -out client.csr
printf "extendedKeyUsage=clientAuth\n" > client.ext
openssl x509 -req -in client.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 3650 -sha256 -extfile client.ext -out client.crt 2>/dev/null
# Second, unrelated CA to prove verification rejects unknown issuers.
openssl genrsa -out other-ca.key 2048 2>/dev/null
openssl req -x509 -new -key other-ca.key -sha256 -days 3650 -subj "/CN=Untrusted CA" -out other-ca.crt
chmod 644 ./*.key
rm -f ./*.csr ./*.ext ./*.srl
echo "test certificates written to $out"
