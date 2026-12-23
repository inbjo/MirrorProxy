#!/usr/bin/env bash
set -Eeuo pipefail

# Runs real public-client protocol checks against one temporary MirrorProxy
# instance. It deliberately uses isolated homes/caches and never changes the
# caller's package-manager configuration.

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
select_available_port() {
  python3 -c 'import socket
with socket.socket() as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])'
}

port="${MIRRORPROXY_SMOKE_PORT:-$(select_available_port)}"
base="http://127.0.0.1:${port}"
startup_timeout="${MIRRORPROXY_SMOKE_STARTUP_TIMEOUT:-300}"

if [[ ! "${startup_timeout}" =~ ^[1-9][0-9]*$ ]]; then
  printf 'MIRRORPROXY_SMOKE_STARTUP_TIMEOUT must be a positive integer, got %s\n' "${startup_timeout}" >&2
  exit 2
fi

work="$(mktemp -d)"
config="${work}/mirrorproxy.toml"
server_log="${work}/server.log"
pid=""

cleanup() {
  if [[ -n "${pid}" ]]; then
    kill "${pid}" 2>/dev/null || true
  fi
  rm -rf "${work}"
}
trap cleanup EXIT

print_server_log() {
  if [[ -s "${server_log}" ]]; then
    printf '%s\n' '--- MirrorProxy server log ---' >&2
    cat "${server_log}" >&2
    printf '%s\n' '--- end MirrorProxy server log ---' >&2
  else
    printf 'MirrorProxy server log is empty: %s\n' "${server_log}" >&2
  fi
}

report_failure() {
  local exit_code=$?
  local line="${BASH_LINENO[0]}"
  local command="${BASH_COMMAND}"

  printf 'client smoke failed at line %s (exit %s): %s\n' \
    "${line}" "${exit_code}" "${command}" >&2
  print_server_log
  if [[ "${GITHUB_ACTIONS:-}" == "true" ]]; then
    printf '::error title=Client smoke failed::line %s, exit %s: %s\n' \
      "${line}" "${exit_code}" "${command}"
  fi
  exit "${exit_code}"
}

trap report_failure ERR

wait_for_server() {
  local deadline=$((SECONDS + startup_timeout))
  local exit_code

  while (( SECONDS < deadline )); do
    if curl --fail --silent "${base}/healthz" >/dev/null 2>&1; then
      return 0
    fi

    if ! kill -0 "${pid}" 2>/dev/null; then
      if wait "${pid}"; then
        exit_code=0
      else
        exit_code=$?
      fi
      printf 'MirrorProxy exited with code %s before becoming healthy at %s\n' "${exit_code}" "${base}" >&2
      print_server_log
      return 1
    fi

    sleep 0.25
  done

  printf 'MirrorProxy did not become healthy at %s within %s seconds\n' "${base}" "${startup_timeout}" >&2
  print_server_log
  return 1
}

smoke_curl() {
  curl \
    --fail \
    --silent \
    --show-error \
    --retry 3 \
    --retry-delay 2 \
    --retry-all-errors \
    --output /dev/null \
    "$1"
}

smoke_public_oci_image() {
  local name="$1"
  local repository="$2"
  local tag="$3"
  local prefix="${base}/v2/${repository}"
  local manifest="${work}/${name}-manifest.json"
  local child_manifest="${work}/${name}-child-manifest.json"
  local config_blob="${work}/${name}-config"
  local media_type child_digest config_digest actual_digest

  curl --fail --silent --show-error --retry 3 --retry-all-errors \
    --header 'Accept: application/vnd.oci.image.index.v1+json, application/vnd.docker.distribution.manifest.list.v2+json, application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
    --output "${manifest}" "${prefix}/manifests/${tag}"
  media_type="$(jq --raw-output '.mediaType // empty' "${manifest}")"
  if [[ "${media_type}" == *index* || "${media_type}" == *manifest.list* ]]; then
    child_digest="$(jq --raw-output '.manifests[] | select(.platform.os == "linux" and .platform.architecture == "amd64") | .digest' "${manifest}" | head -n 1)"
    test -n "${child_digest}"
    curl --fail --silent --show-error --retry 3 --retry-all-errors \
      --header 'Accept: application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json' \
      --output "${child_manifest}" "${prefix}/manifests/${child_digest}"
    manifest="${child_manifest}"
  fi
  config_digest="$(jq --raw-output '.config.digest // empty' "${manifest}")"
  test -n "${config_digest}"
  curl --fail --silent --show-error --retry 3 --retry-all-errors \
    --output "${config_blob}" "${prefix}/blobs/${config_digest}"
  actual_digest="sha256:$(sha256sum "${config_blob}" | awk '{print $1}')"
  test "${actual_digest}" = "${config_digest}"
}

cat >"${config}" <<EOF
listen_addr = "127.0.0.1:${port}"
database_path = "${work}/mirrorproxy.sqlite3"
public_base_url = "${base}"
enabled_proxies = ["github", "composer", "oci", "npm", "nvm", "opam", "go", "crates", "pypi", "cpan", "rubygems", "maven", "nuget", "cran", "hackage", "julia", "luarocks", "cocoapods", "pub", "anaconda", "texlive", "rustup", "elpa", "nix", "guix", "flatpak", "homebrew", "os"]

[upstreams]
github = "https://github.com"
github_raw = "https://raw.githubusercontent.com"
packagist = "https://repo.packagist.org"
docker_hub = "https://registry-1.docker.io"
ghcr = "https://ghcr.io"
quay = "https://quay.io"
kubernetes = "https://registry.k8s.io"
gcr = "https://gcr.io"
mcr = "https://mcr.microsoft.com"
elastic = "https://docker.elastic.co"
gitlab = "https://registry.gitlab.com"
nvcr = "https://nvcr.io"
oracle = "https://container-registry.oracle.com"
npm = "https://registry.npmjs.org"
go_proxy = "https://proxy.golang.org"
crates_index = "https://index.crates.io"
crates_api = "https://crates.io"
pypi_simple = "https://pypi.org/simple"
pypi_files = "https://files.pythonhosted.org"
cpan = "https://cpan.metacpan.org"
rubygems = "https://rubygems.org"
maven = "https://maven-central.storage-download.googleapis.com/maven2"
nuget = "https://api.nuget.org"
cran = "https://cloud.r-project.org"
hackage = "https://hackage.haskell.org"
luarocks = "https://luarocks.org"
EOF

cd "${root}"
if [[ -n "${MIRRORPROXY_SMOKE_SERVER_BINARY:-}" ]]; then
  "${MIRRORPROXY_SMOKE_SERVER_BINARY}" --config "${config}" >"${server_log}" 2>&1 &
else
  cargo run --locked --quiet --package mirrorproxy-server --bin mirrorproxy-server -- \
    --config "${config}" >"${server_log}" 2>&1 &
fi
pid=$!
wait_for_server

smoke_composer() (
  mkdir "${work}/composer"
  cd "${work}/composer"
  export COMPOSER_HOME="${work}/composer-home" COMPOSER_CACHE_DIR="${work}/composer-cache"
  composer init --no-interaction --name mirrorproxy/client-smoke >/dev/null
  composer config secure-http false
  composer config repositories.packagist composer "${base}/composer/"
  composer require 'monolog/monolog:^3' --no-interaction --no-progress --no-plugins --no-scripts -vvv >composer.log 2>&1
  grep -Fq "Downloading ${base}/composer/p2/monolog/monolog.json" composer.log
  python3 - "$base" <<'PYTHON'
import json
from pathlib import Path
import sys

packages = json.loads(Path("composer.lock").read_text())["packages"]
url = next(p["dist"]["url"] for p in packages if p["name"] == "monolog/monolog")
if not url.startswith(sys.argv[1] + "/https://api.github.com/"):
    raise SystemExit("Composer lock bypasses the GitHub proxy")
if "Downloading " + url not in Path("composer.log").read_text():
    raise SystemExit("Composer did not download the locked archive through MirrorProxy")
PYTHON
  test -s vendor/monolog/monolog/src/Monolog/Logger.php
)

if [[ "${MIRRORPROXY_SMOKE_COMPOSER_ONLY:-0}" == "1" ]]; then
  smoke_composer
  echo "Composer metadata, lock URL and archive download passed"
  exit 0
fi

if [[ "${MIRRORPROXY_SMOKE_OCI_ONLY:-0}" == "1" ]]; then
  command -v jq >/dev/null
  smoke_public_oci_image gitlab \
    registry.gitlab.com/gitlab-org/gitlab-runner/gitlab-runner-helper x86_64-latest
  smoke_public_oci_image nvcr nvcr.io/nvidia/cuda 12.6.0-base-ubuntu22.04
  smoke_public_oci_image oracle container-registry.oracle.com/os/oraclelinux 9-slim
  printf '%s\n' 'public OCI smoke passed: gitlab-oci nvcr-oci oracle-oci'
  exit 0
fi

git clone --quiet --depth 1 "${base}/https://github.com/octocat/Hello-World.git" "${work}/git-clone"
test -f "${work}/git-clone/README"
npm install --ignore-scripts --no-save --prefix "${work}/npm" --registry "${base}/npm/" is-number@7.0.0 >/dev/null
mkdir "${work}/yarn"
(
  cd "${work}/yarn"
  yarn add --ignore-scripts --registry "${base}/npm/" is-number@7.0.0 >/dev/null
)
mkdir "${work}/pnpm"
(
  cd "${work}/pnpm"
  pnpm add --ignore-scripts --registry "${base}/npm/" is-number@7.0.0 >/dev/null
)
GOPROXY="${base}/goproxy,direct" GOMODCACHE="${work}/gomodcache" go list -m github.com/gorilla/mux@v1.8.1 >/dev/null
mkdir -p "${work}/cargo/.cargo" "${work}/cargo/src"
touch "${work}/cargo/src/lib.rs"
cat >"${work}/cargo/Cargo.toml" <<EOF
[package]
name = "mirrorproxy-client-smoke"
version = "0.1.0"
edition = "2021"
[dependencies]
bytes = "1.10.1"
EOF
cat >"${work}/cargo/.cargo/config.toml" <<EOF
[source.crates-io]
replace-with = "mirrorproxy"
[source.mirrorproxy]
registry = "sparse+${base}/crates-index/"
EOF
(
  cd "${work}/cargo"
  CARGO_HOME="${work}/cargo-home" cargo fetch >/dev/null
)
PIP_CACHE_DIR="${work}/pip-cache" pip download --no-deps --dest "${work}/pip" --index-url "${base}/pypi/simple/" idna==3.10 >/dev/null
command -v cpanm >/dev/null
cpanm --mirror "${base}/cpan/" --mirror-only --notest --local-lib-contained "${work}/cpan" Try::Tiny >/dev/null
gem install rake --version 13.2.1 --no-document --clear-sources --source "${base}/rubygems/" --install-dir "${work}/gems" >/dev/null
mkdir -p "${work}/maven"
cat >"${work}/maven/settings.xml" <<EOF
<settings><mirrors><mirror><id>mirrorproxy</id><url>${base}/maven/</url><mirrorOf>central</mirrorOf></mirror></mirrors></settings>
EOF
mvn -s "${work}/maven/settings.xml" -Dmaven.repo.local="${work}/m2" dependency:get -Dartifact=org.apache.commons:commons-lang3:3.14.0 -q
dotnet new classlib --output "${work}/nuget" --no-restore >/dev/null
cat >"${work}/nuget/NuGet.Config" <<EOF
<configuration>
  <packageSources>
    <clear />
    <add key="mirrorproxy" value="${base}/nuget/v3/index.json" protocolVersion="3" allowInsecureConnections="true" />
  </packageSources>
</configuration>
EOF
NUGET_PACKAGES="${work}/nuget-packages" dotnet add "${work}/nuget/nuget.csproj" package Newtonsoft.Json --version 13.0.3 --source "${base}/nuget/v3/index.json" --no-restore >/dev/null
NUGET_PACKAGES="${work}/nuget-packages" dotnet restore "${work}/nuget/nuget.csproj" --configfile "${work}/nuget/NuGet.Config" >/dev/null
mkdir -p "${work}/r-library"
R_LIBS_USER="${work}/r-library" Rscript -e 'install.packages("digest", repos = commandArgs(TRUE)[1], lib = Sys.getenv("R_LIBS_USER"), quiet = TRUE)' "${base}/cran/"
mkdir -p "${work}/hackage"
cat >"${work}/hackage/config" <<EOF
remote-repo-cache: ${work}/hackage/packages
repository mirrorproxy
  url: ${base}/hackage/
  secure: False
EOF
CABAL_CONFIG="${work}/hackage/config" cabal update mirrorproxy >/dev/null
CABAL_CONFIG="${work}/hackage/config" cabal get --destdir="${work}/hackage/source" base-orphans >/dev/null
luarocks --server "${base}/luarocks/" --tree "${work}/luarocks" install luafilesystem 1.8.0-1 >/dev/null
smoke_composer

if [[ "${MIRRORPROXY_SMOKE_DOCKER:-0}" == "1" ]]; then
  docker pull "127.0.0.1:${port}/library/busybox:1.36.1" >/dev/null
fi

if [[ "${MIRRORPROXY_SMOKE_OCI_PUBLIC:-0}" == "1" ]]; then
  command -v jq >/dev/null
  smoke_public_oci_image gitlab \
    registry.gitlab.com/gitlab-org/gitlab-runner/gitlab-runner-helper x86_64-latest
  smoke_public_oci_image nvcr nvcr.io/nvidia/cuda 12.6.0-base-ubuntu22.04
  smoke_public_oci_image oracle container-registry.oracle.com/os/oraclelinux 9-slim
fi

if [[ "${MIRRORPROXY_SMOKE_NATIVE_EXTENDED:-0}" == "1" ]]; then
  command -v brew >/dev/null
  command -v nix >/dev/null
  command -v rustup >/dev/null

  client="${MIRRORPROXY_SMOKE_CLIENT_BINARY:-${root}/target/debug/mirrorproxy}"
  if [[ -z "${MIRRORPROXY_SMOKE_CLIENT_BINARY:-}" ]]; then
    cargo build --locked --quiet --package mirrorproxy-cli --bin mirrorproxy
  fi

  lua_home="${work}/lua-home"
  "${client}" set lua --mirror mirrorproxy --base-url "${base}" --config-root "${lua_home}" >/dev/null
  HOME="${lua_home}" luarocks --tree "${work}/luarocks-configured" install luafilesystem 1.8.0-1 >/dev/null
  "${client}" reset lua --config-root "${lua_home}" >/dev/null

  nix_home="${work}/nix-home"
  "${client}" set nix --mirror mirrorproxy --base-url "${base}" --config-root "${nix_home}" >/dev/null
  NIX_USER_CONF_FILES="${nix_home}/.config/nix/nix.conf" \
    nix --extra-experimental-features nix-command config show substituters |
    grep --fixed-strings "${base}/nix" >/dev/null
  nix --extra-experimental-features nix-command store ping --store "${base}/nix/" >/dev/null
  "${client}" reset nix --config-root "${nix_home}" >/dev/null

  brew_home="${work}/brew-home"
  "${client}" set homebrew --mirror mirrorproxy --base-url "${base}" --config-root "${brew_home}" >/dev/null
  HOME="${brew_home}" HOMEBREW_CACHE="${work}/homebrew-cache" brew fetch --force-bottle hello >/dev/null
  "${client}" reset homebrew --config-root "${brew_home}" >/dev/null

  RUSTUP_DIST_SERVER="${base}/rustup" \
    RUSTUP_UPDATE_ROOT="${base}/rustup/rustup" \
    rustup check >/dev/null
fi
if [[ "${MIRRORPROXY_SMOKE_OCI_PUBLIC:-0}" == "1" ]]; then
  smoke_targets+=" gitlab-oci nvcr-oci oracle-oci"
fi

# Some adapters do not have a lightweight client available on every CI image.
# Exercise their real public protocol entry points through the running proxy so
# route wiring, upstream selection, streaming, and path validation stay covered.
if [[ "${MIRRORPROXY_SMOKE_EXTENDED:-0}" == "1" ]]; then
  smoke_curl "${base}/nvm/index.json"
  smoke_curl "${base}/opam/repo"
  smoke_curl "${base}/rustup/dist/channel-rust-stable.toml"
  smoke_curl "${base}/julia/registries"
  smoke_curl "${base}/cocoapods/all_pods_versions_2_0_0.txt"
  smoke_curl "${base}/pub/api/packages/http"
  smoke_curl "${base}/anaconda/main/noarch/repodata.json"
  smoke_curl "${base}/texlive/tlpkg/texlive.tlpdb"
  smoke_curl "${base}/elpa/archive-contents"
  smoke_curl "${base}/nix/nix-cache-info"
  smoke_curl "${base}/guix/nix-cache-info"
  smoke_curl "${base}/flatpak/summary"
  smoke_curl "${base}/homebrew/curl/tags/list"
  smoke_curl "${base}/os/debian/dists/stable/Release"
fi

smoke_targets=""
if [[ "${MIRRORPROXY_SMOKE_DOCKER:-0}" == "1" ]]; then
  smoke_targets+=" docker"
fi
if [[ "${MIRRORPROXY_SMOKE_NATIVE_EXTENDED:-0}" == "1" ]]; then
  smoke_targets+=" configured-luarocks nix homebrew rustup"
fi
printf 'client smoke passed: git npm yarn pnpm go cargo pip cpanm rubygems maven nuget cran cabal luarocks composer%s\n' \
  "${smoke_targets}"
