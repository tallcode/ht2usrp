# ht2usrp

[简体中文](README.md) · English

ht2usrp connects a Vero VR-N7500 or VR-N7600 radio over Bluetooth to an AllStarLink 3 (ASL3) node running on the same Linux host. Use one radio for simplex operation or two radios for duplex, with one receiving and the other transmitting. No extra sound card is needed.

**Test reception before enabling transmission.** Installing the package leaves the bridge service stopped. The setup wizard and both examples disable transmission by default. You still need to verify reception and transmission on your own radios and firmware.

[Installation](#install-on-the-asl3-host) · [Bluetooth pairing](#pair-the-radios-and-save-your-settings) · [Check reception](#check-reception) · [Connect to ASL3](#connect-to-an-existing-asl3-node) · [Start at boot](#start-at-boot) · [Troubleshooting](#troubleshooting) · [Upgrade or uninstall](#upgrade-or-uninstall)

## Before you start

- Use a Linux host with ASL3 already installed, such as a Raspberry Pi running 64-bit Raspberry Pi OS. The steps below assume Debian 12 and systemd. Installing ht2usrp leaves your existing node configuration untouched. You need to install ASL3 separately.
- Use an adapter that supports Bluetooth Classic. Two radios can share one adapter or use separate adapters.
- Select a fixed FM memory channel on each radio. Check the frequency, tone, and squelch settings. Turn off scanning, dual watch, and audio relay. Disconnect other Bluetooth devices from the radio.

| Your setup | Wizard option | Example configuration | ASL3 setting |
| --- | --- | --- | --- |
| One radio alternating between receive and transmit | `1` · Simplex | [Simplex](config/examples/simplex.toml) | `duplex = 1` |
| Two radios, one receiving and one transmitting | `2` · Duplex | [Duplex](config/examples/duplex.toml) | `duplex = 2` |

If you use two radios, label the receiver (RX) and transmitter (TX) and write down their Bluetooth addresses. We recommend disabling transmission on the receiver itself. Check RF isolation between the two radios before transmitting.

## Install on the ASL3 host

### 1. Download the right package

Run this command in a terminal on the target host or over SSH.

```sh
dpkg --print-architecture
```

Download **one** package and `SHA256SUMS` from the same version on [GitHub Releases](https://github.com/tallcode/ht2usrp/releases). Save both files in the same directory on the host.

| Command output | File to download |
| --- | --- |
| `amd64` | `ht2usrp_X.Y.Z_amd64.deb` for most 64-bit Intel or AMD hosts |
| `arm64` | `ht2usrp_X.Y.Z_arm64.deb` for devices such as a Raspberry Pi running a 64-bit OS |
| `armhf` | No 32-bit package is available. Do not install the `arm64` package. |

### 2. Verify and install the package

Use `apt install` for the local `.deb` file. APT installs the Bluetooth service (`bluez`) and audio codec library (`libsbc1`) if needed. No development tools are required.

Change to the download directory. Replace `1.2.3` on the first line with the release version, leaving off the leading `v`. These commands check the file for your version and architecture and install it only if the checksum matches.

```sh
version=1.2.3
package="ht2usrp_${version}_$(dpkg --print-architecture).deb"
awk -v file="$package" '$2 == file {print}' SHA256SUMS | sha256sum --check --strict - &&
  sudo apt update &&
  sudo apt install "./$package" &&
  ht2usrp --version
```

Look for `OK` after the filename. The last line should show the installed version. If verification fails, download both files again from the same release.

### 3. Check Bluetooth

```sh
sudo systemctl enable --now bluetooth
ht2usrp bluetooth adapters
```

You should see the local Bluetooth adapter, such as `hci0`, and its MAC address. At this point only the system Bluetooth service has been enabled. The ht2usrp service is still stopped.

## Pair the radios and save your settings

After the first installation, run the setup wizard.

```sh
sudo ht2usrp setup
```

If you are reconfiguring a node that is already in use, first confirm that the radio has stopped transmitting, then run `sudo systemctl stop ht2usrp`. The wizard needs exclusive access to the Bluetooth connections.

1. **Choose a mode.** Enter `1` for simplex or `2` for duplex.
2. **Select the local adapter.** The wizard automatically selects the adapter if there is only one. With two adapters, select the corresponding adapter number for RX and TX separately.
3. **Scan for the radio.** Put the radio in Bluetooth pairing mode, press Enter to start scanning, and wait about 12 seconds. Check the MAC address and enter the device number. The list may include previously seen devices. If your radio is missing, choose the last option to scan again.
4. **Confirm pairing.** At a `[y/N]` prompt, type `y` and press Enter to accept, or press Enter alone to decline. Check the pairing code or enter a PIN if prompted. For duplex, select RX first and then TX.
5. **Test and save.** The wizard checks the connections and monitors them for about 5 seconds. If you see `Connection test failed`, check that the radio is on and available to connect, then retry. Once the test passes, review the roles and addresses and confirm the save.

Enter `q` to quit. Completed pairings are retained. The wizard saves your settings in `/etc/ht2usrp/config.toml`. Running the wizard again backs up your existing configuration and creates a new one with transmission disabled. Review any ports or other settings you previously changed by hand.

### Edit the configuration manually

Both examples are installed in `/usr/share/doc/ht2usrp/examples/`. Use `simplex.toml` for one radio or `duplex.toml` for two. When editing the active configuration, replace the example Bluetooth addresses and leave `tx_enabled = false`.

```sh
ls /usr/share/doc/ht2usrp/examples/
sudoedit /etc/ht2usrp/config.toml
ht2usrp --check
```

For one radio, fill in only `[rx]`. For two radios, also fill in `[tx]`. The `address` field holds the radio's Bluetooth address. The `adapter` field holds the Bluetooth address of the adapter on the host. See the [configuration reference](docs/CONFIGURATION.md).

## Check reception

Keep the ht2usrp service stopped and run these commands in order.

```sh
ht2usrp --check
ht2usrp --probe 60
```

- `--check` works with the radio turned off. Look for `Configuration OK` and `TX enabled=false` before continuing.
- `--probe 60` connects to the radio and monitors it for 60 seconds without transmitting. Tune the receiver to a known voice signal. Check the frequency and radio address, then look for `SBC header` and `AudioEnd` in the output.
- If you see connection details but no audio, confirm that someone is speaking on the channel. Then check the volume, squelch, and tone settings. Wait for the probe to finish before starting the service.

## Connect to an existing ASL3 node

Back up your Asterisk configuration first. **Restarting Asterisk interrupts other nodes on this host and any contacts in progress.** Schedule this work for a maintenance window.

```sh
sudo cp -a /etc/asterisk/rpt.conf "/etc/asterisk/rpt.conf.$(date +%Y%m%d-%H%M%S).bak"
sudo cp -a /etc/asterisk/modules.conf "/etc/asterisk/modules.conf.$(date +%Y%m%d-%H%M%S).bak"
sudoedit /etc/asterisk/modules.conf /etc/asterisk/rpt.conf
```

1. Make sure `modules.conf` allows `chan_usrp.so` to load. Remove any corresponding `noload` restriction. If your node loads modules manually, add `load => chan_usrp.so`.
2. Find your node number in `rpt.conf` and edit its existing `rxchannel` and `duplex` settings. Keep your node number, call sign, and network settings. Check for an old `txchannel` entry that still points to another device.
3. Use the simplex example below. For a local repeater with two radios, change the second line to `duplex = 2`.

```ini
rxchannel = USRP/127.0.0.1:34001:32001
duplex = 1
```

If you changed the ports, the first port corresponds to `listen_port` and the second to `asl_port`. Both programs run on the same host. There is no need to forward either UDP port to the public internet.

Confirm that transmission is still disabled, then apply the settings and start the service.

```sh
sudo systemctl restart asterisk
sudo systemctl start ht2usrp
sudo asterisk -rx 'module show like chan_usrp'
sudo asterisk -rx 'usrp show'
sudo journalctl -fu ht2usrp
```

Once you see `Bridge ready`, receive another voice transmission. Look for `RX COS on` in the log and `RX COS off` when the signal ends. Press `Ctrl+C` to stop following the log. The service will keep running. Run `sudo asterisk -rx 'usrp show'` again and check that the receive packet count has increased.

**ASL3 may still forward received audio to linked nodes while local transmission is disabled.** Disconnect any unnecessary links before testing.

## Start at boot

Automatic startup is disabled by default. Once the initial tests pass, run these commands to enable startup at boot and start the service immediately.

```sh
sudo systemctl enable --now ht2usrp
systemctl is-enabled ht2usrp
systemctl is-active ht2usrp
```

The two status checks should return `enabled` and `active`, respectively. After rebooting the host, use `sudo journalctl -u ht2usrp -b -n 50 --no-pager` to see the log for the current boot. The service can show `active` while waiting for a radio. Look for a recent `Bridge ready` message and verify actual reception.

| What you want to do | Command |
| --- | --- |
| Enable startup at the next boot without starting now | `sudo systemctl enable ht2usrp` |
| Disable startup at boot and leave the service running | `sudo systemctl disable ht2usrp` |
| Disable startup at boot and stop immediately | `sudo systemctl disable --now ht2usrp` |
| Stop or start the service temporarily | `sudo systemctl stop ht2usrp` or `sudo systemctl start ht2usrp` |
| Apply configuration changes | `ht2usrp --check && sudo systemctl restart ht2usrp` |
| Check service status | `systemctl status ht2usrp --no-pager` |
| Follow the live log | `sudo journalctl -fu ht2usrp` |

The service retries automatically if the host starts before the radio or Bluetooth disconnects during use. Check that each radio powers on, enables Bluetooth, and returns to the intended channel after power is restored. The host cannot wake a powered-off radio.

Test recovery with transmission disabled. Power off the radio, wait for `Disconnected`, then turn it back on. Look for a new `Station connected` and `Bridge ready`, check the addresses and roles, and verify that ASL3 receives audio again. Duplex requires both radios to recover. The bridge discards old audio when reconnecting.

## Enable transmission if needed

Skip this section for receive-only operation. Test under controlled conditions on a frequency you are authorized to use. Start with low power, a suitable dummy load, and a separate receiver. Set the radio's own transmit time-out timer (TOT). If Bluetooth disconnects or the host loses power, the software may be unable to stop the radio from transmitting.

1. Check which radio will transmit and verify its transmit frequency and tone. Use a fixed FM memory channel. Turn off reverse, frequency offset mode, and talkaround.
2. Disconnect upstream links, confirm the node is idle and run `sudo systemctl stop ht2usrp`. Run `sudoedit /etc/ht2usrp/config.toml`. Above the first table heading, such as `[model_map]`, edit the existing `expected_tx_hz` setting to match the transmit frequency in whole Hz. A value of `0` skips the frequency check.
3. Change `tx_enabled` to `true` in the same section. Run `ht2usrp --check` to review the switch, frequency, input timeout and transmit time limit offline. When ready to test, run `sudo systemctl start ht2usrp`. The bridge reads the settings when it connects, before each transmission and during transmission. Keep the radio on the same memory and avoid editing it while the service is running.
4. Trigger a brief announcement from ASL3. Look for `TX start` and `TX off confirmed` and check the actual radio state. If the radio keeps transmitting, stop transmission at the radio immediately, restore the receive-only configuration, and investigate.

### Verify reception and transmission

```sh
sudo journalctl -u ht2usrp -b -n 100 --no-pager -o short-precise
sudo asterisk -rx 'usrp show'
```

- For simplex, receive a call, wait for `RX COS off`, transmit briefly, then check reception again after `TX off confirmed`. Calls that start on a busy simplex channel or while waiting for the last transmission to end are dropped. Start a fresh call once the channel is clear.
- `TX start` marks audio output. `TX observed` means the radio reported transmission. Look for `TX off confirmed` after `TX end sent`. This can take around a second. Check the radio indicator and a separate receiver as well.
- `Bridge online` reports `rx_calls`, `tx_calls` and durations for the current connection. Counts reset on reconnect. Expect the first summary after about a minute and one every ten minutes while idle.

## Troubleshooting

| Symptom | What to check first |
| --- | --- |
| The service prints `ht2usrp is not configured` and stops | The default configuration is missing, empty, or contains only comments. Run `sudo ht2usrp setup`, check the configuration, and start the service manually. This is a normal exit, so the service will stay stopped. |
| `invalid configuration` or exit status `78` | Run `ht2usrp --check` to locate the error. Check the file path and permissions. Make sure the service user can read the file. Restart the service manually after correcting the problem. |
| No Bluetooth adapter found | Run `systemctl status bluetooth` and `ht2usrp bluetooth adapters`. Check that Bluetooth is on at the host. |
| The radio appears paired but `Bridge ready` never appears | Run `ht2usrp bluetooth status`. Check the MAC address, adapter, and radio power. Disconnect other clients and read the most recent connection failure in the log. |
| A manual probe works but the service reports `system D-Bus unavailable` | Run `systemctl show ht2usrp -p User -p DynamicUser`. Expect `ht2usrp` and `DynamicUser=no`. Check access with `sudo -u ht2usrp ht2usrp bluetooth adapters`. |
| The local Bluetooth adapter fails to power on | Check `rfkill list bluetooth` and `sudo journalctl -u bluetooth -b -n 30`. If Bluetooth is soft-blocked and you intend to enable it, run `sudo rfkill unblock bluetooth` and retry. |
| Only one of two radios connects | Make sure RX and TX have different addresses. Verify each pairing separately, then try a separate adapter for each radio. |
| `RX COS on` appears but ASL3 receives no audio | Check the target node, whether `chan_usrp` is loaded, the order of the two ports, and the receive count in `usrp show`. |
| Reception works but transmission does not | Check whether transmission is still disabled by default, the transmit frequency matches, and the simplex radio is busy. Review the log first and leave the transmit safeguards in place. |
| `TX readback`, `radio memory changed` or `start_timeout=true` | Check the fixed memory, frequency and Bluetooth link. The bridge drops a call if the initial checks take too long. Save the log if this repeats. Increasing `watchdog_ms` will not extend the start deadline. |
| Bluetooth channel numbers change | Leave `control_channel = 0` and `audio_channel = 0` to discover both channels on every connection. |

### Raspberry Pi power and service account

If available, run `vcgencmd get_throttled`. For example, `0x50000` indicates earlier undervoltage and throttling during this boot. Both flags were clear at the time of the query. Check the power supply and cable, then compare the kernel log with the time of the fault. The historical flags alone cannot explain a Bluetooth disconnect. [Raspberry Pi status flags](https://www.raspberrypi.com/documentation/computers/os.html#get_throttled)

```sh
sudo journalctl -k -b --no-pager -o short-precise | grep -Ei 'under.?voltage|voltage normali[sz]ed|throttl'
systemctl show ht2usrp -p User -p Group -p DynamicUser -p DropInPaths -p NRestarts -p MemoryCurrent -p MemoryPeak
```

The package uses `ht2usrp:ht2usrp`. If a personal account appears, inspect overrides with `systemctl cat ht2usrp`. Temporary overrides under `/run` disappear at reboot. Before changing the account, run `sudo -u ht2usrp ht2usrp --check` to verify access. Retest Bluetooth with transmission disabled.

### Scan or pair again

Run `ht2usrp bluetooth devices` to list paired devices. If a pairing record is missing, stop the service and put the radio in pairing mode. Run the following commands as needed, replacing `hci0` and the example address with your adapter and radio address.

```sh
sudo systemctl stop ht2usrp
sudo ht2usrp bluetooth scan --adapter hci0 --seconds 12
ht2usrp bluetooth info AA:BB:CC:DD:EE:01
sudo ht2usrp bluetooth pair AA:BB:CC:DD:EE:01 --adapter hci0
ht2usrp --probe 30
```

After a radio reset, the host may still have the old pairing record. If authentication keeps failing, run the `pair` command above with `--repair` at the end. **Confirming this action deletes the previous pairing on the selected adapter.** Check the address first. Once the probe succeeds, run `sudo systemctl start ht2usrp`.

## Upgrade or uninstall

**Back up your configuration before upgrading.** Schedule the upgrade for a time when the radio has stopped transmitting.

```sh
sudo cp -p /etc/ht2usrp/config.toml "/etc/ht2usrp/config.toml.$(date +%Y%m%d-%H%M%S).bak"
```

Follow the [installation steps](#install-on-the-asl3-host) to download, verify, and install the new version. If asked whether to replace the configuration, keep your local version. The upgrade scripts preserve your boot settings and leave a running service alone. After checking the configuration, switch the running service to the new version.

```sh
ht2usrp --version
ht2usrp --check && sudo systemctl try-restart ht2usrp
sudo journalctl -u ht2usrp -n 30 --no-pager
```

A service that was stopped will stay stopped. Run `sudo systemctl start ht2usrp` when you want to start it.

**Before uninstalling**, confirm that the radio has stopped transmitting and run `sudo systemctl stop ht2usrp`. Uninstallation stops if the installer cannot verify that the service has stopped. Choose one of the following commands.

| Goal | Command |
| --- | --- |
| Remove the program and service while keeping the configuration | `sudo apt remove ht2usrp` |
| Also remove the package-managed configuration | `sudo apt purge ht2usrp` |

Both options preserve Bluetooth pairings, user-created backups and the dedicated non-login account `ht2usrp`. Keep a separate copy of important settings outside `/etc/ht2usrp/`.

[Configuration reference](docs/CONFIGURATION.md) · [简体中文](README.md) · [MIT + NO CLAUDE License (MITNC-1.0)](LICENSE)
