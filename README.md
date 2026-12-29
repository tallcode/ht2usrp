# ht2usrp

ht2usrp 用 Rust 将威诺 VR-N7500 / VR-N7600 的经典蓝牙音频和收发状态接入同机 ASL3 的 `chan_usrp`。支持单机收发、双机双工，以及分别绑定两块蓝牙适配器。ASL3 的 `app_rpt` 继续管理本地转发、IAX2、CW 台号、语音播报、DTMF、自动连接和尾音。

**四个样例默认禁发。两款电台均待本项目实机联调。** 已对照六个开源项目和公开的 VR-N7600 样机记录，固件兼容性、亚音判定、射频隔离、双路蓝牙持续吞吐和延时仍需在目标设备验证。见 [协议依据与验收清单](PROTOCOL.md)。

**松键和重连保护**　同一进程内重连蓝牙时保留已确认的 USRP 序号，清空历史音频。ASL 重启丢失 0 号包后，可通过多个节拍的连续新语音恢复。单工遇忙、重连保护期和上一段尚未退发时，拒绝的语音不会在条件恢复后从中途补发。[序号与重启处理](PROTOCOL.md#usrp-序号与-asl-重启)

**机型识别只使用 `GET_DEV_INFO` 的产品号。** 内置表仅收录完整产品号 `0x0001` 的 VR-N7500。VR-N7600 的产品号待实机确认，请在向导提示时手选 `2`，或在对应电台的配置里写 `model = "vr-n7600"`。用 `ht2usrp --probe 60` 获取 `model_key`，确认后可在 `[model_map]` 表里添加映射，重启服务生效。蓝牙名称仅显示，改名不影响选择。[映射表配置](CONFIGURATION.md#机型识别与手动覆盖) · [识别依据](PROTOCOL.md#vr-n7600-的兼容性边界)

## 快速开始

1. 从 [GitHub Releases](https://github.com/tallcode/ht2usrp/releases) 下载对应架构的 `.deb` 和 `SHA256SUMS`，按[安装步骤](#安装-deb-包)校验并安装。已有节点请看[升级与卸载](#升级与卸载)。
2. 断开手机和 HTCommander，选择固定 FM 存储信道，关闭扫描、双守候和音频中继。确认系统蓝牙服务已启动，执行 `sudo ht2usrp setup`，核对电台 MAC，完成配对和连接测试后保存。
3. 保持 `tx_enabled = false`，执行 `ht2usrp --check` 和 `ht2usrp --probe 60`，用实际收音核对频率、静噪和音频。
4. [接入 ASL3](#3-接入已有-asl3-节点) 后用 `sudo systemctl start ht2usrp` 试运行。确认日志出现 `Bridge ready`，再核对有效收音期间的 `RX COS` 和 ASL3 包计数。需要开机自启时，单独执行 `sudo systemctl enable ht2usrp`。

[配置参数与双适配器示例](CONFIGURATION.md) · [蓝牙命令](#独立蓝牙管理命令) · [断电恢复验收](#断电恢复验收) · [故障排查](#5-发射验证与故障处理) · [开发与测试](#开发与测试)

### 选择部署方式

| 电台组合 | 配置样例 | ASL3 节点 | 流向 |
| --- | --- | --- | --- |
| 一台 VR-N7500 | [simplex.toml](config/examples/simplex.toml) | `duplex = 1` | 同一 MAC 收发互斥。收信期间拒绝当前整段发射请求 |
| 两台 VR-N7500 | [duplex.toml](config/examples/duplex.toml) | `duplex = 2` | RX MAC 上行送 ASL，ASL 混音及本地转发后下行送 TX MAC。允许同时收发 |
| 一台 VR-N7600 | [vr-n7600.toml](config/examples/vr-n7600.toml) | `duplex = 1` | 一台收发互斥，选用 N7600 发射参数 |
| 两台 VR-N7600 | [vr-n7600-duplex.toml](config/examples/vr-n7600-duplex.toml) | `duplex = 2` | RX 只收，TX 只发，支持更换一端机型 |

```text
接收机 ── BS AOC / SBC ──▶ ht2usrp ── 8 kHz PCM + COS ──▶ chan_usrp ──▶ app_rpt
发射机 ◀── SBC + AudioEnd ─ ht2usrp ◀── PCM + PTT ───────── chan_usrp ◀──┘
```

每台电台占用两条 Classic RFCOMM 连接，一条 GAIA 控制、一条 BS AOC 音频。双机时共四条。只取 RX 的接收音频与 COS，只向 TX 送发射音频，同时监视两台电台的状态。适配器没有 RX 到 TX 的直接音频通路。无需同时运行 HTCommander、HT App 或另一套 AllStar 客户端。

## 在 ASL3 主机安装

ht2usrp 用 Rust 实现 SBC 编解码、重采样、GAIA、SDP 和 USRP，直接使用 Linux 蓝牙套接字和 BlueZ 的 D-Bus 接口。主机需要支持经典蓝牙、L2CAP 和 RFCOMM。预编译包使用系统 glibc 和 libgcc，运行时无需 Rust、Python、FFmpeg、`libsbc`、`sdptool` 或声卡。

### 安装 deb 包

发布包在 Debian 12（Bookworm）环境构建。先在目标主机上运行 `dpkg --print-architecture`。按输出结果从[同一次发布](https://github.com/tallcode/ht2usrp/releases)下载一个安装包和 `SHA256SUMS` 到空目录。

| 系统架构 | 适用主机 | 安装包 |
| --- | --- | --- |
| `amd64` | Intel / AMD 64 位 Linux | `ht2usrp_X.Y.Z_amd64.deb` |
| `arm64` | 运行 64 位系统的树莓派 | `ht2usrp_X.Y.Z_arm64.deb` |

`armhf` 是 32 位系统，不能安装 `arm64` 包。以下命令在下载目录执行。将示例中的 `1.2.3` 换成发布版本，省略标签开头的 `v`。校验清单包含两个架构，使用 [`--ignore-missing`](https://manpages.debian.org/bookworm/coreutils/sha256sum.1.en.html) 只核对已下载的包。确认所选文件显示 `OK` 后再安装。

```sh
version=1.2.3
package="ht2usrp_${version}_$(dpkg --print-architecture).deb"
sha256sum --check --ignore-missing SHA256SUMS &&
  sudo apt update &&
  sudo apt install "./$package" &&
  ht2usrp --version
```

**首次安装会注册 `ht2usrp.service`，不会启动该服务或启用开机自启。** APT 会安装所需的 BlueZ 等依赖。软件包不会配对电台或改动 ASL3。运行 `sudo ht2usrp setup` 开始配置。

| 已安装的文件 | 用途 |
| --- | --- |
| `/usr/bin/ht2usrp` | 命令行工具与桥接服务共用的程序 |
| `/etc/ht2usrp/config.toml` | 运行配置，初始模板仅有注释 |
| `/usr/share/doc/ht2usrp/examples/` | 单工、双工和 VR-N7600 示例，全部禁发 |
| `/usr/share/doc/ht2usrp/` | README、配置参考、协议与实机验收说明、许可证 |

**未配置时启动会怎样？** 默认配置缺失、为空或只有注释时，桥接程序提示执行 `sudo ht2usrp setup`，在访问蓝牙或打开 USRP 前返回 0。服务保持停止，可用 `sudo journalctl -u ht2usrp -n 20 --no-pager` 查看提示。此时 `--check`、`--probe` 会返回非零状态，便于脚本识别。配置保存后仍需手动启动。详见[退出码和处理方法](CONFIGURATION.md#未配置与配置错误)。

### 升级与卸载

**升级**　先备份当前配置。

```sh
sudo cp -p /etc/ht2usrp/config.toml "/etc/ht2usrp/config.toml.$(date +%Y%m%d-%H%M%S).bak"
```

下载新版本的安装包和校验清单，按[安装步骤](#安装-deb-包)校验并安装新包。`/etc/ht2usrp/config.toml` 由 dpkg 作为配置文件管理。如果升级时提示选择配置文件版本，请保留本机版本。升级脚本保留开机自启选择，不会主动重启服务。`ht2usrp --version` 显示磁盘上新程序的版本。

升级完成后，先运行 `ht2usrp --check` 核对 MAC、发射权限和参数。确认空闲且电台已退发，再在维护窗口切换运行版本。[`try-restart`](https://manpages.debian.org/bookworm/systemd/systemctl.1.en.html) 只重启正在运行的服务，原先停止的服务仍保持停止。

```sh
sudo systemctl try-restart ht2usrp
sudo journalctl -u ht2usrp -n 30 --no-pager
```

**卸载**　确认电台已退发并执行 `sudo systemctl stop ht2usrp`。以下两种操作都保留 BlueZ 配对。

| 目的 | 命令 |
| --- | --- |
| 移除程序和服务，保留运行配置 | `sudo apt remove ht2usrp` |
| 同时清除软件包管理的配置 | `sudo apt purge ht2usrp` |

执行 `purge` 前请将要保留的配置备份到 `/etc/ht2usrp/` 之外。`purge` 还会清除向导锁文件 `.config.toml.lock`，保留向导生成的配置备份。若目录仍有文件，请自行核对。

## 1. 运行蓝牙配置向导

安装后可在主机控制台或 SSH 中配置。先断开手机 HT App 和 HTCommander。逐台确认固定 FM 存储信道、频率、亚音和静噪，关闭音频中继、扫描和双守候。双机 RX 建议在电台上禁发，TX 设置电台自身的限时保护（TOT）。

如桥接服务正在运行，先在维护窗口执行 `sudo systemctl stop ht2usrp`。向导需要独占电台连接，运行期间不会自行停止或重启服务。

```sh
sudo systemctl enable --now bluetooth
sudo ht2usrp setup
```

1. 选单工（一台电台）或双工（两台电台）。只有一块本机蓝牙适配器时自动使用它。如果有多块，双工下可以为 RX 和 TX 选择相同或不同的适配器。向导按控制器 MAC 保存绑定，重启后无需依赖 hci 编号。
2. 按提示让对应电台进入配对模式。VR-N7600 可双击 P0 或选择菜单里的 Pairing。[VR-N7600 说明书第 11 页](https://pileupdx.com/wp-content/uploads/2025/09/VR-N7600-Manual.pdf#page=14) 按回车后扫描经典蓝牙 12 秒。列表也包含该适配器的缓存设备，设备出现不代表此刻在线。可选择重新扫描。
3. 按 MAC 选择电台，核实角色。确认后向导会配对并设为可信，已配对的设备复用现有配对。若要求确认配对码或输入 PIN，请按提示操作，输入的 PIN 在终端可见。双机依次操作 RX、TX，TX 列表排除已选的 RX 地址。
4. 向导对每台电台自动发现 SDP 通道，读取 GAIA 设备信息、状态和设定，连接 BS AOC 音频。双机同时维持四条连接，全部连通后观察 5 秒。检查遵循正式桥接的启动条件，期间不打开 USRP、不发射。空闲时无需有语音。测试通过仅表示连接和状态检查通过，仍需用下一节的探测验证实际收音。
5. 连接失败可修复后重试。连通后向导根据每台电台的 `GET_DEV_INFO` 独立判断型号。识别成功时跳过型号提问，未能识别时请按机身型号选择 `1`（VR-N7500）或 `2`（VR-N7600）。其他机型请退出。自动识别的电台会跟随 `[model_map]`，只有手选的电台才写入 `model`。核对机型和 MAC 并确认后才会保存。输入 `q` 可退出向导，已完成的配对、信任和适配器开启状态会保留。

向导默认写入 `/etc/ht2usrp/config.toml`（权限 0644），生成的配置**始终禁发**。已有用户配置时，向导会提示确认，替换前在同目录备份为 `ht2usrp-*.toml.bak` 并打印路径。保留原有的有效型号映射，其余配置按默认值重新生成，已有端口、COS、时序等自定义参数需要复核。详见[配置保存与日志](CONFIGURATION.md#配置保存与日志)。如需先生成新文件对比，可改用以下命令。

```sh
sudo ht2usrp setup -c /etc/ht2usrp/new.toml
ht2usrp -c /etc/ht2usrp/new.toml --check
```

### 独立蓝牙管理命令

下列命令可单独使用，正常执行 `setup` 无需逐条运行。示例 MAC 请换成实机地址。多适配器时 `scan` 和 `pair` 需要用 `--adapter` 指定本机 MAC 或 hci 编号。

```sh
ht2usrp bluetooth adapters
ht2usrp bluetooth devices
sudo ht2usrp bluetooth scan --adapter hci0 --seconds 12
sudo ht2usrp bluetooth pair AA:BB:CC:DD:EE:01 --adapter hci0
ht2usrp bluetooth info AA:BB:CC:DD:EE:01
ht2usrp bluetooth status
```

除 `status` 外，上述蓝牙管理命令均可在尚未配置电台时运行。`status` 只读查询配置中各角色的 BlueZ 连接属性，可在服务运行期间使用。GAIA 和音频通道是否都就绪以服务日志为准。扫描、配对和信任通过 Rust 直接调用 BlueZ 的 [Adapter1](https://bluez.readthedocs.io/en/latest/adapter-api/)、[Device1](https://bluez.readthedocs.io/en/latest/device-api/) 与 [Agent1](https://bluez.readthedocs.io/en/latest/agent-api/) 接口。配对代理只处理当前应用所选设备的请求，无需更换系统默认代理或调用外部命令。

### 修复失效的配对

只在电台重置或认证持续失败时考虑重配。先用 `bluetooth info` 核对本机控制器和电台 MAC。本机仍可显示已配对，例如 BlueZ 5.66 的 `Paired` 会合并经典蓝牙和 LE 状态。[BlueZ 配对状态定义](https://github.com/bluez/bluez/blob/5.66/src/device.c#L985-L1012)

没有配对记录时直接使用上面的 `pair` 命令。已有记录却无法建立经典蓝牙连接时，先停服、断开其他连接，让电台进入配对模式，再执行下列命令。请替换示例地址和适配器。

```sh
sudo systemctl stop ht2usrp
sudo ht2usrp bluetooth pair AA:BB:CC:DD:EE:01 --adapter hci0 --repair
ht2usrp --probe 30
```

**确认删除后，原配对无法自动恢复。** 程序只操作所选适配器上已断开的目标设备，删除前会核对身份、连接和配对状态。重新扫描到同一 MAC 后，还要确认配对和信任。删除后若配对中断，重新进入配对模式，使用普通 `pair` 重试。确认探测结果后再启动服务。日常重连、`setup` 和 `--probe` 均不会自动删除配对。

### 可选的手动配对方式

1. 在 HTCommander 逐台核对 MAC、固件、固定 FM 存储信道、频率、亚音和静噪。验机时打开音频，**关闭「音频中继」并读回确认**。也关闭扫描、双守候及与节点无关的自动发射功能。双机 RX 端建议在电台上禁发。为 TX 端设置电台自身的发射限时（TOT）。
2. 断开 HTCommander 和手机应用。将电台置于蓝牙配对状态，在树莓派执行 `bluetoothctl`。以下地址都是示意，按实机替换。按配对提示确认，双机对另一台重复操作。

```text
list
power on
agent on
default-agent
scan bredr
pair AA:BB:CC:DD:EE:01
trust AA:BB:CC:DD:EE:01
info AA:BB:CC:DD:EE:01
scan off
quit
```

如使用两块本地蓝牙适配器，先在 `bluetoothctl` 中用 `select 本地MAC` 选中对应控制器再配对，并在相应表中填写 `adapter`。单控制器可先尝试连接两台。如果并发时掉帧或断链，再分配两块独立适配器。双机还需按实际收发频率做好双工器、天线隔离、功率及散热设计。

## 2. 先做只读探测

**手写配置可省略 `model`。** 已配对、单适配器、使用默认端口和 VR-N7500 参数时，最小单工配置如下。请将示例地址替换成电台 MAC。省略 `tx_enabled` 会保持禁发。

```toml
mode = "simplex"

[rx]
address = "AA:BB:CC:DD:EE:01"
```

如果使用 VR-N7600，请在它的 `address` 下面添加 `model = "vr-n7600"`，采用 bitpool 40 和预缓存 300 ms。未识别且未指定时沿用 bitpool 18 和预缓存 0 ms。双机改用 `mode = "duplex"` 并在 `[tx]` 填写另一台电台的 `address`。两台可以是不同型号。详见[自动识别与手动覆盖](CONFIGURATION.md#机型识别与手动覆盖)。

**用过向导可直接检查配置。** 手动配置一台 VR-N7600 时，可查看下面的样例，把所需内容写入运行配置并替换 MAC。双机参考 `vr-n7600-duplex.toml`。服务以动态用户运行，需能读到配置文件。

```sh
cat /usr/share/doc/ht2usrp/examples/vr-n7600.toml
sudoedit /etc/ht2usrp/config.toml
```

向导和手动配置都可在服务停止时执行以下检查。自定义配置文件用 `-c 文件路径` 指定。

```sh
ht2usrp --check
ht2usrp --probe 60
```

- 将 `[rx].address` 和双机时的 `[tx].address` 改为对应电台 MAC。单机只保留 `[rx]`。顶层参数必须写在第一个 TOML 表之前。更换已安装的配置前先备份。
- `--check` 离线检查配置语法和参数，并列出合并后的映射表。`output_model=auto` 时显示 `offline fallback`，表示未连机时的备用值。`--probe` 中的 `model_key` 是对应产品号的映射键，`detected_model` 是查表结果。手动指定时以 `configured_model` 为准，服务日志的 `Bridge ready` 显示实际发射参数。开发机可用 `cargo run --locked -- -c config/examples/simplex.toml --check`，无需蓝牙设备和编解码库。
- `--probe 60` 连接控制和音频、读状态并订阅通知，连接完成后观察 60 秒再退出。时长可选 1–3600 秒。它不会打开 USRP 或发送发射音频，即使配置已允许发射。已运行服务时先执行 `sudo systemctl stop ht2usrp`，测试后按需恢复服务。
- 对照日志里的 `memory`、`rx`、`tx`、`autoRelay=false`、`aoc`、`sq`、`rx` 状态位、`SBC header` 和 `AudioEnd`。频率单位为 Hz，亚音为协议原值。当前解码器要求 32 kHz 单声道 SBC。先测空闲、错误亚音、正确亚音的静载波和讲话，再确定 `cos`。探测模式不会写频或关闭电台已有的自主发射功能。

多块适配器且未指定本机 MAC 时，探测与服务都要求唯一匹配一条配对记录。探测不主动开启适配器。探测允许部分可选读回失败，信道高位不明时会跳过该信道的读取并输出警告。正式服务和向导要求能验证完整信道与重要设置。若探测成功但服务反复重试，先查日志中的第一条拒绝原因。有关静噪判据、混合机型、SBC 参数、端口及时限，见[配置参考](CONFIGURATION.md)。

## 3. 接入已有 ASL3 节点

保留原节点号、IAX、ID 和定时配置，先备份。在 `/etc/asterisk/modules.conf` 确认允许加载 `chan_usrp.so`。若存在对应 `noload` 则取消该行，按现有加载方式按需使用 `load => chan_usrp.so`。在 `/etc/asterisk/rpt.conf` 的目标节点段替换原设备通道，检查模板或已有的 `txchannel` 不会将下行指向其他设备。

```ini
rxchannel = USRP/127.0.0.1:34001:32001
duplex = 2
```

上例为双机本地中继，单机改为 `duplex = 1`。第一个端口是 ht2usrp 的 `listen_port`，第二个是 ASL 的 `asl_port`。适配器只接受来自对应回环地址和端口的语音与结束包。ASL 的 USRP 驱动可能监听所有网卡，应限制外部对 UDP 32001 的访问，不要将这些端口转发到公网。

确认 `tx_enabled = false`，在维护窗口使 ASL 配置生效。重启 Asterisk 会中断本机其他节点和现有通联。

```sh
sudo systemctl restart asterisk
sudo systemctl start ht2usrp
sudo asterisk -rx 'module show like chan_usrp'
sudo asterisk -rx 'usrp show'
sudo journalctl -fu ht2usrp
```

对照 `RX COS on/off` 与 `usrp show`。空闲时接收计数应停止增长，有效载波时约每秒 50 个语音包。此阶段 ASL 仍可能向已连接的网络节点转发收到的音频，联调时先断开不需要的链路。

## 4. 连接日志与恢复

### 主机和电台同时上电

完成配对并保存可读的 `/etc/ht2usrp/config.toml` 后，按需启用 `bluetooth` 和 `ht2usrp` 的开机自启。向导不会启动或启用桥接服务。

| 目的 | 命令 |
| --- | --- |
| 现在启动，不改变开机设置 | `sudo systemctl start ht2usrp` |
| 启用开机自启 | `sudo systemctl enable ht2usrp` |
| 同时启用开机自启并立即启动 | `sudo systemctl enable --now ht2usrp` |
| 关闭开机自启并立即停止 | `sudo systemctl disable --now ht2usrp` |

请单独确认电台恢复供电后能自行开机、启用蓝牙、回到预期固定信道。主机无法通过蓝牙唤醒尚未开机的电台。[VR-N7600 说明书](https://fccid.io/m/42bcdd9242f0ceaeaef35209aff927f4c336e28d60a3dfa3043b47fb1b2b3121.pdf#page=19) 描述了长按 P0 开机的操作。是否支持断电来电自启需要按手头固件和供电方式实测。

桥接服务每轮重新读取 BlueZ 控制器和配对记录，并尝试开启所需的本机适配器。BlueZ 的 [Powered 属性](https://bluez.readthedocs.io/en/latest/adapter-api/) 在重启或拔插后可能复位。指定 `adapter` 时，按本地 MAC 重新匹配 hci 编号。留空且有多块控制器时，选唯一与该电台配对的控制器。多块同时配过同一台电台时，请明确填写适配器 MAC。双机在连接前检查两端。服务不解除 rfkill、不覆盖封锁、不自动重新配对，缺失的配对记录若始终未恢复，需停服后重新配对。

| 阶段 | 限时和恢复行为 |
| --- | --- |
| 系统 D-Bus、BlueZ、适配器和配对检查 | 每轮合计 8 秒。未就绪、控制器缺失或配对记录尚未加载时，等待下一轮 |
| SDP、RFCOMM 和电台初始化 | SDP 最多 20 秒，单次 RFCOMM 最多 20 秒，GAIA 单次请求最多 3 秒。音频通道快速失败时每隔 700 毫秒重试，总计最多 3 次。超时直接结束本轮 |
| 单台电台连接总限时 | 以上电台连接步骤合计每台最多 60 秒。双机先 TX 后 RX，分开计时。第二台连接期间继续监控第一台 |
| 正常运行 | 电台状态超过 3 秒未刷新或音频写入超过 250 毫秒，结束会话并重连。空闲时无接收音频正常。仅靠静默无法检测音频通道无报错的单向故障 |
| 进程无响应 | 主事件循环每 10 秒给 systemd 发送心跳，连接和重试等待期间也会发送。30 秒未收到心跳时由 [systemd 看门狗](https://manpages.debian.org/bookworm/systemd/systemd.service.5.en.html) 处理，进程退出后等 5 秒重启。手动 `systemctl stop` 会保持停止 |

**重试间隔由故障类型决定。** 单轮连接耗时另计。常驻服务连续在线 60 秒后重置失败计数。只读 `--probe` 只尝试一次，向导连接失败时可选择重试。

| 故障 | 服务行为 |
| --- | --- |
| 暂时无法连接或蓝牙断开 | 等待 1、2、4、8、16、30 秒，之后每次 30 秒 |
| 需要配对记录但尚未找到 | 前五次失败沿用普通退避，之后此类错误每 60 秒重试，留出开机加载密钥的时间 |
| 发射频率不匹配、信道不明、扫描或双守候开启 | 拒绝启动或结束当前会话，每 30 秒重新核对电台 |
| 默认配置缺失、为空或只有注释 | 提示运行 `sudo ht2usrp setup` 后正常退出，`Restart=on-failure` 不会重启它 |
| 配置不可读或 TOML 语法、字段或参数无效 | 进程返回 78，随包提供的 systemd 单元禁止因此循环重启。修正文件并通过 `--check` 后，执行 `sudo systemctl restart ht2usrp`。[systemd 的重启例外规则](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#RestartPreventExitStatus=) |

### 断电恢复验收

首次测试保留 `tx_enabled = false`，断开会抢占蓝牙的手机或桌面应用。在维护窗口正常关闭主机后再做同时上电测试。另测主机先开机、电台延迟两分钟开机、双机只重启其中一台，以及重新插入同一块 USB 蓝牙适配器。每次都应能在电台就绪后重新出现 `Bridge ready`，无需手动配对或重启服务。

```sh
systemctl is-enabled bluetooth ht2usrp
systemctl status ht2usrp --no-pager
ht2usrp bluetooth status
sudo journalctl -b -u ht2usrp -o short-monotonic --no-pager
sudo asterisk -rx 'usrp show'
```

`active (running)` 表示进程在运行，等待电台时也可能显示该状态。检查最新的 `Status` 和日志。进程允许 Asterisk 晚启动，`Bridge ready` 只确认本地 UDP 端口和电台已就绪。实际接入 ASL3 后还需用有效收音核对 `RX COS` 和 `usrp show` 计数。

### 日志判读

用 `sudo journalctl -fu ht2usrp -o short-iso` 实时查看。每次连接按角色输出 `RX`、`TX` 或 `RX/TX`，记录远端地址、设备名称、选中的本地适配器、控制和音频通道、硬件和固件原值、存储信道和连接用时。BlueZ 缺少名称时尝试别名，再回退到 `unknown`，不影响按 MAC 连接。

运行日志由 `tracing` 输出到标准错误，默认级别为 `info`。每轮连接都有 `session_id`，通过它可以把两台电台的日志对应到同一轮连接。可临时用 `HT2USRP_LOG=debug ht2usrp --probe 30` 查看查询细节。`trace` 还会输出 USRP 包序号、按键和队列信息，日志量较大，只宜临时使用。诊断日志含设备名称、MAC 与频率，对外分享前请检查并脱敏。

- `connected` 行的 `role`、`address`、`name` 可用于确认电台身份。该行表示该台设备的两条蓝牙连接已建立。`Bridge ready` 表示整组设备及 USRP 端口就绪。只读探测收到语音时会打印 `SBC header`，收到结束帧时会打印 `AudioEnd` 和包数。用 `--check` 查看发射端配置的 bitpool 和预缓存。
- 运行期间每分钟的 `Bridge online` 记录本次连接的接收包数、解码错误数及比例、已发送的 20 ms 发射帧数、拒绝的 UDP 包数、待发帧数（`tx_queue`）、保护停发或取消次数（`tx_safety_stops`）及两台设备上次有效状态距今的毫秒数。收信错误只在连续计数为 1、2、4、8 等时记录，连续 50 包错误触发重连。
- 任一侧控制流或音频流断开、任一侧 HT 状态超过 3 秒未刷新，或重要设置变化时，退出本次桥接。程序释放 ASL 的 COS，若已开始发射则尝试发送 `AudioEnd`。双机模式会一起重建四条连接。恢复期间本机收发均暂停，避免只剩发射一端继续工作。
- `USRP sequence restart confirmed` 会显示旧序号和新序号。通常收到归零后的第二个连续语音节拍即可确认。若 0 号包丢失且序号明显回退，确认需要三个连续的语音节拍。重复包、一个节拍内积压的多帧均不能单独完成确认。极短的新通话可能被舍弃，下一段仍可重新确认。
- 每分钟的 `USRP downlink` 显示最近确认的序号、重复和乱序次数、推测缺包数、候选与确认重启次数、被序号检查拒绝的语音和松键包数，以及当前是否拒发。计数从本轮蓝牙连接建立后累计。检查实际松键时仍需查看 `TX end sent` 和 `TX off confirmed`。
- `Connection failed` 表示本轮尚未完成启动，`Disconnected` 表示已上线后断开。两者都记录故障环节、原因、本轮耗时、在线时长及下次尝试时间。每次重连都会重新读取信道和保护设置、丢弃旧音频，等待 USRP 松键或空闲间隔后才允许重新起发。
- 程序捕获会话内可展开的 panic 并丢弃本次状态。systemd 在进程异常退出后尝试重新启动。强制杀进程、断电和蓝牙故障可能使松键信号无法送达，须配置电台硬件 TOT。

### 如何判断是否已经松键

正常顺序是 `TX start` → `TX end sent` → `TX off confirmed`。第二条只表示结束帧写入音频连接。第三条要求控制通道在最近一次写入之后发起查询并读回 TX 关闭。旧查询或积压的空闲通知无法单独完成确认。实际载波是否消失仍要用独立设备核验。

- 首次成功写入语音前仍会检查单机接收忙。相邻两个 20 ms 节拍之间的接收忙或电台提前退发也会触发保护。蓝牙写阻塞时，每次续写前都会检查两端状态、下行看门狗和最大发射时限。
- 正常松键会送完已接受的语音及尾静音。若松键到达时下行已超时，立即丢弃未送出的音频。尚未起发时直接取消。
- 排尾或等待确认时又收到按键，会拒绝新一整段，避免把前后两段拼成一次长发射。确认退发后仍需满足 USRP 松键或空闲间隔、状态新鲜以及单机忙信道保护。
- 最近一次结束帧写出至少 500 ms 后，新状态仍报告正在发射时，最多补发两次。紧随其后的空闲通知不会抹掉补发依据。重试后仍报告发射会锁止本次会话的 TX。服务退出或双机任一端断线时，如仍需退发且有剩余次数，会在关闭 TX 连接前限时尝试一次。出现 `unkey not confirmed`、`TX cleanup failed` 或 `TX locked` 时立即核对电台。

## 5. 发射验证与故障处理

在许可的受控环境、低功率和合适的假负载下，核对 TX 电台身份、频率、亚音、禁发标志、TOT 和收发隔离。请选择绝对频率的固定 FM 存储信道，关闭反频、频差模式及脱网直通。把 `expected_tx_hz` 设成已确认的 TX 存储信道发射频率（整数 Hz），再将 `tx_enabled` 改为 `true`，检查配置并重启适配器。

```sh
ht2usrp --check
sudo systemctl restart ht2usrp
sudo journalctl -u ht2usrp -n 80 --no-pager
```

1. 从 ASL 触发短播报或 ID，确认 `TX start`、实际起发、`TX end sent`、`TX off confirmed` 与实际松键。按首字完整性调节 `lead_ms`，默认 100 ms。正常尾音和定时留给 ASL。
2. 单机确认收信期间不会起发、发射回显不会触发接收。双机确认 RX 持续收信时 TX 可发射，ASL 本地转发只有一路，TX 的接收与回显不会回灌。对比 TX 开关前后 RX 灵敏度和掉帧。
3. 检验失去 USRP、蓝牙断开、单台掉电、重连和超时。正常停止或异常退出时会尝试发 `AudioEnd`。蓝牙已断或进程被强制杀死时无法保证送达，必须依靠电台自身的 TOT。若实际仍在发射，立即在电台端停发并排查。

| 情况 | 处理 |
| --- | --- |
| `BlueZ not ready` | 执行 `systemctl status bluetooth` 和 `ht2usrp bluetooth adapters`。核对适配器 MAC、供电和 rfkill 状态 |
| `pairing not loaded` | 先等待下一轮重试。若一直出现，用 `ht2usrp bluetooth info 电台MAC` 检查对应控制器上的配对记录。确实丢失时停服后用 `sudo ht2usrp bluetooth pair 电台MAC --adapter hci0` 恢复，替换为实际控制器 |
| `cannot verify upper channel bits` 或 `skipping ambiguous channel read` | 固定在一个存储信道，检查设定应答、状态长度与电台显示。信道 4 与 20 的低四位相同，不能仅凭短状态判断。容量未知又无完整应答时保持禁发 |
| `GAIA checksum mismatch` | 错帧已丢弃。若持续出现，记录固件、角色和报错频率，排查控制链路及固件差异 |
| 显示已配对但认证一直失败 | 核对适配器、近端占用和手机连接。若主机仍有旧记录，参阅[修复失效的配对](#修复失效的配对) |
| `multiple matching adapters` | 在相应电台表的 `adapter` 中填写本机控制器 MAC，运行 `--check` 后重启服务 |
| `Bridge ready` 但 ASL3 没有收音 | 先确认日志里有 `RX COS on`。有则核对 `chan_usrp`、节点号和端口方向，无则停服用 `--probe` 检查音频和静噪 |
| SDP 找不到唯一通道 | 可选用外部诊断工具 `sdptool browse 电台MAC` 查看 SPP 与 BS AOC 的 RFCOMM 通道。按需填写 `control_channel` 和 `audio_channel`，取值 1–30，0 表示自动。避免使用 HFP 的 AT 命令通道 |
| 连接反复重建 | 检查配对的本地适配器、占用连接的应用、`autoRelay`、扫描、双守候、VFO、设置或信道回读失败。查看日志中失败的角色和阶段，检查是否有连续解码错误、状态超时或配置变化 |
| TX 被抑制 | 检查 `tx_enabled`、FM 存储信道、禁发和脱网直通开关（talkaround）、`expected_tx_hz`、RX 忙状态及控制连接。频率设为 0 表示不比较。程序只核对读回值，运行时不要更改电台设置 |
| ASL 重启后短语音没有发出 | 查看 `usrp_last_seq`、`usrp_restart_candidates` 和 `usrp_restart_confirmed`。核对上段退发确认、空闲间隔和 ASL 端口。若语音总在同一批到达，检查系统负载和 UDP 积压 |
| 发射异常 | 电台提前结束发射、超过 `watchdog_ms` 无下行帧、超过 `max_tx_seconds`、状态过期或积压过多会停发。结束后若新状态仍报 TX，最多补发两次结束帧，持续异常会锁止本次连接的 TX。重连须先收到松键或观察到空闲间隔 |

完整协议、项目对比、参考版本和联调项目见 [PROTOCOL.md](PROTOCOL.md)。

## 开发与测试

以下命令在源码目录中以普通用户身份执行。需要 Rust 1.87 及以上版本。使用 rustup 时，若缺少检查工具，可运行 `rustup component add rustfmt clippy`。

| 任务 | 命令 | 说明 |
| --- | --- | --- |
| 格式化源码 | `make fmt` | 执行 `cargo fmt --all`，会改写格式不符合要求的文件 |
| 检查格式和警告 | `make lint` | 格式只读检查，Clippy 检查所有目标和特性，警告视为错误 |
| 一次完成检查与测试 | `make check` | 依次运行 `make lint` 和 `make test` |
| 查看内部模块文档 | `cargo doc --locked --no-deps --document-private-items` | 打开 `target/doc/ht2usrp/index.html` |
| 构建本机程序 | `make build` | 执行 `cargo build --release --locked`，源码版本固定为 `0.0.1` |
| 构建本机架构的 Debian 包 | `make deb` | 调用 `scripts/build-deb.sh`，在 `dist/` 下生成本机对应的 `ht2usrp_0.0.1_amd64.deb` 或 `ht2usrp_0.0.1_arm64.deb` |

在 Debian 12 上打包时，先准备 `build-essential`、`debhelper`、`dpkg-dev` 和满足版本要求的 Rust 工具链。首次构建需要联网下载 `Cargo.lock` 指定的依赖或准备相应缓存。可用 `scripts/build-deb.sh v1.2.3` 验证特定版本的包，该命令只在本机生成安装包。

### 源码分工

下表的 Rust 模块均位于 `src/` 下。仓库根目录的 `config/` 保存默认模板和配置示例，`debian/` 保存软件包元数据、安装规则和维护脚本。

| 模块 | 职责 |
| --- | --- |
| `main.rs`、`cli.rs`、`setup/`、`config/` | 参数和终端输入、向导与管理命令、配置默认值及文件保护 |
| `bluez.rs`、`pairing.rs`、`bluetooth.rs`、`sdp.rs` | 适配器解析、配对代理、套接字与服务发现 |
| `model.rs` | 校验 `model_map`，分别查找 `GET_DEV_INFO` 长、短应答的产品号 |
| `radio/` | GAIA 分帧与校验、顺序请求和事件、信道与发射条件核验 |
| `bridge/mod.rs`、`bridge/rx.rs` | 20 ms 调度、收音门控、音频写入与写入前检查 |
| `bridge/usrp.rs`、`bridge/usrp/` | 本机 UDP、批内重排、可信序号和重启确认 |
| `bridge/tx.rs`、`bridge/tx/` | 发射状态机、整段拒发、下行音频入队及退发重试 |
| `audio.rs`、`sbc.rs` | AOC 封装、重采样和 SBC 编解码 |
| `runtime.rs`、`failure.rs`、`service.rs` | 会话、故障分类、退出清理、重连与 systemd 通知 |

### GitHub Actions

| 工作流 | 触发条件 | 执行内容 |
| --- | --- | --- |
| [ci.yml](https://github.com/tallcode/ht2usrp/blob/main/.github/workflows/ci.yml) | 仅推送到 `main` | 运行 Rust 单元、回环和 CLI 测试，在 `amd64`、`arm64` 隔离环境中检查 Debian 包的[安装、升级、卸载和空配置行为](PROTOCOL.md#软件包验收) |
| [release.yml](https://github.com/tallcode/ht2usrp/blob/main/.github/workflows/release.yml) | 仅推送 `vX.Y.Z` 格式的标签 | 在 Debian 12 环境分别构建和验证 `amd64`、`arm64` 软件包。双架构均成功后自动上传两个 `.deb` 和 `SHA256SUMS` 到对应的 [GitHub Release](https://github.com/tallcode/ht2usrp/releases) |

发布前请确认目标提交已通过 CI。**无需修改源码版本。** 标签的三段均为数字，例如推送 `v1.2.3` 会使发布包版本、文件名和 `ht2usrp --version` 中的版本号均为 `1.2.3`。`v1.2`、`1.2.3` 和 `v1.2.3-rc.1` 都不会触发发布。

### 离线回归测试

在 macOS 上运行 Clippy 只会检查当前平台启用的代码。修改 Linux 蓝牙套接字或 systemd 通知逻辑后，安装对应 Rust 目标，再检查 Linux 条件编译分支。

```sh
cargo clippy --locked --all-targets --all-features --target aarch64-unknown-linux-gnu -- -D warnings
```

在源码目录执行 `cargo test --locked` 或 `make test`。测试覆盖 SBC 参考向量、通道发现、短应答与信道高位、GAIA 校验、交错通知、跨静噪边界的音频、双机回环、USRP 旧包重放、ASL 重启归零、序号自然回绕、型号识别与手动覆盖、状态过期、短暂忙信道、写阻塞与短写、迟到松键、退发重试、断线恢复和意外异常。可用 `cargo test --locked bridge::` 集中检查收发状态，或用 `cargo test --locked radio::` 检查电台协议。向导测试使用进程内 D-Bus 模拟 BlueZ，覆盖配对确认、拒绝、复用、单工、双工、双适配器、重试和文件保护。可用 `cargo test --locked sequence_regression` 运行序号回归，用 `cargo test --locked duplex_reconnect` 检查跨连接的 SBC 音频和松键。仅使用本地套接字，测试环境须允许回环 UDP。无需真实电台、Asterisk 或外部编解码库。Linux 和 macOS 都可检查配置和运行离线测试，实际蓝牙连接仅支持 Linux。

源码中的 `src/sbc.rs` 实现 BS AOC 所需的 32 kHz 单声道 SBC 子集，接收支持 4/8 子带、4/8/12/16 块、响度和信噪比两种分配方式。开发阶段用 BlueZ libsbc 2.0 独立交叉校验。两端互相成功解码 20,288 帧，合成测试信号的 16 位 PCM 峰值差为 9 个量化单位。仓库包含由脉冲等测试信号生成的固定向量。离线验证不覆盖真实蓝牙链路、固件行为或射频调制质量。

## 许可证与本地配置

本项目采用 [MIT + NO CLAUDE License（MITNC-1.0）](LICENSE)，标识为 `LicenseRef-MITNC-1.0`。使用和分发条件详见 [LICENSE](LICENSE) 与 [上游 1.0 版原文](https://github.com/the-shop/mitnc/blob/main/versions/MITNC-1.0/LICENSE)。第三方依赖沿用各自的许可证。

请保留 `config/config.toml` 的空模板和四份示例配置的占位地址、默认禁发设置。本机配置建议存放在 `/etc/ht2usrp/config.toml`，或在仓库内使用 `*.local.toml`。提交前检查 `git status --short`，避免把设备地址、配对记录、日志和抓包加入仓库。
