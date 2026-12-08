#!/bin/sh
# Creates "Microduck Local Signing", a self-signed code-signing identity in your login keychain,
# once per Mac. bundle-macos.sh signs with it when it is there.
#
# macOS keys the app's Bluetooth and Local Network permissions to its signature. An ad-hoc
# signature changes with every build, so each rebuild would ask for both again (and until you
# answer, duckctl waits and Wi-Fi is refused). A certificate keeps the same identity across
# builds. It is only ever trusted by this Mac, for this app: it signs nothing anyone else runs.
set -eu
name="Microduck Local Signing"
if security find-identity -p codesigning | grep -q "\"$name\""; then
  echo "\"$name\" is already in your keychain."
  exit 0
fi
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
cat > "$dir/cfg" <<EOF
[req]
distinguished_name = dn
prompt = no
x509_extensions = ext
[dn]
CN = $name
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
EOF
openssl req -x509 -newkey rsa:2048 -nodes -keyout "$dir/key.pem" -out "$dir/cert.pem" -days 3650 -config "$dir/cfg" 2>/dev/null
pass=$(openssl rand -hex 16)
# The keychain reads only the older PKCS#12 algorithms, not OpenSSL 3's defaults.
openssl pkcs12 -export -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
  -inkey "$dir/key.pem" -in "$dir/cert.pem" -name "$name" -out "$dir/id.p12" -passout "pass:$pass"
security import "$dir/id.p12" -k "$HOME/Library/Keychains/login.keychain-db" -P "$pass" -T /usr/bin/codesign
echo "Created \"$name\". Run ./scripts/bundle-macos.sh again; macOS asks for Bluetooth and Local Network one last time."
