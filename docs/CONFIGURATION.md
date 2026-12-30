# ht2usrp 配置参考

[安装与运行指南](../README.md) · [English README](../README.en.md) · [协议与实机验收](PROTOCOL.md)

默认配置文件为 `/etc/ht2usrp/config.toml`。安装 `.deb` 后，文件里只有注释。运行 `sudo ht2usrp setup` 生成配置，或根据 `/usr/share/doc/ht2usrp/examples/` 下的样例，用 `sudoedit /etc/ht2usrp/config.toml` 填写本机参数。向导和样例均默认禁发。请替换示例 MAC，并核对同机 ASL3 节点的 `duplex` 和端口。

| 部署 | 样例 | TOML 结构 |
| --- | --- | --- |
| 单机收发互斥 | [simplex.toml](../config/examples/simplex.toml) | `mode = "simplex"`，只写 `[rx]` |
| 双机独立收发 | [duplex.toml](../config/examples/duplex.toml) | `mode = "duplex"`，分别写 `[rx]` 和 `[tx]` |

## 未配置与配置错误

以下规则适用于桥接、`--check`、`--probe` 和 `bluetooth status` 读取配置时。空文件、纯空白和仅含注释的文件都视为未配置。`[rx]` 等空表会触发参数校验。读取时允许指向普通文件的符号链接。配置须使用 UTF-8 编码，大小上限为 1 MiB。

| 情况 | 程序行为 |
| --- | --- |
| 直接运行或通过 systemd 启动，默认文件缺失或配置为空 | 提示运行 `sudo ht2usrp setup`，退出码为 0。不会建立蓝牙连接、绑定 USRP 或反复启动 |
| `--check`、`--probe` 或 `bluetooth status` 遇到默认文件缺失或配置为空 | 提示配置，退出码为 78。离线检查只有在运行配置完整有效时才成功 |
| 用 `-c` 显式指定不存在的文件 | 报告路径错误，退出码为 2 |
| 符号链接失效、指向特殊文件、文件超过 1 MiB 或无读取权限 | 报告错误，返回 78。请检查路径和服务用户的读取权限 |
| 编码错误、TOML 语法错误或参数不合法 | 报告错误，退出码为 78。systemd 不会自动重试，请修正并重新校验 |

首次安装后服务保持停止，开机自启默认关闭。配置完成后先运行 `ht2usrp --check`。用 `sudo systemctl start ht2usrp` 单次启动，或用 `sudo systemctl enable --now ht2usrp` 同时启用开机自启并立即启动。参阅[安装指南](../README.md#在-asl3-主机安装)、[开机自启](../README.md#设置开机自启)和[升级与卸载](../README.md#升级与卸载)。

## 顶层参数

所有顶层参数都要写在第一个表名之前。程序会拒绝未知字段和不符合类型的值。时间单位由字段名中的 `ms` 或 `seconds` 指定。

| 参数 | 默认值 | 含义和范围 |
| --- | --- | --- |
| `mode` | 必填 | `"simplex"` 或 `"duplex"` |
| `listen_port` | `34001` | ht2usrp 在 127.0.0.1 监听的 UDP 端口，对应 ASL3 的 `rxchannel` 第一个端口 |
| `asl_port` | `32001` | ASL3 的 UDP 端口，也是 ht2usrp 接受下行语音时检查的源端口。两端均为 1024–65535，必须不同 |
| `cos` | `"audio"` | 何时向 ASL3 报告收到有效信号。可选 `"audio"`、`"sq"`、`"in_rx"`、`"both"` |
| `tx_enabled` | `false` | 允许桥接程序发送发射音频。此开关不控制电台自身的自动发射功能 |
| `expected_tx_hz` | `0` | 0 跳过频率比较。启用发射时，非零值须与读回的发射频率一致。填整数 Hz，最大 1073741823。程序不会写频 |
| `lead_ms` | `100` | 起发前导静音，0–500 毫秒，步长 20 毫秒 |
| `watchdog_ms` | `400` | 100–2000 毫秒。ASL3 下行中断时取消预缓存或结束发射。此项与 systemd 进程看门狗相互独立 |
| `max_tx_seconds` | `180` | 一次发射的程序限时，1–3600 秒。另在电台设置硬件 TOT，以应对链路断开或主机掉电 |

## 下行超时与退发确认

- 启用发射后，服务在每段通话起发前重新读取电台设置、信道内容和状态。预缓存和检查同时进行。自本段首个获准的语音包起，400 ms 内未能通过检查并写完首个蓝牙音频包时，放弃本段。此上限与 `watchdog_ms` 独立。
- 发射期间持续复查，无法确认或发现变化时停止送音并尝试退发。检查有时间间隔，通联期间请勿改频。使用非零 `expected_tx_hz` 可在断线重连时继续限定允许的发射频率。
- 下行空闲和同一进程内的蓝牙重连都会保留已确认的 USRP 序号。连接重建时丢弃待发音频。重复、乱序丢弃或待确认的包均不延长发射看门狗。ASL 归零时通常需要两个连续的语音节拍，0 号丢失且大幅回退时需要三个。自然回绕无需等待。无需新增配置项，详见[序号与重启处理](PROTOCOL.md#usrp-序号与-asl-重启)。
- `watchdog_ms` 从最近一次接受的 USRP 包计时。若到达截止时刻仍未正常松键，即使在同一个 20 ms 调度周期里收到了迟到的松键，也丢弃积压的音频。起发前会取消预缓存，起发后会请求退发。及时收到松键的正常尾音可以排完，仍受 `max_tx_seconds` 和电台状态有效期限制。
- 语音写入遇到阻塞时，程序按 250 ms 写入限时、两台电台的状态有效期、发射设置校验有效期、起发和发射时限以及适用的下行看门狗中最早的时刻复查。每次尝试写入前也会复核保护条件。首字节写出前取消无需退发，部分写入后遇到故障会尝试发送结束帧。
- 每次重建会话先等待 USRP 松键或至少 `watchdog_ms` 的空闲间隔。上一段仍在排尾或等待确认时，新的通话会被整段拒绝。只有结束帧之后发起的状态查询可以确认松键。未确认时请核查 `TX end sent` 之后的日志。
- `expected_tx_hz = 0` 仅跳过与指定数值的比较。程序仍要求确认完整存储信道，检查模式、禁发标记和可读的频差、反频标记。容量未知的设备须有扩展状态或完整设定作为依据。无论启用发射与否，向导及服务都执行固定信道检查。

## 每台电台的参数

`[rx]` 始终必填。双机使用两个不同的电台 MAC，允许共用同一块本地蓝牙适配器。发射参数取自单机的 `[rx]` 或双机的 `[tx]`。

| 参数 | 默认值 | 含义和范围 |
| --- | --- | --- |
| `address` | 必填 | 远端电台的蓝牙 MAC，六组十六进制数，以冒号分隔。用 `ht2usrp bluetooth devices` 核对 |
| `adapter` | `""` | 本机控制器 MAC，用 `ht2usrp bluetooth adapters` 核对。配置中不能填 `hci0`。多个控制器且留空时，常驻服务和只读探测均要求唯一匹配已配对的控制器。日常使用推荐明确填写 MAC |
| `control_channel` | `0` | GAIA 控制通道，0 为 SDP 自动发现，手动指定 1–30 |
| `audio_channel` | `0` | BS AOC 音频通道，范围同上。手动指定的两个通道必须不同 |
| `tx_bitpool` | 可省略 | SBC 发射位池，只能取 18 或 40 |
| `tx_prebuffer_ms` | 可省略 | 发送前等待积累的音频时长，0–300 毫秒，步长 20 毫秒，包含前导静音 |

首次发送前，程序会积累 `tx_prebuffer_ms` 指定的音频时长，前导静音 `lead_ms` 计入缓存。预缓存会增加起发延时。短通联正常松键时可提前发送已缓存的部分。单机在预缓存期间检测到收信会取消整段发射请求。

## 双蓝牙适配器

下面的双机示例可以直接用 `--check` 验证。连接硬件前，请替换两个电台和两个本机适配器的 MAC。若共用一块控制器，两个 `adapter` 填相同的本机 MAC。

```toml
mode = "duplex"
tx_enabled = false

[rx]
address = "AA:BB:CC:DD:EE:01" # RX radio
adapter = "02:00:00:00:00:01" # Local RX adapter

[tx]
address = "AA:BB:CC:DD:EE:02" # TX radio
adapter = "02:00:00:00:00:02" # Local TX adapter
```

## 选择 COS

| `cos` | 判定方法 |
| --- | --- |
| `"audio"` | 默认。以成功解码的 RX 音频包判定，静音包也有效。收到结束帧或超过 180 ms 无包后排空缓存并释放 |
| `"sq"` | 电台状态 `isSq` |
| `"in_rx"` | 电台状态 `isInRx` |
| `"both"` | 上述两位同时为真 |

三个状态模式会在状态有效而音频暂缺时送静音。先确认所选模式不会因错亚音、空闲背景或电台本地提示音打开 ASL。程序保留 DTMF 音频供 ASL 处理。单机起发另检查接收缓存、COS、`isSq` 和 `isInRx`，双机不使用 RX 的忙状态阻止 TX。

在三个状态模式下，程序在 AOC 解析和 SBC 解码之前检查载波条件。静噪条件失效时清除残留的半包和解码历史。已验收的尾音允许排完，单机本地发射静音期间则清空接收队列。收到 `AudioEnd` 或解码出错后，下段语音使用新的解码器。

## 配置保存与日志

`sudo ht2usrp setup` 会在配对前创建缺失的默认目录 `/etc/ht2usrp/`。若用 `-c` 指定其他路径，须事先创建父目录。为防止误改链接目标，向导拒绝覆盖符号链接。

向导遇到文件缺失、零字节、纯空白或随包提供的原始注释模板时，按首次配置处理，跳过覆盖确认和备份。**自行填写的注释仍会备份。** 替换用户配置前，向导会提示确认并在同一目录生成 `ht2usrp-*.toml.bak`。新配置默认禁发，请重新核对端口、静噪判据和时序参数。

向导以 0644 权限保存运行配置，使用同目录的隐藏锁文件（默认 `.config.toml.lock`）协调多个向导。保存前和备份后都会核对原内容，目标变化时停止替换。向导退出时自动释放锁，锁文件保留。请勿手动删除锁文件，或在向导运行期间同时编辑配置。

`HT2USRP_LOG` 是环境变量，不属于 TOML 参数。默认 `info`，临时排查控制请求可选 `debug`，逐帧追踪可选 `trace`。日志级别只作用于本程序，配对输入不会写入协议调试日志。

接通一分钟后首次输出 `USRP downlink` 与 `Bridge online`。有收发或下行数据时约每分钟汇总一次，持续空闲时约每十分钟一次。连接、收发切换、故障与重试日志即时输出。

| 日志 | 如何解读 |
| --- | --- |
| `Station connected` | 本进程累计成功重连次数 `reconnects` 和未能建立桥接的累计尝试次数 `connection_failures`。本轮就绪前连续失败次数为 `retries`。与 systemd 的 `NRestarts` 分开统计 |
| `Connection failed` / `Disconnected` | 前者是桥接尚未就绪，后者是已运行的桥接中断。按 `session_id` 查看同次尝试的角色、适配器、SDP、控制和音频连接 |
| `USRP downlink` | 本次连接的序号、缺包估计、乱序、拒包和 ASL 重启确认计数。禁发时不会跟踪下行语音序号 |
| `Bridge online` | 本次连接累计的 `rx_calls`、`tx_calls`、`rx_duration_ms`、`tx_duration_ms`。接收按 COS 开关计时，发送按首包开始写入到首次成功发送结束帧计时，包含进行中的通话。另列退发确认数、补发结束帧次数和保护停止次数 |
| `TX off confirmed` | 用 `burst_id` 对照本次连接内的发射记录。`key_latency_ms` 为起发状态响应，`release_latency_ms` 为首个结束帧至观察到退发，`confirmation_ms` 为首个结束帧至程序确认。缺少对应状态时省略相应延迟。均为软件观测值，射频时间须另行测量 |

## 修改后如何验证

1. 用 `ht2usrp -c /etc/ht2usrp/config.toml --check` 检查语法和离线计算的发射参数。该命令不访问硬件。
2. 在维护窗口停止正在运行的服务，再用 `ht2usrp --probe 60` 检查信道、静噪和实际收音。若控制器关闭，先检查 `ht2usrp bluetooth adapters`。只读探测不会开启控制器。
3. 确认目标配置后执行 `sudo systemctl restart ht2usrp`。程序启动时读取配置，蓝牙重连不会重新加载文件。服务固定使用 `/etc/ht2usrp/config.toml`，临时传给命令行的 `-c` 只对当次调用生效。
4. 用 `sudo journalctl -u ht2usrp -n 80 --no-pager` 核对 `Bridge ready` 中的角色、MAC、发射权限、bitpool 和预缓存。如果要恢复向导备份，先检查备份中的发射开关，按向导打印的路径还原，并确保服务账户 `ht2usrp` 能读取配置。

DEB 安装时创建专用系统账户和同名组 `ht2usrp`。用 `systemctl show ht2usrp -p User -p Group -p DynamicUser` 核对运行身份。卸载时保留账户，便于重新安装时沿用原 UID。

服务启用 CPU 和内存统计。若系统不提供 `MemoryCurrent` 或 `MemoryPeak`，可在服务运行时查看主进程当前及峰值驻留内存。

```sh
pid=$(systemctl show ht2usrp -p MainPID --value)
ps -p "$pid" -o pid,etime,%cpu,rss,nlwp,cmd
grep -E '^(VmRSS|VmHWM|Threads):' "/proc/$pid/status"
```
