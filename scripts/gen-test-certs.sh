#!/usr/bin/env bash
# Generates a throwaway CA, a server cert for "redis-tls.test" and a client cert
# into docker/tls/. Test-only material; never use for real servers.
set -euo pipefail
out="$(dirname "$0")/../docker/tls"
mkdir -p "$out"
cd "$out"
if [ ! -f ca.crt ] || [ ! -f server.crt ] || [ ! -f client.crt ]; then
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
fi
cd - >/dev/null

# SSH client keys for the bastion fixture: one plain, one passphrase-protected.
ssh_out="$(dirname "$0")/../docker/ssh"
mkdir -p "$ssh_out"
if [ ! -f "$ssh_out/id_plain" ]; then
  ssh-keygen -q -t ed25519 -N "" -C kh-test-plain -f "$ssh_out/id_plain"
  ssh-keygen -q -t ed25519 -N "kh-key-pass" -C kh-test-pass -f "$ssh_out/id_pass"
  cat "$ssh_out/id_plain.pub" "$ssh_out/id_pass.pub" > "$ssh_out/authorized_keys"
  chmod 600 "$ssh_out/id_plain" "$ssh_out/id_pass"   # ssh-add refuses readable private keys
  chmod 644 "$ssh_out"/*.pub "$ssh_out/authorized_keys"
  echo "ssh test keys written to $ssh_out"
fi
