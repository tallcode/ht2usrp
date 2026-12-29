#!/usr/bin/env bash
# Exercise the actual release script with the CI packages and a local gh stub.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
cp "$root"/dist/ht2usrp_1.10.12_{amd64,arm64}.deb .
export GITHUB_REF_NAME=v1.10.12 GITHUB_SHA=tested GITHUB_REPOSITORY=example/ht2usrp
unset GH_TOKEN GITHUB_TOKEN
export PATH="$work:$PATH"

cat > gh <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
    "api repos/example/ht2usrp/commits/tags/v1.10.12")
        echo "${COMMIT:-tested}" ;;
    "release create")
        echo "$@" >> attempts
        [[ $* == *"--verify-tag --target tested"* ]]
        [[ $* == *"ht2usrp_1.10.12_amd64.deb ht2usrp_1.10.12_arm64.deb SHA256SUMS" ]]
        [[ ! -e release.json ]] || exit 1
        sha256sum --check SHA256SUMS
        sha256sum *.deb SHA256SUMS | jq -Rn '
          {tag_name:"v1.10.12", draft:false, prerelease:false,
           assets:[inputs | split("  ") | {name:.[1], state:"uploaded", digest:("sha256:"+.[0])}]}
        ' > release.json ;;
    "api repos/example/ht2usrp/releases/tags/v1.10.12")
        cat release.json ;;
    *) echo "Unexpected gh invocation: $*" >&2; exit 1 ;;
esac
STUB
chmod +x gh
publish="$root/scripts/publish-deb.sh"
reject() {
    if "$publish"; then
        echo "Unexpectedly accepted $1" >&2
        exit 1
    fi
}

COMMIT=moved reject "a moved tag"
[[ ! -e attempts ]]
"$publish"
"$publish"  # An identical, already published release is safe to retry.
cp release.json original.json
for change in '.draft = true' '.assets |= .[1:]' '.assets[1].digest = "bad"' '.assets[2].state = "new"'; do
    jq "$change" original.json > release.json
    reject "$change"
done
[[ $(wc -l < attempts) == 6 ]]
