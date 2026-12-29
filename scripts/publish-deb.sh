#!/usr/bin/env bash
# Run in the directory containing both tested packages. Never replace an asset.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
repo=${GITHUB_REPOSITORY:?}
[[ $tag =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || exit 2
version=${tag#v}
files=()
for arch in amd64 arm64; do
    deb="ht2usrp_${version}_${arch}.deb"
    test "$(dpkg-deb -f "$deb" Package)" = ht2usrp
    test "$(dpkg-deb -f "$deb" Version)" = "$version"
    test "$(dpkg-deb -f "$deb" Architecture)" = "$arch"
    files+=("$deb")
done
sha256sum "${files[@]}" > SHA256SUMS
files+=(SHA256SUMS)

check_tag() {
    # Resolve annotated and lightweight tags to commits, even on a rerun.
    local commit
    commit=$(gh api "repos/$repo/commits/tags/$tag" --jq .sha)
    if [[ $commit != "${GITHUB_SHA:?}" ]]; then
        echo "Tag $tag no longer points to the tested commit $GITHUB_SHA." >&2
        exit 1
    fi
}

check_tag
if ! gh release create "$tag" --repo "$repo" --verify-tag --target "$GITHUB_SHA" \
    --title "ht2usrp $tag" --generate-notes "${files[@]}"; then
    # A retry after a lost response can encounter an already published release.
    echo "Checking whether the exact release already exists." >&2
fi
release=$(gh api "repos/$repo/releases/tags/$tag")
jq -e --arg tag "$tag" '.tag_name == $tag and .draft == false and .prerelease == false' \
    <<< "$release" >/dev/null
for file in "${files[@]}"; do
    sum=$(sha256sum "$file")
    if ! jq -e --arg file "$file" --arg digest "sha256:${sum%% *}" \
        'any(.assets[]; .name == $file and .state == "uploaded" and .digest == $digest)' \
        <<< "$release" >/dev/null; then
        echo "Missing or mismatched asset $file. Inspect the release. No assets were replaced." >&2
        exit 1
    fi
done
check_tag
echo "Verified both Debian packages and SHA256SUMS on $tag."
