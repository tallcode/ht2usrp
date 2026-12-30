#!/usr/bin/env bash
# Exercise the actual release script with the CI packages and a local gh stub.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
cd "$work"
amd=ht2usrp_1.10.12_amd64.deb
arm=ht2usrp_1.10.12_arm64.deb
cp "$root/dist/$amd"{,.sha256} "$root/dist/$arm"{,.sha256} .
export GITHUB_REF_NAME=v1.10.12 GITHUB_SHA=tested GITHUB_REPOSITORY=example/ht2usrp
unset GH_TOKEN GITHUB_TOKEN
export PATH="$work:$PATH"

cat > gh <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
record_read() {
    echo "$1" >> calls
    if [[ ${UNAVAILABLE:-} == "$1" ]] ||
       [[ ${TRANSIENT:-} == "$1" && $(grep -cx "$1" calls) == 1 ]]; then
        exit 1
    fi
}
case "$1 $2" in
    "api repos/example/ht2usrp/commits/refs/tags/v1.10.12")
        [[ $3 == --jq && $4 == .sha ]]
        phase=before
        if [[ -s attempts ]]; then phase=after; fi
        record_read "$phase"
        if [[ ${MOVE:-} == "$phase" ]]; then echo moved; else echo tested; fi ;;
    "release create")
        echo create >> calls
        echo "$@" >> attempts
        expected=(release create v1.10.12 --repo example/ht2usrp --verify-tag --target tested
                  --title "ht2usrp v1.10.12" --generate-notes
                  ht2usrp_1.10.12_amd64.deb ht2usrp_1.10.12_arm64.deb SHA256SUMS)
        [[ $# == "${#expected[@]}" && $* == "${expected[*]}" ]]
        [[ ! -e release.json ]] || exit 1
        sha256sum *.deb | cmp - SHA256SUMS
        sha256sum *.deb SHA256SUMS | jq -Rn '
          {tag_name:"v1.10.12", draft:false, prerelease:false,
           assets:[inputs | split("  ") | {name:.[1], state:"uploaded", digest:("sha256:"+.[0])}]}
        ' > release.json
        [[ ${LOST_RESPONSE:-} != yes ]] || exit 1 ;;
    "api repos/example/ht2usrp/releases/tags/v1.10.12")
        record_read release
        if [[ ${DELAYED_ASSETS:-} == yes && $(grep -cx release calls) == 1 ]]; then
            jq 'del(.assets[2].digest)' release.json
        else
            cat release.json
        fi ;;
    *) echo "Unexpected gh invocation: $*" >&2; exit 1 ;;
esac
STUB
cat > sleep <<'STUB'
#!/usr/bin/env bash
echo "wait$1" >> calls
STUB
chmod +x gh sleep
[[ $(command -v gh) == "$work/gh" && $(command -v sleep) == "$work/sleep" ]]
publish="$root/scripts/publish-deb.sh"
check() {
    local expected=$1 scenario=$2 trace="${3-before create release after}" actual=success
    : > attempts
    : > calls
    "$publish" > log 2>&1 || actual=failed
    if [[ $actual == failed && ! -s attempts ]]; then actual=blocked; fi
    # Check the exact order, including the retry limit and a single write.
    if [[ $actual != "$expected" || $(paste -sd ' ' calls) != "$trace" ]]; then
        echo "$scenario: expected $expected ($trace), got $actual" >&2
        cat log calls >&2
        exit 1
    fi
    echo "ok - $scenario"
}

# Bad local artifacts must fail before making any API request.
GITHUB_REF_NAME=1.10.12 check blocked "invalid tag" ""
mv "$arm" saved.deb
check blocked "missing arm64 package" ""
mv saved.deb "$arm"
mv "$arm.sha256" saved.sha256
check blocked "missing checksum" ""
sed 's/arm64/amd64/' saved.sha256 > "$arm.sha256"
check blocked "correct hash but wrong package name" ""
mv saved.sha256 "$arm.sha256"
printf '\n' >> "$arm"
check blocked "package changed after build" ""
cp "$amd" "$arm"
sha256sum "$arm" > "$arm.sha256"
check blocked "wrong architecture with a matching checksum" ""
cp "$root/dist/$arm"{,.sha256} .

UNAVAILABLE=before check blocked "unresolvable tag" "before wait1 before wait2 before"
MOVE=before check blocked "tag moved before upload" "before"
check success "first publication"
cp release.json original.json
check success "retry with identical assets"
mv release.json previous.json
LOST_RESPONSE=yes check success "create succeeded but the response was lost"
cmp previous.json release.json

TRANSIENT=before check success "temporary tag lookup failure" "before wait1 before create release after"
TRANSIENT=release check success "temporary release lookup failure" "before create release wait1 release after"
DELAYED_ASSETS=yes check success "digest appears later" "before create release wait1 release after"
TRANSIENT=after check success "temporary final lookup failure" "before create release after wait1 after"
mv release.json previous.json
MOVE=after check failed "tag moved during publication"
cmp previous.json release.json
UNAVAILABLE=after check failed "final tag lookup exhausted" "before create release after wait1 after wait2 after"
exhausted="before create release wait1 release wait2 release"
UNAVAILABLE=release check failed "release lookup exhausted" "$exhausted"
for change in '.draft = true' '.prerelease = true' '.tag_name = "v0.0.1"' \
              '.assets[1].digest = "bad"' '.assets[2].digest = "bad"'; do
    jq "$change" original.json > release.json
    check failed "reject conflicting release ($change)" "before create release"
done
for change in '.assets |= .[1:]' '.assets[2].state = "new"' 'del(.assets[1].digest)'; do
    jq "$change" original.json > release.json
    check failed "reject incomplete assets ($change)" "$exhausted"
done
