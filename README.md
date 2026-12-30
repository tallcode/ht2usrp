# ht2usrp

简体中文 · [English](README.en.md)

ht2usrp 通过蓝牙把威诺 VR-N7500 或 VR-N7600 接入同一台 Linux 主机上的 AllStarLink 3（ASL3）节点。可以用一台电台单工收发，也可以用两台电台分别接收和发射。无需额外声卡。

**建议先完成只收测试，再考虑发射。** 安装包不会自动启动桥接服务。配置向导和两份示例默认禁发。实际收发效果仍需在你的电台和固件上验证。

[安装](#在-asl3-主机安装) · [蓝牙配对](#配对并保存配置) · [检查收音](#检查能否收到声音) · [接入 ASL3](#接入已有的-asl3-节点) · [开机自启](#设置开机自启) · [故障排查](#常见问题) · [升级与卸载](#升级与卸载)

## 开始前准备

- 一台已安装 ASL3 的 Linux 主机，例如运行 64 位 Raspberry Pi OS 的树莓派。下面以 Debian 12 和 systemd 为例。安装 ht2usrp 不会安装 ASL3 或修改现有节点。
- 一个支持经典蓝牙的适配器。双机可共用一个，也可分别使用两个。
- 在电台上选定固定的 FM 存储信道，确认频率、亚音和静噪，关闭扫描、双守候和音频中继。断开其他设备与电台的蓝牙连接。

| 你的设备 | 向导选项 | 配置示例 | ASL3 设置 |
| --- | --- | --- | --- |
| 一台电台轮流收发 | `1` · Simplex | [单工](config/examples/simplex.toml) | `duplex = 1` |
| 两台电台，一台接收、一台发射 | `2` · Duplex | [双工](config/examples/duplex.toml) | `duplex = 2` |

双机请先标好接收机（RX）和发射机（TX），记下各自的蓝牙地址。建议在接收机上禁发。发射前还需确认两台电台之间的射频隔离。

## 在 ASL3 主机安装

### 1. 下载适合本机的安装包

在目标主机的终端或 SSH 会话中执行

```sh
dpkg --print-architecture
```

从 [GitHub Releases](https://github.com/tallcode/ht2usrp/releases) 的同一版本下载 **一个** 安装包和 `SHA256SUMS`，放在主机上的同一目录。

| 命令输出 | 下载的文件 |
| --- | --- |
| `amd64` | `ht2usrp_X.Y.Z_amd64.deb`，适用于常见 Intel / AMD 64 位主机 |
| `arm64` | `ht2usrp_X.Y.Z_arm64.deb`，适用于使用 64 位系统的树莓派等设备 |
| `armhf` | 当前没有 32 位安装包，请勿安装 `arm64` 包 |

### 2. 校验并安装

请用 `apt install` 安装本地 `.deb`。APT 会自动安装缺少的蓝牙服务（`bluez`）和音频编解码运行库（`libsbc1`），无需另装开发工具。

进入下载目录。将第一行的 `1.2.3` 换成实际版本号，省略开头的 `v`。下面的命令只校验当前架构和版本的文件，校验通过后才会安装。

```sh
version=1.2.3
package="ht2usrp_${version}_$(dpkg --print-architecture).deb"
awk -v file="$package" '$2 == file {print}' SHA256SUMS | sha256sum --check --strict - &&
  sudo apt update &&
  sudo apt install "./$package" &&
  ht2usrp --version
```

确认文件名后显示 `OK`，最后一行应显示安装的版本号。如校验失败，请重新下载同一版本的两个文件。

### 3. 确认蓝牙可用

```sh
sudo systemctl enable --now bluetooth
ht2usrp bluetooth adapters
```

应能看到本机蓝牙适配器，例如 `hci0` 和它的 MAC 地址。此时只启用了系统蓝牙服务，ht2usrp 仍处于停止状态。

## 配对并保存配置

首次安装后运行

```sh
sudo ht2usrp setup
```

重新配置正在使用的节点时，先确认电台已经停止发射，再执行 `sudo systemctl stop ht2usrp`。向导需要独占蓝牙连接。

1. **选模式。** 输入 `1` 选单工，输入 `2` 选双工。
2. **选本机适配器。** 只有一个时向导自动选用。双适配器时分别为 RX 和 TX 选择对应编号。
3. **扫描电台。** 让电台进入蓝牙配对模式，按回车开始扫描，等待约 12 秒。按 MAC 地址核对设备并输入编号。列表可能含有曾经出现过的设备，找不到目标时可选最后一项重新扫描。
4. **确认配对。** 看到 `[y/N]` 时输入 `y` 并回车表示同意，直接回车表示拒绝。按提示核对配对码或输入 PIN。双机先选 RX，再选 TX。
5. **测试并保存。** 向导检查连接并观察约 5 秒。若显示 `Connection test failed`，检查电台是否在线或被其他设备占用后重试。通过后核对角色和地址，确认写入配置。

输入 `q` 可退出，已经完成的配对会保留。配置保存在 `/etc/ht2usrp/config.toml`。重新运行向导会备份原有用户配置并重新生成禁发配置，手动改过的端口和其他参数需要复核。

### 如果想手动修改配置

两份示例安装在 `/usr/share/doc/ht2usrp/examples/`。单机查看 `simplex.toml`，双机查看 `duplex.toml`。修改实际配置时请替换示例中的蓝牙地址，保留 `tx_enabled = false`。

```sh
ls /usr/share/doc/ht2usrp/examples/
sudoedit /etc/ht2usrp/config.toml
ht2usrp --check
```

单机只需填写 `[rx]`，双机还要填写 `[tx]`。`address` 是电台的蓝牙地址，`adapter` 是主机上的蓝牙适配器地址。详见[配置参考](docs/CONFIGURATION.md)。

## 检查能否收到声音

保持 ht2usrp 服务停止，依次执行

```sh
ht2usrp --check
ht2usrp --probe 60
```

- `--check` 不需要打开电台。看到 `Configuration OK` 和 `TX enabled=false` 后再继续。
- `--probe 60` 连接电台并观察 60 秒，期间不会发射。让接收机收到一段已知的有效语音。核对频率和电台地址，观察是否出现 `SBC header` 和 `AudioEnd`。
- 如果只有连接信息而没有音频，请确认信道上确实有语音，再检查音量、静噪和亚音设置。等探测结束后再启动服务。

## 接入已有的 ASL3 节点

先备份 Asterisk 的配置。**重启 Asterisk 会中断本机其他节点和正在进行的通联**，请在维护时段操作。

```sh
sudo cp -a /etc/asterisk/rpt.conf "/etc/asterisk/rpt.conf.$(date +%Y%m%d-%H%M%S).bak"
sudo cp -a /etc/asterisk/modules.conf "/etc/asterisk/modules.conf.$(date +%Y%m%d-%H%M%S).bak"
sudoedit /etc/asterisk/modules.conf /etc/asterisk/rpt.conf
```

1. 在 `modules.conf` 中确认允许加载 `chan_usrp.so`。如果有相应的 `noload` 行，取消该限制。手动加载模块的节点可加入 `load => chan_usrp.so`。
2. 在 `rpt.conf` 找到自己的节点号，修改该节点原有的 `rxchannel` 和 `duplex`。保留节点号、呼号和联网设置。检查是否有旧的 `txchannel` 仍指向其他设备。
3. 使用下面的单工示例。双机本地中继将第二行改为 `duplex = 2`。

```ini
rxchannel = USRP/127.0.0.1:34001:32001
duplex = 1
```

如果改过端口，第一个端口对应 `listen_port`，第二个对应 `asl_port`。两个程序运行在同一台主机上，无需将这两个 UDP 端口转发到公网。

确认仍为禁发配置后，应用设置并启动服务。

```sh
sudo systemctl restart asterisk
sudo systemctl start ht2usrp
sudo asterisk -rx 'module show like chan_usrp'
sudo asterisk -rx 'usrp show'
sudo journalctl -fu ht2usrp
```

看到 `Bridge ready` 后，再让接收机收到一段语音。日志应出现 `RX COS on`，信号结束后出现 `RX COS off`。按 `Ctrl+C` 退出日志查看，服务会继续运行。再次执行 `sudo asterisk -rx 'usrp show'`，检查收包计数是否增加。

**本地禁发时，ASL3 仍可能将收到的音频转发给已连接的其他节点。** 测试前请断开不需要的网络连接。

## 设置开机自启

安装后默认关闭开机自启。首次测试通过后，用下面的命令同时启用开机自启并立即运行。

```sh
sudo systemctl enable --now ht2usrp
systemctl is-enabled ht2usrp
systemctl is-active ht2usrp
```

两条查询分别应显示 `enabled` 和 `active`。主机重启后用 `sudo journalctl -u ht2usrp -b -n 50 --no-pager` 查看本次开机的日志。服务等待电台时也会显示 `active`，请以最新的 `Bridge ready` 和实际收音为准。

| 想做什么 | 命令 |
| --- | --- |
| 只设置下次开机自动启动 | `sudo systemctl enable ht2usrp` |
| 取消开机自启，保持本次运行 | `sudo systemctl disable ht2usrp` |
| 取消开机自启并立即停止 | `sudo systemctl disable --now ht2usrp` |
| 临时停止或启动 | `sudo systemctl stop ht2usrp` 或 `sudo systemctl start ht2usrp` |
| 修改配置后重新加载 | `ht2usrp --check && sudo systemctl restart ht2usrp` |
| 查看服务状态 | `systemctl status ht2usrp --no-pager` |
| 查看实时日志 | `sudo journalctl -fu ht2usrp` |

主机先启动、电台稍后通电或蓝牙中途断开时，服务会自动重试。请确认电台恢复供电后能自行开机、启用蓝牙并回到预期信道。主机无法唤醒未开机的电台。

建议在禁发状态下做一次断线恢复测试。先让电台关机，等日志出现 `Disconnected` 后再开机。检查新一轮 `Station connected`、`Bridge ready` 中的设备地址和角色，然后确认 ASL3 又能收到声音。双机需要两台都恢复。蓝牙重连后不会重放之前积压的语音。

## 需要发射时

只收用户可以跳过本节。请在获准使用的频率和受控条件下测试，先用低功率、合适的假负载和独立接收设备，设置电台自身的发射限时（TOT）。蓝牙断开或主机断电时，软件可能无法让电台停止发射。

1. 核对实际发射机、发射频率和亚音。使用固定 FM 存储信道，关闭反频、频差模式和脱网直通。
2. 断开上游，确认节点空闲，运行 `sudo systemctl stop ht2usrp`。执行 `sudoedit /etc/ht2usrp/config.toml`，在第一个表头（如 `[model_map]`）之前修改已有的 `expected_tx_hz`，填入实际发射频率的整数 Hz 值。`0` 会跳过频率比较。
3. 把同一区域的 `tx_enabled` 改为 `true`，执行 `ht2usrp --check` 核对开关、频率、下行超时和最大发射时长。这是离线检查。准备好试发后执行 `sudo systemctl start ht2usrp`。服务在连接时、每次起发前和发射期间都会读取电台设置。运行中请勿切换或编辑信道。
4. 从 ASL3 触发一次短播报。核对 `TX start`、`TX off confirmed` 和电台实际收发状态。若电台持续发射，请立即在电台端停发，恢复禁发配置并排查。

### 如何确认收发正常

```sh
sudo journalctl -u ht2usrp -b -n 100 --no-pager -o short-precise
sudo asterisk -rx 'usrp show'
```

- 单机先收一段语音，等 `RX COS off` 后试发，等 `TX off confirmed` 后再检查一次收音。单工信道忙时或上一段尚未确认退发时，新通话会被丢弃。等信道空闲后重新发起。
- `TX start` 表示开始送音，`TX observed` 表示观察到电台正在发射。`TX end sent` 后还要看 `TX off confirmed`。两者之间可能相隔一秒左右。请同时核对电台指示灯和独立接收设备。
- `Bridge online` 的 `rx_calls`、`tx_calls` 和时长按本次连接统计。重新连接后会清零。首份汇总约一分钟后出现，空闲时约十分钟一次。查看[日志字段说明](docs/CONFIGURATION.md#配置保存与日志)。

## 常见问题

| 现象 | 先做什么 |
| --- | --- |
| 提示 `ht2usrp is not configured`，服务随后停止 | 默认配置缺失、为空或只有注释。执行 `sudo ht2usrp setup`，检查后手动启动服务。这是正常退出，服务不会循环重试 |
| `invalid configuration` 或退出码 `78` | 执行 `ht2usrp --check`，查看错误位置。检查文件路径和权限，确保服务用户能读到文件。修复后手动重启 |
| 找不到蓝牙适配器 | 执行 `systemctl status bluetooth` 和 `ht2usrp bluetooth adapters`，确认主机蓝牙已打开 |
| 显示已配对，但一直没有 `Bridge ready` | 执行 `ht2usrp bluetooth status`。核对 MAC、适配器和电台电源，断开其他客户端，检查最近一次连接失败的日志 |
| 手动探测成功，服务提示 `system D-Bus unavailable` | 执行 `systemctl show ht2usrp -p User -p DynamicUser`，确认使用 `ht2usrp` 且 `DynamicUser=no`。用 `sudo -u ht2usrp ht2usrp bluetooth adapters` 检查服务账户是否能访问蓝牙 |
| 打开本机蓝牙时报错 | 查看 `rfkill list bluetooth` 和 `sudo journalctl -u bluetooth -b -n 30`。若蓝牙被软件禁用且你要打开它，执行 `sudo rfkill unblock bluetooth` 后重试 |
| 双机只有一台可以连接 | 确认 RX 和 TX 地址不同。逐台验证配对，再试用两个适配器分别连接 |
| 有 `RX COS on`，ASL3 没有声音 | 核对目标节点、`chan_usrp` 加载状态、两个端口的顺序和 `usrp show` 收包计数 |
| 能收不能发 | 检查是否仍为默认禁发配置、发射频率是否匹配，以及单工电台是否正忙。先看日志，保留发射保护 |
| 出现 `TX readback`、`radio memory changed` 或 `start_timeout=true` | 核对固定信道、频率和蓝牙连接质量。首包等待校验超时会放弃本段。反复出现时保留完整日志，避免靠调大 `watchdog_ms` 解决 |
| 蓝牙通道号有时不同 | 保持 `control_channel = 0` 和 `audio_channel = 0`，服务会在每次连接时重新查找通道 |

### 树莓派供电与服务账户

如果系统提供 `vcgencmd`，运行 `vcgencmd get_throttled`。例如 `0x50000` 表示本次开机以来出现过欠压和节流，查询时两项均已解除。先核查电源和线材，再用下面的命令对照故障时间。单凭历史标志无法确定蓝牙断线的原因。[树莓派官方状态说明](https://www.raspberrypi.com/documentation/computers/os.html#get_throttled)

```sh
sudo journalctl -k -b --no-pager -o short-precise | grep -Ei 'under.?voltage|voltage normali[sz]ed|throttl'
systemctl show ht2usrp -p User -p Group -p DynamicUser -p DropInPaths -p NRestarts -p MemoryCurrent -p MemoryPeak
```

安装包使用专用账户 `ht2usrp:ht2usrp`。如果显示个人账户，先用 `systemctl cat ht2usrp` 检查本机覆盖配置。`/run` 下的临时覆盖会在重启后消失。更改账户前确认专用账户可执行 `sudo -u ht2usrp ht2usrp --check`，并在禁发状态下复测蓝牙。

### 重新扫描或配对

查看已配对设备可用 `ht2usrp bluetooth devices`。如果确实丢失配对记录，先停止服务，让电台进入配对模式，再按需执行以下命令。请将 `hci0` 和示例地址换成自己的设备。

```sh
sudo systemctl stop ht2usrp
sudo ht2usrp bluetooth scan --adapter hci0 --seconds 12
ht2usrp bluetooth info AA:BB:CC:DD:EE:01
sudo ht2usrp bluetooth pair AA:BB:CC:DD:EE:01 --adapter hci0
ht2usrp --probe 30
```

若电台重置后主机仍保留旧记录，并且反复认证失败，可在上面的 `pair` 命令末尾加 `--repair`。**确认后将删除所选适配器上的原配对**，请先核对地址。探测通过后再执行 `sudo systemctl start ht2usrp`。

## 升级与卸载

**升级前备份**，并在电台已经停止发射时安排升级。

```sh
sudo cp -p /etc/ht2usrp/config.toml "/etc/ht2usrp/config.toml.$(date +%Y%m%d-%H%M%S).bak"
```

按[安装步骤](#在-asl3-主机安装)下载、校验并安装新版本。如果系统询问是否替换配置，选择保留本机版本。升级脚本保留开机自启设置，不主动重启服务。确认配置通过后，切换正在运行的服务到新版本。

```sh
ht2usrp --version
ht2usrp --check && sudo systemctl try-restart ht2usrp
sudo journalctl -u ht2usrp -n 30 --no-pager
```

原先停止的服务仍会保持停止。需要启动时执行 `sudo systemctl start ht2usrp`。

**卸载前**请先确认电台已经退发，执行 `sudo systemctl stop ht2usrp`。如果无法确认服务已停止，卸载会中止。下面两种方式任选其一。

| 目的 | 命令 |
| --- | --- |
| 删除程序和服务，保留配置 | `sudo apt remove ht2usrp` |
| 同时清除软件包管理的配置 | `sudo apt purge ht2usrp` |

两种方式都保留蓝牙配对、用户创建的备份和专用的非登录账户 `ht2usrp`。重要配置建议另存一份到 `/etc/ht2usrp/` 以外。

[配置参考](docs/CONFIGURATION.md) · [English](README.en.md) · [MIT + NO CLAUDE 许可证（MITNC-1.0）](LICENSE)
