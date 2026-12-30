#!/usr/bin/env bash
# Installs the Evidence runtime (Node.js, flow-runner npm deps, Playwright Chromium headless shell,
# and non-root Debian shared libraries) into /toolchains/evidence/current without requiring root.
set -euo pipefail
# shellcheck source=docker/toolchains/lib.sh
. "$(dirname "$0")/lib.sh"

NODE_DIST="https://nodejs.org/dist"
NODE_VERSION="${QGATE_EVIDENCE_NODE_VERSION:-22.14.0}"
FLOW_RUNNER_SRC="${QGATE_FLOW_RUNNER_SRC:-/opt/qgate/flow-runner}"

[[ "$NODE_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || qg_die "QGATE_EVIDENCE_NODE_VERSION='$NODE_VERSION' must be exact semver (e.g. 22.14.0)"
[[ -f "$FLOW_RUNNER_SRC/package.json" && -f "$FLOW_RUNNER_SRC/package-lock.json" ]] \
  || qg_die "flow-runner manifests missing in $FLOW_RUNNER_SRC"

stage() {
  printf '[evidence] stage=%s %s\n' "$1" "$2" >&2
}

qg_workdir evidence
arch="$(qg_arch_for node)"
staged="$QG_WORK_DIR/staged"
mkdir -p "$staged/node" "$staged/runner" "$staged/browsers" "$staged/libs"

stage node "downloading Node.js v$NODE_VERSION ($arch)"
archive="node-v$NODE_VERSION-linux-$arch.tar.xz"
qg_fetch "$NODE_DIST/v$NODE_VERSION/$archive" "$QG_WORK_DIR/$archive"
qg_fetch "$NODE_DIST/v$NODE_VERSION/SHASUMS256.txt" "$QG_WORK_DIR/SHASUMS256.txt"
expected="$(awk -v name="$archive" '$2 == name { print $1 }' "$QG_WORK_DIR/SHASUMS256.txt")"
qg_verify_checksum sha256 "$QG_WORK_DIR/$archive" "$expected" || qg_die "Node.js download failed verification"
qg_extract_tar "$QG_WORK_DIR/$archive" "$staged/node"

node_bin="$staged/node/bin/node"
npm_bin="$staged/node/bin/npm"

stage npm "installing flow-runner dependencies"
cp "$FLOW_RUNNER_SRC/package.json" "$FLOW_RUNNER_SRC/package-lock.json" "$staged/runner/"
cp -r "$FLOW_RUNNER_SRC/src" "$staged/runner/src"
(
  cd "$staged/runner"
  PATH="$staged/node/bin:$PATH" "$npm_bin" ci --omit=dev --ignore-scripts --no-audit --no-fund
)

playwright_version="$(jq -r '.dependencies.playwright // "unknown"' "$FLOW_RUNNER_SRC/package.json")"

stage chromium "downloading Playwright Chromium headless shell"
PLAYWRIGHT_BROWSERS_PATH="$staged/browsers" \
  PATH="$staged/node/bin:$PATH" \
  "$node_bin" "$staged/runner/node_modules/.bin/playwright" install chromium-headless-shell

stage libs "downloading Chromium shared libraries without root"
apt_work="$QG_WORK_DIR/apt"
mkdir -p "$apt_work/lists/partial" "$apt_work/cache/archives/partial" "$apt_work/debs" "$apt_work/apt.conf.d"
apt_opts=(
  -o "Dir::State=$apt_work"
  -o "Dir::State::lists=$apt_work/lists"
  -o "Dir::State::status=/var/lib/dpkg/status"
  -o "Dir::Cache=$apt_work/cache"
  -o "Dir::Cache::archives=$apt_work/cache/archives"
  -o "Dir::Etc::sourcelist=/etc/apt/sources.list"
  -o "Dir::Etc::sourceparts=/etc/apt/sources.list.d"
  -o "Dir::Etc::parts=$apt_work/apt.conf.d"
  -o "APT::Get::List-Cleanup=0"
)
apt-get "${apt_opts[@]}" update -qq

seed_pkgs=(
  libnss3 libnspr4 libatk1.0-0 libatk-bridge2.0-0 libcups2 libdrm2 libdbus-1-3
  libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 libxrandr2 libgbm1
  libasound2 libpango-1.0-0 libcairo2 libexpat1 libglib2.0-0 libfontconfig1
  fonts-liberation libxcb1 libx11-6 libxext6 libxshmfence1 libudev1
)

# Chromium runs in another container than this script, so only the C runtime of the shared base image counts as present.
base_file="$apt_work/base.txt"
printf '%s\n' gcc-12-base libc6 libgcc-s1 libstdc++6 | sort -u > "$base_file"

candidates_file="$apt_work/candidates.txt"
apt-cache "${apt_opts[@]}" depends --recurse --no-recommends --no-suggests \
  --no-conflicts --no-breaks --no-replaces --no-enhances "${seed_pkgs[@]}" \
  | awk '/^[[:alnum:]][[:alnum:].+:-]*$/ { sub(/:.*/, "", $1); print $1 }' \
  | awk '/^(lib|fonts-|zlib1g$|shared-mime-info$)/' \
  | sort -u \
  | comm -23 - "$base_file" > "$candidates_file"

# Keep only concrete (non-virtual) packages present in the APT cache.
mapfile -t real_pkgs < <(
  if [[ -s "$candidates_file" ]]; then
    xargs -a "$candidates_file" apt-cache "${apt_opts[@]}" policy \
      | awk '/^[^ ]+:$/ { pkg=substr($1, 1, length($1)-1) } /Candidate: / && $2 != "(none)" { print pkg }' \
      | sort -u
  fi
)

if (( ${#real_pkgs[@]} > 0 )); then
  (
    cd "$apt_work/debs"
    apt-get "${apt_opts[@]}" download -qq "${real_pkgs[@]}" \
      || qg_die "failed to download one or more Debian packages for Chromium"
  )
  for deb in "$apt_work/debs"/*.deb; do
    [[ -f "$deb" ]] || qg_die "no .deb packages downloaded for Chromium"
    dpkg-deb -x "$deb" "$staged/libs"
  done
fi

mkdir -p "$staged/libs/etc/fonts"
cat > "$staged/libs/etc/fonts/qgate-fonts.conf" <<EOF
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir>${QGATE_TOOLCHAINS_DIR:-/toolchains}/evidence/current/libs/usr/share/fonts</dir>
  <cachedir>/tmp/qgate-fontconfig</cachedir>
  <match target="pattern">
    <test name="family" qual="any"><string>serif</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Serif</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Times New Roman</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Serif</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Times</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Serif</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Georgia</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Serif</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>sans-serif</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Sans</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>system-ui</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Sans</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Arial</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Sans</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Helvetica</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Sans</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Verdana</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Sans</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>monospace</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Mono</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Courier New</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Mono</string></edit>
  </match>
  <match target="pattern">
    <test name="family" qual="any"><string>Courier</string></test>
    <edit name="family" mode="assign" binding="same"><string>Liberation Mono</string></edit>
  </match>
</fontconfig>
EOF

stage verify "checking that Chromium finds every library in the component"
shell_bin="$(find "$staged/browsers" -type f -name chrome-headless-shell | head -n 1)"
[[ -n "$shell_bin" ]] || qg_die "Chromium headless shell is missing after the download"
lib_dirs="$(find "$staged"/libs/usr/lib/*-linux-gnu "$staged"/libs/lib/*-linux-gnu -maxdepth 1 -type d \( -name '*-linux-gnu' -o -name nss \) | paste -sd: -)"
missing_libs="$(LD_LIBRARY_PATH="$lib_dirs" ldd "$shell_bin" | awk -v root="$staged/libs/" '
  $2 == "=>" && index($3, root) != 1 \
    && $1 !~ /^(libc|libm|libdl|libpthread|librt|libresolv|libgcc_s|libstdc\+\+)\.so/ { print $1 }')"
[[ -z "$missing_libs" ]] || qg_die "Chromium libraries missing from the component: ${missing_libs//$'\n'/ }"

stage verify "writing manifest and committing component"
jq -n \
  --arg node_version "$NODE_VERSION" \
  --arg playwright_version "$playwright_version" \
  --arg arch "$arch" \
  --arg fingerprint "$(cat "$0" "$FLOW_RUNNER_SRC/package-lock.json" | sha256sum | cut -d' ' -f1)" \
  '{node_version: $node_version, playwright_version: $playwright_version, arch: $arch, fingerprint: $fingerprint, ready: true}' \
  > "$staged/manifest.json"

qg_commit_install evidence "$playwright_version" "$staged" "$playwright_version"
stage done "evidence runtime ready (node $NODE_VERSION, playwright $playwright_version, $arch)"
