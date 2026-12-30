#!/usr/bin/env bash
# Destructive integration test. Run as root in a fresh Debian container only.
# Usage: tests/deb-lifecycle.sh ./old.deb ./new.deb
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C.UTF-8

fail() { echo "deb lifecycle: $*" >&2; exit 1; }
[[ $# == 2 ]] || fail "expected an old .deb and a newer .deb"
[[ $EUID == 0 && ! -d /run/systemd/system ]] || fail "need an isolated root without a running systemd"
[[ -f /.dockerenv || -f /run/.containerenv || ${HT2USRP_TEST_CONTAINER:-} == 1 ]] ||
    fail "use a disposable container"

binary=/usr/bin/ht2usrp
config=/etc/ht2usrp/config.toml
lock=/etc/ht2usrp/.config.toml.lock
backup=/etc/ht2usrp/ht2usrp-local.toml.bak
docs=/usr/share/doc/ht2usrp
examples=$docs/examples
service=ht2usrp.service
account=ht2usrp
service_uid=
[[ ! -e $binary && ! -e /etc/ht2usrp && ! -e /etc/systemd/system/$service ]] ||
    fail "expected a clean system"

old=$(realpath "$1")
new=$(realpath "$2")
arch=$(dpkg --print-architecture)
for deb in "$old" "$new"; do
    [[ $(dpkg-deb -f "$deb" Package) == ht2usrp ]] || fail "wrong package: $deb"
    [[ $(dpkg-deb -f "$deb" Architecture) == "$arch" ]] || fail "wrong architecture: $deb"
    deps=$(dpkg-deb -f "$deb" Depends)
    [[ $deps =~ (^|,)[[:space:]]*adduser([[:space:],]|$) ]] || fail "missing adduser dependency: $deps"
    [[ $deps =~ (^|,)[[:space:]]*libsbc1([[:space:],]|$) ]] || fail "missing libsbc1 dependency: $deps"
    [[ $deps != *libsbc-dev* ]] || fail "development files required at runtime: $deps"
done
dpkg --compare-versions "$(dpkg-deb -f "$old" Version)" lt "$(dpkg-deb -f "$new" Version)" ||
    fail "upgrade requires increasing package versions"

if ! compgen -G '/var/lib/apt/lists/*_Packages*' >/dev/null; then
    apt-get update
fi
# The build tools pulled in both packages. Start from a clean runtime so APT
# must resolve the shared library dependency on each architecture.
apt-get -y purge libsbc-dev libsbc1
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

expect_cli() {
    local status=$1 message=$2 output actual=0
    shift 2
    output=$(timeout --kill-after=2 5 "$binary" "$@" 2>&1) || actual=$?
    [[ $actual == "$status" && $output == *"$message"* ]] ||
        fail "ht2usrp $* returned $actual, expected $status with '$message'. Output: $output"
}

expect_unconfigured() {
    expect_cli 0 'sudo ht2usrp setup'
    expect_cli 78 'sudo ht2usrp setup' --check
    expect_cli 78 'sudo ht2usrp setup' --probe 1
    expect_cli 78 'sudo ht2usrp setup' bluetooth status
}

expect_enabled_state() {
    local actual
    # 'disabled' is reported with nonzero status. No live service manager is required.
    actual=$(systemctl --root=/ is-enabled "$service" || true)
    [[ $actual == "$1" ]] || fail "service is '$actual', expected '$1'"
}

install_and_check() {
    local version unit postinst sample doc
    version=$(dpkg-deb -f "$1" Version)
    apt-get -y --no-install-recommends install systemd "$1"
    [[ $(dpkg-query -W -f='${db:Status-Status}' libsbc1) == installed ]] || fail "libsbc1 not installed"
    readelf -d "$binary" | grep -E '\(NEEDED\).*\[libsbc\.so\.1\]' || fail "missing shared SBC library"
    [[ $(dpkg-query -W -f='${Version}' ht2usrp) == "$version" ]] || fail "wrong installed version"
    [[ $("$binary" --version) == "ht2usrp $version" ]] || fail "wrong binary version"
    unit=$(dpkg-query -L ht2usrp | grep -Ex '/(usr/)?lib/systemd/system/ht2usrp\.service')
    grep -Fxq "ExecStart=$binary" "$unit"
    grep -Fxq "User=$account" "$unit"
    grep -Fxq "Group=$account" "$unit"
    [[ $(id -u "$account") -gt 0 && $(id -gn "$account") == "$account" ]]
    [[ $(getent -s files passwd "$account" | cut -d: -f6,7) == /nonexistent:/usr/sbin/nologin ]]
    [[ $(getent -s files group "$account" | cut -d: -f3) == "$(id -g "$account")" ]]
    service_uid=${service_uid:-$(id -u "$account")}
    [[ $(id -u "$account") == "$service_uid" ]] || fail "service UID changed"
    grep -Fxq 'Restart=on-failure' "$unit"
    grep -Fxq 'RestartPreventExitStatus=78' "$unit"
    grep -Fxq 'CPUAccounting=yes' "$unit"
    grep -Fxq 'MemoryAccounting=yes' "$unit"
    systemd-analyze verify "$unit"
    # No systemd PID 1 in CI. Also check the generated maintainer script
    # for activation commands that a container's policy-rc.d would suppress.
    postinst=$(dpkg-query --control-show ht2usrp postinst)
    if grep -Eq '^[[:space:]]*(deb-systemd-invoke|invoke-rc.d|systemctl[[:space:]].*(start|--now))' <<< "$postinst"; then
        fail "postinst must not start or restart the service"
    fi
    expect_enabled_state "$2"
    [[ -f $config ]] || fail "missing default configuration"
    dpkg-query -W -f='${Conffiles}\n' ht2usrp | grep -Fq " $config "
    grep -Fq 'LicenseRef-MITNC-1.0' "$docs/copyright"
    for doc in README.md README.en.md docs/CONFIGURATION.md docs/PROTOCOL.md; do
        [[ -s $docs/$doc ]] || fail "missing $doc"
    done
    grep -Fq '](README.en.md)' "$docs/README.md"
    grep -Fq '](README.md)' "$docs/README.en.md"
    for doc in README.md README.en.md; do
        grep -Fq '](docs/CONFIGURATION.md)' "$docs/$doc"
        grep -Fq '](copyright)' "$docs/$doc"
        grep -Fq '](examples/simplex.toml)' "$docs/$doc"
    done
    for doc in docs/CONFIGURATION.md docs/PROTOCOL.md; do
        grep -Fq '](../README.md)' "$docs/$doc"
        grep -Fq '](../README.en.md)' "$docs/$doc"
        grep -Fq '](../examples/duplex.toml)' "$docs/$doc"
    done
    local samples=("$examples"/*.toml)
    [[ ${#samples[@]} == 2 ]] || fail "expected only simplex and duplex examples"
    for sample in simplex.toml duplex.toml; do
        expect_cli 0 'TX enabled=false' --check -c "$examples/$sample"
    done
}

for state in disabled enabled; do
    echo "Checking fresh install and upgrade with service $state"
    install_and_check "$old" disabled
    expect_unconfigured
    mv "$config" "$scratch/template"
    expect_unconfigured
    # A broken link must not be confused with an unconfigured installation.
    ln -s "$scratch/missing" "$config"
    expect_cli 78 'invalid configuration'
    rm "$config"
    ln -s "$examples/simplex.toml" "$config"
    expect_cli 0 'TX enabled=false' --check
    rm "$config"
    mkfifo "$config"
    expect_cli 78 'regular file'
    rm "$config"
    truncate -s 1048577 "$config"
    expect_cli 78 '1 MiB' --check
    mv "$scratch/template" "$config"
    : > "$config"
    expect_unconfigured
    printf ' \t\n# no station configured\n' > "$config"
    expect_unconfigured
    printf 'mode = [\n' > "$config"
    expect_cli 78 'invalid configuration'
    expect_cli 78 'invalid configuration' --check

    cp "$examples/duplex.toml" "$scratch/station"
    printf '\n# local change, preserve across upgrade and removal\n' >> "$scratch/station"
    cp "$scratch/station" "$config"
    expect_cli 0 'TX enabled=false' --check
    systemctl --root=/ --no-reload enable "$service"
    expect_enabled_state enabled
    if [[ $state == disabled ]]; then
        systemctl --root=/ --no-reload disable "$service"
        expect_enabled_state disabled
    fi
    install_and_check "$new" "$state"
    cmp "$scratch/station" "$config"
    expect_cli 0 'TX enabled=false' --check
    # Match the service's unprivileged access, even in a root container.
    setpriv --reuid="$account" --regid="$account" --clear-groups "$binary" --check
    chmod 0600 "$config"
    status=0
    setpriv --reuid="$account" --regid="$account" --clear-groups "$binary" --check || status=$?
    [[ $status == 78 ]] || fail "unreadable configuration should exit 78"
    chmod 0644 "$config"

    apt-get -y remove ht2usrp
    cmp "$scratch/station" "$config"
    [[ ! -e $binary && ! -e $examples/duplex.toml ]] || fail "files left by remove"
    [[ ! -e /lib/systemd/system/$service && ! -e /usr/lib/systemd/system/$service ]] ||
        fail "unit left by remove"
    # A wizard lock belongs to the app. Local backups belong to the administrator.
    touch "$lock"
    if [[ $state == enabled ]]; then
        cp "$scratch/station" "$backup"
    fi
    dpkg --purge ht2usrp
    [[ $(id -u "$account") == "$service_uid" ]] || fail "purge must not recycle the account"
    [[ ! -e $config && ! -e $lock ]] || fail "conffile or lock left by purge"
    if [[ $state == enabled ]]; then
        cmp "$scratch/station" "$backup"
    fi
    [[ ! -L /etc/systemd/system/multi-user.target.wants/$service ]] ||
        fail "enablement link left by purge"
done

echo "Checking fresh install of the newer version and direct purge"
install_and_check "$new" disabled
expect_unconfigured
# A name collision with a non-local account must stop configuration. Hide
# only the local passwd record from postinst without changing the real user.
dpkg-query --control-show ht2usrp postinst > "$scratch/postinst"
cat > "$scratch/getent" <<'EOF'
#!/bin/sh
if [ "$*" = "-s files passwd ht2usrp" ]; then exit 2; fi
exec /usr/bin/getent "$@"
EOF
chmod +x "$scratch/getent"
if PATH="$scratch:$PATH" sh "$scratch/postinst" configure > "$scratch/log" 2>&1; then
    fail "accepted a non-local service account"
fi
grep -Fq 'dedicated local ht2usrp user' "$scratch/log"
dpkg --purge ht2usrp
[[ ! -e $config && ! -e $binary ]]
cmp "$scratch/station" "$backup"
