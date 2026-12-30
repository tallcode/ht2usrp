#!/usr/bin/env bash
# Destructive integration test for a fresh GitHub-hosted Ubuntu runner.
set -euo pipefail
unit=ht2usrp.service
conf=/etc/ht2usrp/config.toml
[[ $# == 2 && $EUID == 0 && -d /run/systemd/system && -d /home/runner/work ]]
[[ ! -e /usr/bin/ht2usrp && ! -e /etc/ht2usrp && ! -e /etc/systemd/system/$unit ]]
for deb in "$@"; do
    [[ $(dpkg-deb -f "$deb" Package) == ht2usrp ]]
done

property() { systemctl show "$unit" --property="$1" --value; }
wait_for() {
    for _ in {1..60}; do
        [[ $(property "$1") == "$2" ]] && return
        sleep 0.25
    done
    echo "Timed out waiting for $1=$2" >&2
    return 1
}
trap 'journalctl -u "$unit" -b --no-pager -n 45 >&2' ERR

# Match the documented first install. APT must supply BlueZ and the SBC
# runtime without requiring the development headers on the service host.
DEBIAN_FRONTEND=noninteractive apt-get -y --no-install-recommends install "$(realpath "$1")"
[[ $(dpkg-query -W -f='${db:Status-Status}' libsbc1) == installed ]]
[[ $(dpkg-query -W -f='${db:Status-Status}' libsbc-dev 2>/dev/null || true) != installed ]]
[[ $(systemctl is-enabled "$unit" || true) == disabled ]]
[[ $(property ActiveState) == inactive ]]
[[ $(property User) == ht2usrp && $(property Group) == ht2usrp ]]
[[ $(property DynamicUser) == no ]]
systemctl start "$unit"
wait_for ActiveState inactive
[[ $(property ExecMainStatus) == 0 ]]
journalctl --sync
journalctl -u "$unit" -b --no-pager | grep -F 'sudo ht2usrp setup'

# Invalid configuration must not loop after RestartSec=5.
echo 'mode = [' > "$conf"
systemctl start "$unit"
wait_for ActiveState failed
sleep 6
[[ $(property ExecMainStatus) == 78 && $(property NRestarts) == 0 ]]
systemctl reset-failed "$unit"

# Use the receive-only example on a VM without a paired radio.
cp /usr/share/doc/ht2usrp/examples/simplex.toml "$conf"
# The bridge should also work when the administrator restricts config access.
chown root:ht2usrp "$conf"
chmod 0640 "$conf"
ht2usrp --check 2>&1 | grep -F 'TX enabled=false'
# A service in a D-Bus reconnect loop is also 'active'. Check the Rust
# client's actual system bus handshake, even on runners with no BlueZ adapter.
dropin="/run/systemd/system/$unit.d"
mkdir -p "$dropin"
printf '[Service]\nEnvironment=HT2USRP_LOG=debug\n' > "$dropin/test-bus.conf"
systemctl daemon-reload
check_bus() {
    local invocation log
    invocation=$(property InvocationID)
    for _ in {1..30}; do
        log=$(journalctl --no-pager -o cat "_SYSTEMD_INVOCATION_ID=$invocation")
        if [[ $log == *"Connected to the system D-Bus"* ]]; then
            local pid
            pid=$(property MainPID)
            [[ $pid -gt 1 && $(ps -o euid= -p "$pid") -eq $(id -u ht2usrp) ]]
            [[ $(ps -o egid= -p "$pid") -eq $(id -g ht2usrp) ]]
            [[ $(property NRestarts) == 0 ]]
            return 0
        fi
        sleep 0.5
    done
    echo "No successful system D-Bus handshake for $invocation" >&2
    return 1
}
systemctl enable --now "$unit"
wait_for ActiveState active
check_bus
pid=$(property MainPID)
dpkg -i "$2"
systemctl is-enabled "$unit"
[[ $(property MainPID) == "$pid" ]]
systemctl try-restart "$unit"
wait_for ActiveState active
check_bus
[[ $(property MainPID) -gt 1 && $(property MainPID) != "$pid" ]]
rm "$dropin/test-bus.conf"
systemctl daemon-reload

# Simulate a policy-rc.d refusal without modifying the host's policy.
stub=$(mktemp -d)
dpkg-query --control-show ht2usrp prerm > "$stub/prerm"
printf '#!/bin/sh\nexit 0\n' > "$stub/deb-systemd-invoke"
chmod +x "$stub/deb-systemd-invoke"
if PATH="$stub:$PATH" sh "$stub/prerm" remove; then
    echo "Removal should stop when the service is still active" >&2
    exit 1
fi
systemctl is-active "$unit"
pid=$(property MainPID)
dpkg --remove ht2usrp
[[ $pid -gt 1 && ! -e /proc/$pid && -f $conf ]]
dpkg --purge ht2usrp
[[ ! -e $conf && ! -L /etc/systemd/system/multi-user.target.wants/$unit ]]
