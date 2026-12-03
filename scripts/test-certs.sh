#!/usr/bin/env bash
# Test-only TLS material: a CA, a server certificate for localhost/127.0.0.1
# signed by it, a client certificate signed by it (mutual TLS), and an
# unrelated CA for negative verification tests. Generated on every machine;
# never commit the output.
#
#   scripts/test-certs.sh [DIR]     (default .test/certs)
set -euo pipefail
OUT="${1:-$(cd "$(dirname "$0")/.." && pwd)/.test/certs}"
mkdir -p "$OUT"
cd "$OUT"
if [[ -f server.pem && -f client.pem && -f ca.pem && -f other-ca.pem ]]; then
    echo "certificates exist in $OUT"
    exit 0
fi
ca_ext='basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n'
for name in ca other-ca; do
    printf "$ca_ext" > "$name.ext"
    openssl req -newkey rsa:2048 -nodes -subj "/CN=okkama-grpc $name (test only)" \
        -keyout "$name-key.pem" -out "$name.csr" 2>/dev/null
    openssl x509 -req -in "$name.csr" -signkey "$name-key.pem" -days 30 -extfile "$name.ext" \
        -out "$name.pem" 2>/dev/null
done
leaf() {
    local name="$1" usage="$2" san="$3"
    openssl req -newkey rsa:2048 -nodes -subj "/CN=$name" -keyout "$name-key.pem" -out "$name.csr" 2>/dev/null
    printf 'basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=%s\n%b' \
        "$usage" "$san" > "$name.ext"
    openssl x509 -req -in "$name.csr" -CA ca.pem -CAkey ca-key.pem -CAcreateserial -days 30 \
        -extfile "$name.ext" -out "$name.pem" 2>/dev/null
}
leaf server serverAuth 'subjectAltName=DNS:localhost,IP:127.0.0.1\n'
leaf client clientAuth ''
rm -f ./*.csr ./*.ext ca.srl
chmod 644 ./*.pem
echo "certificates written to $OUT"
