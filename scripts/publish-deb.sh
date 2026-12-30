#!/usr/bin/env bash
# Run in the directory containing both tested packages. Never replace an asset.
set -euo pipefail
tag=${GITHUB_REF_NAME:?}
repo=${GITHUB_REPOSITORY:?}
expected_commit=${GITHUB_SHA:?}
[[ $tag =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || exit 2
version=${tag#v}
files=()
for arch in amd64 arm64; do
    deb="ht2usrp_${version}_${arch}.deb"
    # Compare the complete line, including the expected basename. Never read
    # arbitrary paths supplied by a downloaded checksum file.
    if ! sha256sum "$deb" | cmp - "$deb.sha256"; then
        echo "Missing or corrupt build artifact: $deb" >&2
        exit 1
    fi
    test "$(dpkg-deb -f "$deb" Package)" = ht2usrp
    test "$(dpkg-deb -f "$deb" Version)" = "$version"
    test "$(dpkg-deb -f "$deb" Architecture)" = "$arch"
    files+=("$deb")
done
sha256sum "${files[@]}" > SHA256SUMS
files+=(SHA256SUMS)

# Only retry reads. A failed request or incomplete upload returns 1. A
# conflicting tag, release or digest exits the publisher immediately.
retry_read() {
    local delay
    for delay in 1 2; do
        if "$@"; then return 0; fi
        echo "$1 failed. Retrying in ${delay}s." >&2
        sleep "$delay"
    done
    if ! "$@"; then
        echo "$1 failed after 3 attempts. Aborting publication." >&2
        exit 1
    fi
}

check_tag() {
    # Use the full ref for both tag types. A shortened ref can return HTTP 422.
    local commit
    commit=$(gh api "repos/$repo/commits/refs/tags/$tag" --jq .sha) || return 1
    if [[ $commit != "$expected_commit" ]]; then
        echo "Tag $tag no longer points to the tested commit $expected_commit." >&2
        exit 1
    fi
}

check_release() {
    local release file digest sum incomplete=0
    release=$(gh api "repos/$repo/releases/tags/$tag") || return 1
    if ! jq -se --arg tag "$tag" \
        'length == 1 and (.[0] | .tag_name == $tag and .draft == false and .prerelease == false)' \
        <<< "$release" >/dev/null; then
        echo "Expected a published stable release for $tag." >&2
        exit 1
    fi
    for file in "${files[@]}"; do
        digest=$(jq -r --arg file "$file" \
            '.assets[]? | select(.name == $file and .state == "uploaded") | .digest // empty' \
            <<< "$release") || exit 1
        if [[ -z $digest ]]; then
            echo "Upload or digest not yet available for $file." >&2
            incomplete=1
            continue
        fi
        sum=$(sha256sum "$file") || exit 1
        if [[ $digest != "sha256:${sum%% *}" ]]; then
            echo "Mismatched asset $file. Inspect the release. No assets were replaced." >&2
            exit 1
        fi
    done
    return "$incomplete"
}

retry_read check_tag
if ! gh release create "$tag" --repo "$repo" --verify-tag --target "$expected_commit" \
    --title "ht2usrp $tag" --generate-notes "${files[@]}"; then
    # A retry after a lost response can encounter an already published release.
    echo "Checking whether the exact release already exists." >&2
fi
retry_read check_release
retry_read check_tag
echo "Verified both Debian packages and SHA256SUMS on $tag."
