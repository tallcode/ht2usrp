#!/usr/bin/env bash
# Build in a disposable copy. Neither a tag nor dpkg-buildpackage changes
# the checkout, and successive test versions can reuse Cargo's target dir.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
arch=$(dpkg --print-architecture)
case "$arch" in
    amd64|arm64) ;;
    *) echo "Unsupported Debian architecture: $arch" >&2; exit 1 ;;
esac

source_version=$(dpkg-parsechangelog -S Version)
tag=${1-v$source_version}
# dpkg compares numeric components by value. Never publish two spellings
# of the same version (for example, 1.02.3 and 1.2.3).
if (( $# > 1 )) || [[ ! $tag =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    echo 'Usage: scripts/build-deb.sh [vX.Y.Z]' >&2
    exit 2
fi
version=${tag#v}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/src"
cp -a Cargo.toml Cargo.lock build.rs Makefile LICENSE README.md README.en.md docs \
    ht2usrp.service debian config src tests "$work/src/"
export CARGO_TARGET_DIR="$root/target/deb"
(
    cd "$work/src"
    sed -i "1s/($source_version)/($version)/" debian/changelog
    test "$(dpkg-parsechangelog -S Version)" = "$version"
    dpkg-buildpackage --build=binary --no-sign
)
name="ht2usrp_${version}_${arch}.deb"
test "$(dpkg-deb -f "$work/$name" Version)" = "$version"
install -Dm644 "$work/$name" "dist/$name"
(cd dist && sha256sum "$name" > "$name.sha256")
echo "Built dist/$name and dist/$name.sha256"
