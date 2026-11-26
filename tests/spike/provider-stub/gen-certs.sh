#!/bin/sh
# Regenerate the local MITM test CA and leaf certificate used by provider-stub.
#
# These certificates exist ONLY so mitm.mjs can terminate TLS locally for the
# spike harness. They have no relationship to any real service: the DB fixture
# holds "stub-key" only (see mitm.mjs).
#
# Parameters below were recovered from the certificates committed alongside this
# script (openssl x509 -text), not guessed:
#   CA       CN=9R Spike Local CA, self-signed, RSA 2048, sha256,
#            basicConstraints=critical,CA:TRUE, keyUsage=critical,keyCertSign,cRLSign
#   leaf     CN=api.anthropic.com, RSA 2048, sha256, issued by the CA,
#            SAN=DNS:api.anthropic.com,DNS:api.openai.com,DNS:provider-stub.invalid,
#            basicConstraints=CA:FALSE, keyUsage=critical,digitalSignature,keyEncipherment,
#            extendedKeyUsage=serverAuth
#   both     validity 3650 days; keys written in PKCS#8 PEM form
#
# Note on key identifiers: in the original artifacts the leaf's AKI repeats the
# leaf's own SKI (SHA1 of the leaf public key) instead of pointing at the CA.
# That is non-standard but is what the existing files contain, so the script
# reproduces it verbatim; nothing in the harness validates these fields.
#
# Generated files are git-ignored on purpose. Do not commit them.

set -eu

DIR=$(cd "$(dirname "$0")" && pwd)
cd "$DIR"

if ! command -v openssl >/dev/null 2>&1; then
  echo "gen-certs.sh: openssl not found" >&2
  exit 1
fi

DAYS=3650

echo "gen-certs.sh: generating CA"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out ca.key
openssl req -x509 -new -key ca.key -sha256 -days "$DAYS" \
  -subj "/CN=9R Spike Local CA" \
  -addext "subjectKeyIdentifier=hash" \
  -addext "authorityKeyIdentifier=keyid:always" \
  -addext "basicConstraints=critical,CA:TRUE" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" \
  -out ca.crt

echo "gen-certs.sh: generating leaf"
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out leaf.key
openssl req -new -key leaf.key -sha256 -subj "/CN=api.anthropic.com" -out leaf.csr

# openssl prints key ids as dotted-hex ("1F:2E"), which is the -addext format.
# The original leaf's AKI repeats its own SKI (see header note), so both are set
# to SHA1 of the leaf public key.
LEAF_SKI=$(openssl pkey -in leaf.key -pubout -outform DER 2>/dev/null |
  tail -c +25 | openssl dgst -sha1 -r |
  awk '{for(i=1;i<=length($1);i+=2) printf "%s%s", (i>1?":":""), toupper(substr($1,i,2))}')

cat > leaf.ext.tmp <<EXT
subjectAltName=DNS:api.anthropic.com,DNS:api.openai.com,DNS:provider-stub.invalid
basicConstraints=CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectKeyIdentifier=$LEAF_SKI
authorityKeyIdentifier=keyid
EXT

openssl x509 -req -in leaf.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
  -days "$DAYS" -sha256 -extfile leaf.ext.tmp -out leaf.pem

rm -f leaf.ext.tmp

# mitm.mjs expects a single file holding the leaf certificate and its key.
cat leaf.pem leaf.key > leaf-full.pem

echo "gen-certs.sh: wrote ca.crt ca.key ca.srl leaf.pem leaf.key leaf.csr leaf-full.pem"
