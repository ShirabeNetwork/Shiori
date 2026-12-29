#!/bin/sh
# Optional reproduction of the two SampleTestFiles datasets. Requires Node 24.
# This explicitly runs third-party generator JS. Never used by cargo build/test.
set -eu
cd "$(dirname "$0")"
mkdir -p local
out="$(pwd -P)/local"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
node_bin="$(command -v node)"
cd "$tmp"
base=https://www.sampletestfiles.com/assets/gen
curl --fail --silent --show-error --location "$base/stf-gen.ffa4f7b7a6.js?v=17" -o stf-gen.js
curl --fail --silent --show-error --location "$base/stf-more.25e68da13b.js?v=17" -o stf-more.js
# The site's streaming branch stops after 128 KiB of records and pads
# the rest with comments. Raise its 32 MiB threshold for the dense variant.
sed 's/,L=32\*F,P=1024\*F,/,L=128*F,P=1024*F,/' stf-more.js > expanded.js
generate() {
    if [ -e "$out/$2" ]; then
        printf 'Keeping %s\n' "$out/$2"
        return
    fi
    env -i "$node_bin" --permission --allow-fs-read="$(pwd -P)" -e '
      const fs = require("node:fs");
      require(process.argv[1]).open({format:"toml",bytes:100*1024*1024}).then(r => {
        for (let b; (b = r.next());) {
          let i = 0;
          while (i < b.length) i += fs.writeSync(1,b,i,b.length-i);
        }
        console.error(r.info().text);
      });' "./$1" > "$2"
    mv "$2" "$out/$2"
}
generate expanded.js records-100m.toml
generate stf-more.js padded-100m.toml
