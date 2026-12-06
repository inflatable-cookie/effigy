#!/bin/sh
# A fixture issuer that never changes the user's trust store.
set -eu
umask 077

case "${1-}" in
    -help) exit 0 ;;
    -install)
        if [ -n "${EFFECT_LOG-}" ]; then printf '%s %s\n' "$0" "$*" >> "$EFFECT_LOG"; fi
        exit 97
        ;;
esac
if [ -f "$HOME/mkcert-blocked" ]; then exit 98; fi
if [ -z "${CAROOT-}" ] || [ "$CAROOT" = "${FOREIGN_CAROOT-}" ]; then
    if [ -n "${EFFECT_LOG-}" ]; then printf '%s unexpected CAROOT=%s\n' "$0" "${CAROOT-}" >> "$EFFECT_LOG"; fi
    exit 97
fi

cert=
key=
domain=
while [ "$#" -gt 0 ]; do
    case "$1" in
        -cert-file) cert=$2; shift 2 ;;
        -key-file) key=$2; shift 2 ;;
        *) domain=$1; shift ;;
    esac
done
[ -n "$cert" ] && [ -n "$key" ] && [ -n "$domain" ] || exit 97

mkdir -p "$CAROOT"
signing=$(mktemp -d "${cert}.issuer.XXXXXX")
trap 'rm -rf "$signing"' EXIT
if [ ! -f "$CAROOT/rootCA.pem" ] || [ ! -f "$CAROOT/rootCA-key.pem" ]; then
    cat > "$signing/root.cnf" <<'CONFIG'
[req]
distinguished_name = dn
x509_extensions = v3_ca
prompt = no
[dn]
CN = Effigy disposable fixture CA
[v3_ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
CONFIG
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -sha256 -days 3650 \
        -keyout "$CAROOT/rootCA-key.pem" -out "$CAROOT/rootCA.pem" -config "$signing/root.cnf"
fi

touch "$signing/index"
openssl rand -hex 16 > "$signing/serial"
cat > "$signing/leaf.cnf" <<CONFIG
[req]
distinguished_name = dn
prompt = no
[dn]
CN = $domain
[issuer]
database = "$signing/index"
serial = "$signing/serial"
new_certs_dir = "$signing"
default_md = sha256
policy = names
[names]
commonName = supplied
[leaf]
subjectAltName = DNS:$domain
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = serverAuth
CONFIG
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -sha256 \
    -keyout "$key" -out "$signing/leaf.csr" -config "$signing/leaf.cnf"
# The host checks against the timestamp it sampled before calling the issuer.
openssl ca -batch -notext -name issuer -config "$signing/leaf.cnf" -extensions leaf \
    -startdate 20200101000000Z -days 365 -cert "$CAROOT/rootCA.pem" \
    -keyfile "$CAROOT/rootCA-key.pem" -in "$signing/leaf.csr" -out "$cert"
if [ -n "${MKCERT_CALLS-}" ]; then printf '%s|%s\n' "$CAROOT" "$domain" >> "$MKCERT_CALLS"; fi
