#!/bin/sh
# Throwaway certificates for the TLS live tests, into $1 (the compose file mounts .certs/ there).
# Kept when they all exist: delete the folder to make new ones. They're made in a temporary
# folder and moved in at the end, so a run that fails halfway leaves nothing that looks complete.
#   ca.crt / ca.key            the CA of the servers and of the client certificate
#   server.crt / server.key    for 127.0.0.1 and localhost; server.pem = both (MongoDB)
#   client.crt / client.key    CN=postgres (the Postgres user it logs in as), PKCS#8
#   client-rsa.key             the same key as PKCS#1
#   client-enc.key             the same key with a passphrase (rgpass)
#   rogue.crt / rogue.key      self-signed: another CA's certificate, refused by the servers
set -eu
out=$1
files="ca.crt ca.key server.crt server.key server.pem client.crt client.key client-rsa.key client-enc.key rogue.crt rogue.key"
complete=1
for f in $files; do [ -s "$out/$f" ] || complete=0; done
[ $complete = 1 ] && { echo "certificates already in $out"; exit 0; }
mkdir -p "$out"
# Inside $out (a mounted folder): the final mv is then a rename on the same file system.
tmp=$(mktemp -d "$out/.gen.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
days=3650
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.crt -days $days -subj "/CN=RustGrip test CA" \
  -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"

leaf() { # name, subject, extensions
  openssl req -newkey rsa:2048 -nodes -keyout "$1.key" -out "$1.csr" -subj "$2"
  printf '%s\n' "$3" > "$1.ext"
  openssl x509 -req -in "$1.csr" -CA ca.crt -CAkey ca.key -CAcreateserial -out "$1.crt" -days $days -extfile "$1.ext"
  rm "$1.csr" "$1.ext"
}
leaf server "/CN=localhost" "basicConstraints=CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
subjectAltName=IP:127.0.0.1,DNS:localhost"
leaf client "/CN=postgres" "basicConstraints=CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=clientAuth"
openssl pkey -in client.key -out client.key.p8 && mv client.key.p8 client.key
openssl rsa -in client.key -traditional -out client-rsa.key
openssl pkey -in client.key -aes256 -passout pass:rgpass -out client-enc.key
cat server.crt server.key > server.pem
openssl req -x509 -newkey rsa:2048 -nodes -keyout rogue.key -out rogue.crt -days $days -subj "/CN=postgres" \
  -addext "basicConstraints=critical,CA:TRUE"
rm -f ca.srl
# Readable by the servers' users and by the tests (they're throwaway).
chmod 644 ./*
mv -f ./* "$out"/
chmod 755 "$out"
echo "certificates written to $out"
