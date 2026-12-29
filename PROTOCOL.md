# ht2usrp 调研与验机清单

目标为树莓派运行的 ASL3 节点。HT 接口负责音频和电台状态，Asterisk 的 `app_rpt` 负责本地中继、联网、DTMF、CW ID、播报、定时任务、尾音和正常发射时限。**VR-N7500 和 VR-N7600 均待本项目实机联调。** 下文区分了上游源码、第三方单机实测和本项目采用的参数。

## 可用的开源项目

| 项目 | 已有能力 | 和目标的差距 |
| --- | --- | --- |
| [HTCommander](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/README.md#radio-support) | 列出 VR-N7500 和 VR-N7600，Linux 按设备地址管理控制和音频连接，含 SBC 编解码 | 内置 [AllStar 节点](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/handlers/allstar_node_handler.dart#L284-L381) 订阅一台电台，使用 IAX2。这里需要给本机 ASL3 提供 USRP 设备通道 |
| [SVXLink-BenshiModule](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/README.md#L1-L55) | 列出 VR-N7600，Linux、BlueZ、指定本地适配器、GAIA、SBC 和重连 | 单 MAC 配置，输出 SvxLink NetTrx。其 [Bridge](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/Bridge.cpp#L395-L455) 自行处理静噪、VOX、DTMF 消音。ht2usrp 保留 DTMF 供 ASL 处理 |
| [BenshiNode](https://github.com/SarahRoseLives/BenshiNode/blob/15383acd8e593aa1331d3235ac9f2c1f77b27dd1/README.md#L1-L64) | 支持 VR-N76 / VR-N7600，主动连接 AllStarLink，有[松键看门狗](https://github.com/SarahRoseLives/BenshiNode/blob/15383acd8e593aa1331d3235ac9f2c1f77b27dd1/README.md#L502-L509) | Windows 单工 IAX2 网关，设备角色与这里的双机 USRP 不同 |
| [KY-Benny-HTC](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/README.md#L3-L45) | 作者在 Windows 上实测 VR-N7600 固件 147，有收发音频、收信尾部状态和分包记录 | 使用浏览器和 FFmpeg。其单台设备的结果为本项目选取 N7600 参数提供依据，其他固件与 Linux 双机仍须验证 |
| [AOC Bridge](https://github.com/Marcin648/aocbridge) | Linux 声卡音频发往电台，串口或 fldigi 控制 PTT | 未提供完整 USRP 收发与 COS |
| [BenLink](https://github.com/khusmann/benlink/blob/c4b9d22112402ea193d376f412bc028d1778fdb4/README.md#L34-L46) | 提供两字节和四字节 HT 状态的位定义 | VR-N7500 标为未测试，未列 VR-N7600。[音频实现](https://github.com/khusmann/benlink/blob/c4b9d22112402ea193d376f412bc028d1778fdb4/src/benlink/protocol/audio.py#L54-L83) 将 `03` 作为未知命令，结束填充也不同 |

## VR-N7600 的兼容性边界

**机型识别只使用 GAIA 的 `GET_DEV_INFO`（命令 4）。** 完整应答去掉成功码后，第 0 字节为厂商，第 1、2 字节为大端产品号。HTCommander 的产品表中 `0x0001` 对应 VR-N7500，`0x0002` 对应 VR-N76 手台。该表没有给出 VR-N7600 的确定产品号。SVXLink-BenshiModule 也按此格式读取厂商、产品、硬件和固件。[HTCommander 产品表](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio_models.dart#L76-L121) · [SVXLink-BenshiModule 解析](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/radio/RadioSession.cpp#L294-L326)

BlueZ 设备名称和别名仅用于显示。向导、探测和服务均不请求 `GET_DID`。一台 VR-N7600 曾在 BLE 上返回名称字符串，也记录过 32 个信道、6 个区。上述信息均不用于识别。请在目标设备上通过经典蓝牙读回 `GET_DEV_INFO`，记录日志的 `model_key`、硬件及固件后，再决定是否加入[本地型号表](CONFIGURATION.md#机型识别与手动覆盖)。[第三方样机记录](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/FINDINGS.txt#L373-L378)

**收发编码可以不同。** KY-Benny-HTC 记录一台 VR-N7600 收到每包 7 帧、每帧 44 字节的 SBC，发射时 bitpool 18 只听到短促声音，改用 bitpool 40、每包 3 帧后调制正常。该次测试还报告约 300 ms 的发送前缓存可以缓解断续，且未收到 ACK 或发射回显。缓存真实语音与 `lead_ms` 插入前导静音的作用不同。不能据此要求所有固件使用相同缓存，也不能依赖 ACK 或回显判断发射成败。[实测记录](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/FINDINGS.txt#L554-L586) · [发送参数](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/audio.py#L41-L54)

**收信尾部须区分状态位和实际发射。** 同一项目报告静噪关闭后约 5 秒内，HT 状态的 `0x40` 位可能保持为 1。以下四组是该作者采集的状态体，均不含 GAIA 头和结果码。[状态样本及条件](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/FINDINGS.txt#L458-L477)

| 观测场景 | 状态体 | 验机注意事项 |
| --- | --- | --- |
| 空闲 | `80 41 00 04` | 高、低位合并得到信道 ID 20 |
| 接收 | `90 41 20 04` | 此例 `isInRx` 为真，`isSq` 为假，选择 `both` 会漏掉这次接收 |
| 实际发射 | `C0 43 00 04` | 结合发射命令时间和独立接收机核对 |
| 收信尾部 | `C0 41 00 04` | 同样含 `0x40`。保守视为忙，不能用 AOC 连接位区分两种情况 |

## 先核对 HTCommander 和电台

1. 每台单独验机，记录蓝牙 MAC、型号、固件、信道、上下行频率、亚音和静噪。测试时固定一个 FM 信道，关闭扫描和双守候，停用不需要的自动信标。双机 RX 信道如支持应设为禁发。
2. 逐台在「通信」中打开音频，确认实际有接收语音。HTCommander 记住全局偏好，立即生效的命令发给当前设备。[音频开关](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/main.dart#L2499-L2520)
3. **关闭「音频中继」**。该开关写入电台的 `autoRelayEn`，会在接收结束后重播录音。只关闭应用可能不足以取消，重新连接后应读回。不要让接收机自行重发。[界面说明](https://github.com/Ylianst/HTCommander/blob/v0.2.15/src/lib/l10n/app_zh.arb#L1424-L1428) · [写入设置](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio.dart#L2455-L2475)
4. 不启动 HTCommander 的 AllStarLink 托管或转发。切换给独立适配器前断开 HT App、HTCommander 等占用蓝牙的应用。不得假设应用的「允许发射」开关能约束另一个进程。

## 经典蓝牙协议

HTCommander 的 [Linux 入口](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/services/radio_bluetooth_linux.dart#L11-L25) 使用 Classic RFCOMM。ht2usrp 的 Rust SDP 实现（`src/sdp.rs`） 在 L2CAP 上查询服务类和协议描述符，从公共浏览组找不到目标服务时再按 UUID 查询。控制和音频的通道号可以分别手动指定，无需运行 `sdptool`。

| 连接 | 服务 | 用途 |
| --- | --- | --- |
| 控制 | 优先 SPP `0x1101`，缺失时查 [GAIA 专用 UUID](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/benshi.py#L28-L31) `00001107-d102-11e1-9b23-00025b00a5a5` | GAIA 命令、查询、状态推送 |
| 音频 | BS AOC `39144315-32fa-40db-85ed-fbfeba2d86e6` | SBC 音频、结束、ACK、回显 |

HTCommander 在找不到 BS AOC 时尝试 `0x1203`，但 Linux 自动筛选依赖缓存中的 BS AOC。通用服务号本身不能证明兼容，带有 HFP 的同一记录可能是 AT 命令通道。SvxLink 的一个后备路径会从非 SPP 通道中取第一个。ht2usrp 遇到歧义应停止自动选择，核对 SDP 后手动指定。固定多适配器时，SDP 和 RFCOMM 均需绑定正确的本地蓝牙地址。[Linux SDP](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/linux/runner/bluetooth_classic_plugin.cc#L220-L244) · [SvxLink 的通道选择](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/bluetooth/RfcommChannel.cpp#L177-L196) · [本地绑定](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/bluetooth/RfcommChannel.cpp#L256-L305)

### 控制帧

`FF 01 FLAGS LEN GROUP16 CMD16 DATA`，组号和命令均为大端，LEN 只计算 DATA。FLAGS 最低位表示尾部是否多一字节校验。当该位置 1 时，从 `FF` 到最后一个 DATA 字节逐字节异或，结果须等于尾部校验字节。例如 `FF 01 01 03 00 02 00 09 01 80 41 37` 的校验字节为 `37`。校验失败时丢弃本帧，不更新状态或退发确认。每条控制连接按错误计数 1、2、4、8 等限频告警。[CSR GAIA 封包实现](https://github.com/qiu-yongheng/FastBleTool/blob/master/gaiaLibraryforEclipse/src/main/java/com/csr/gaia/library/Gaia.java#L323-L345)

发包默认 FLAGS=0。命令最高位为应答标志。下表列出只读探测和状态订阅的关键帧，不含写频和主动起发。

| 操作 | 十六进制 |
| --- | --- |
| 读设备信息，参数 03 | `FF 01 00 01 00 02 00 04 03` |
| 订阅 HT 状态、信道、设置、VFO 变化 | `FF 01 00 04 00 02 00 06 01 05 06 0E` |
| 兼容订阅 HT 状态和 VFO 状态 | `FF 01 00 02 00 02 00 06 01 0E` |
| 读 HT 状态 | `FF 01 00 00 00 02 00 14` |

**设备信息有短应答。** KY-Benny-HTC 还记录了一次 RFCOMM `GET_DEV_INFO` 应答，负载为 `00 00 01 00 92`。去掉成功码后仅四字节，依次为一字节产品号、一字节硬件版本、两字节固件原值（此例为 146）。此时厂商和信道容量未知。该短应答的映射键是 `compact-0x00`，不预设机型。完整应答含厂商号和两字节产品号，不能套用短应答的偏移。[串口采样](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/FINDINGS.txt#L50-L60) · [两种解析方式](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/benshi.py#L315-L343)

状态查询应答 `0x8014` 先检查结果码为 0。事件命令 9 的首个数据字节为事件类型，1 表示 HT 状态。二者随后才是状态结构。首字节 `0x80` 电源、`0x40` 发射、`0x20` 静噪开、`0x10` 接收。第二字节 `0x02` 表示 AOC 已连。短状态仅两字节，扩展状态四字节才有第三字节高四位的 RSSI。缺失按未知处理。

[GAIA 封装](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/gaia_protocol.dart#L267-L322) · [四项通知](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/radio/RadioSession.cpp#L360-L366) · [两项通知](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio.dart#L3682-L3694) · [HT 状态](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio_models.dart#L142-L183) · [BenLink 短状态](https://github.com/khusmann/benlink/blob/c4b9d22112402ea193d376f412bc028d1778fdb4/src/benlink/protocol/command/status.py#L22-L56)

**长信道编号。** 两字节状态只给出当前信道的低四位。在单信道模式去掉 `READ_SETTINGS` 结果码后，信道 A 的低四位取第 0 字节高半字节，高四位取第 9 字节高半字节。比如 `0x40` 和 `0x10` 合并得到 ID 20。只按短状态会误读为 ID 4。核对 `GET_DEV_INFO` 的信道容量，超出常规存储范围的 ID 可能是键盘 VFO，即使 `READ_RF_CH` 成功也不能认作固定存储信道。[设置位定义](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio_models.dart#L271-L285) · [隐藏 VFO 槽](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/lib/radio/radio_models.dart#L1125-L1148)

**信道验证时效。** 只有明确读到容量为 1–16 时才可仅凭低四位确认编号。容量未知或大于 16 时，必须从扩展状态或扩展设置取得高位。短报文仍检查低四位是否一致，不会把已知高位重置为零，也不能单独续期。连接音频后重新核对设定、信道数据和状态。周期检查要求完整编号、设置以及存储内容各自在最近 12 秒内得到验证。若编号不明确，探测跳过存储读取，向导和常驻服务拒绝继续。

**频差和反频。** `READ_RF_CH` 去掉结果码，以信道 ID 为偏移 0。BenLink 将偏移 14 的低四位标为填充，KY-Benny-HTC 将 `0x08` 解释为使用频差、`0x02` 解释为反频。任一标志置位时按保守策略禁止发射，避免将频差编码当作绝对发射频率。先在电台上切换到明确写出收发频率的存储信道并重新核验。[BenLink 位定义](https://github.com/khusmann/benlink/blob/c4b9d22112402ea193d376f412bc028d1778fdb4/src/benlink/protocol/command/rf_ch.py#L44-L65) · [KY-Benny-HTC 解码](https://github.com/bertonumber1/KY-Benny-HTC/blob/ab4354e3f087468f281068a327e671c50ebe70ec/benshi.py#L383-L430)

### 语音与 PTT

- 每包以 `7E` 定界，内容为一字节命令加负载。`7D` 和 `7E` 转义为 `7D` 加原字节异或 `20`。RFCOMM 是字节流，必须支持分包、粘包以及跨读取的转义。
- 从电台收到 `00` 或 `03` 是 RX 音频，`01` 结束，`02` ACK，`09` 为 TX 回显。双机只接收 RX 地址的有效语音。
- 发射以 `00` 携带 SBC 数据起发。32 kHz、单声道、16 blocks、8 subbands、loudness，每帧 128 个采样、4 ms。20 ms USRP 音频重采样到 640 个采样，正好 5 帧。接收按实际 SBC 头解析，取实际帧数，允许与发射方向的 bitpool 不同。
- 完整结束帧为 `7E 01 00 01 00 00 00 00 00 00 7E`。HTCommander 与 SvxLink 版本一致，BenLink 示例用另一种填充。结束后读取实际 TX 状态，不能把写 socket 成功当作已松键。异常时禁止盲发切换式 PTT 命令。断链时软件无法保证送达结束帧，应同时配置电台硬件 TOT。

单机的发射参数从 `[rx]` 读取，双机从 `[tx]` 读取。VR-N7500 和未识别且未指定的机型默认使用 bitpool 18、发送前缓存 0 ms。选择 `model = "vr-n7600"` 时默认 40 和 300 ms。可用 `tx_bitpool` 和 `tx_prebuffer_ms` 分别覆盖，后者范围 0–300 ms，单位步长 20 ms。若 RX 为 N7600、TX 为 N7500，仅在 RX 端注明 N7600 不会改变 TX 编码。

| TX bitpool | SBC 帧头前三字节 | 单帧长度 | 20 ms 的 AOC 分包（未转义的 SBC 负载） |
| --- | --- | --- | --- |
| 18 | `9C 71 12` | 44 字节 | 5 帧共 220 字节 |
| 40 | `9C 71 28` | 88 字节 | 3 帧 264 字节，另 2 帧 176 字节 |

HTCommander 该版本的编码器使用 44 字节帧、每包最多 6 帧，SvxLink 的默认 bitpool 也是 18。上表的 40 来自前述 N7600 实测线索。[HTCommander 封包](https://github.com/Ylianst/HTCommander/blob/916e6718017a8db81f0e77d4b7079bdae508b607/src/native/radio_audio_codec.cpp#L464-L493) · [SvxLink 编码](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/radio/SbcCodec.cpp#L14-L23) · [HTCommander 结束帧](https://github.com/Ylianst/HTCommander/blob/v0.2.15/src/lib/radio/audio_engine.dart#L142-L154) · [SvxLink 结束帧](https://github.com/SarahRoseLives/SVXLink-BenshiModule/blob/7d552b2b5400eee20b4f143f769a8fd062983bc3/src/radio/AudioFraming.cpp#L64-L67)

### 发射与退发状态机

接收、控制和发送共享单调时钟。发射决策在 `src/bridge/tx.rs` 中完成，音频写入由桥接循环执行。只有成功写出结束帧后，才记录此次发送时间和已用重试次数。

首个语音字节成功写入前始终保留单工接收互锁。蓝牙写入会在等待可写后及每次短写后重新检查 RX 与 TX 的状态有效期、适用的下行看门狗和最大发射时限，语音写入总限时为 250 ms。若写入一部分后中止，清理时仍需退发。下行超时后从取消时刻重新计算空闲期，避免把等待写入期间积压的语音当成下一段。

| 状态 | 允许的处理 |
| --- | --- |
| `Idle` | 核对启用开关、忙信道、状态时效和新通话边界 |
| `Prebuffering` | 尚未向音频连接写入语音。首帧前重新检查互锁，短通话可提前送出已缓存部分。取消时丢弃，避免对未起发的电台发送结束命令 |
| `Sending` | 每 20 ms 发送一帧，监视断流、队列上限、状态过期、限时和电台提前退发 |
| `Draining` | 及时松键后送完已验收语音和尾静音，后续语音不能撤销排尾 |
| `Stopping` | 停止取用语音，等待结束帧写入完成。写入被中断时仍有清理责任 |
| `AwaitingOff` | 等待主动查询确认。仍报告 TX 时按最近一次发送时间计算重试条件 |
| `Locked` | 耗尽重试后仍报告 TX，锁止本次会话并告警。停止软件桥接并核实电台实际发射状态 |

控制与音频是独立数据流。状态通知使用接收时间，主动查询使用请求发起时间。查询期间出现通知时保留较新的事件，双方对 TX 的判断不一致时保持忙。单工的 RX 或 SQ 忙判断出现冲突时禁止起发，等待下一次一致的查询，接收侧不会因此合成 COS。预缓存期间的短暂接收忙和发射期间的 TX 关闭均会跨 20 ms 节拍保留。发射事件撤销此前的空闲确认，随后到达的空闲通知不会撤销补发依据。只有严格晚于最近一次 `AudioEnd` 发起的成功查询且未被后来的 TX 状态推翻，才可解除等待。结束后请求约 80 ms 后刷新，若已有控制请求则先等它完成。观测到距上次结束帧至少 500 ms 的仍在发射状态才补发，最多两次。等待确认期间若会话退出，清理路径仅在还有次数时尝试一次限时写入，保留未确认告警。

## ASL3 接口和验收

ASL3 启用 `chan_usrp.so`，同机配置示例为 `rxchannel = USRP/127.0.0.1:34001:32001`。适配器监听 UDP 34001，向 ASL 32001 送帧。ASL 通道绑定通配地址，应限制对外访问。音频帧为 32 字节头加 320 字节单声道 8 kHz 16 位线性 PCM。ASL 发给适配器的语音包携带 keyup=1，松键通常为仅包头的结束包。

### USRP 序号与 ASL 重启

ASL3 的 `chan_usrp` 对语音和松键包共用一个递增的 32 位序号。松键包在通话结束时发出，通道重建后的首包可以直接携带语音。[包头格式](https://github.com/AllStarLink/app_rpt/blob/3.10.9/channels/chan_usrp.c#L85-L94) · [松键发送](https://github.com/AllStarLink/app_rpt/blob/3.10.9/channels/chan_usrp.c#L376-L382) · [语音发送](https://github.com/AllStarLink/app_rpt/blob/3.10.9/channels/chan_usrp.c#L610-L621)

同一服务进程在蓝牙重连后沿用最近已确认的序号、接收时间和重启前的最高序号。重启服务会清除这份内存记录。连接关闭时丢弃待确认的 PCM、编解码器和发射队列。新连接从绑定 UDP 端口时重新计时，必须先收到可信松键或观察到完整的 `watchdog_ms` 空闲间隔。只接受指定本机 ASL 端口的数据。

| 收包情况 | 处理方式 |
| --- | --- |
| 正常连续、32 位自然回绕 | 用无符号差判断前进方向，`0xffffffff → 0` 按连续包处理。重复、正好相差半圈的包不作为正常进度 |
| 小范围乱序 | 每个 20 ms 调度周期最多从 UDP 取 64 包。同一批内最多向前交换两个位置，优先恢复松键和下一段语音的顺序。发射中发现跳号，可跨节拍暂存一帧。若补到的是松键，丢弃后段语音并保持该段拒发 |
| ASL 归零 | 非正常回绕的 0 号是重启线索。等待上一段退发并满足空闲间隔后，通常由两个不同节拍的相邻语音包确认。遇到缺帧会舍弃孤帧并重新计数 |
| 0 号丢失 | 序号倒退超过 32 且新序号符合从最近可信包起经过的时长时，可由三个连续语音节拍确认。自然回绕附近的小跨度仍按前进处理。近期的小幅倒退按迟到包过滤 |
| 重连或归零后前跳 | 重连后或尚未赶上旧序号时，跳号语音需要进一步确认，较大跨度需要三个节拍。按批次开始前的序号与时间核对可用的 20 ms 节拍，预留两个包的调度余量。蓝牙离线期间原 ASL 可能继续前进，可对连续前跳语音重新确认。空闲期不凭单个跳号松键切换回旧序号 |
| 拒发和退发 | 单机忙、上一段仍在排尾、等待 OFF 或重连保护期收到的语音不会在同一段中途补发。拒发计时独立于 TX 看门狗，候选音频过期、重复归零或跳号时保留拒发信息。发射中收到连续三个节拍的可信重启迹象时请求保护停发 |

确认窗口为 100 ms，相邻候选之间须小于此间隔。一个节拍即使接收多个相邻语音包也只计一次。确认前最多暂存一帧 PCM，不起发、不续看门狗。正常归零并以 20 ms 稳定送帧时，额外等待约 20 ms。缺失归零首包时通常要等约 40 ms，确认后只保留最后两帧，可能损失开头一帧。过短或始终不连续的语音可能被丢弃。VR-N7600 仍沿用机型预缓存和忙信道检查。

`USRP sequence restart confirmed` 标明序号切换。每分钟的 `USRP downlink` 包含 `usrp_last_seq`、`usrp_duplicates`、`usrp_out_of_order`、`usrp_missing`、`usrp_restart_candidates`、`usrp_restart_confirmed`、`usrp_rejected_voice`、`usrp_rejected_unkey` 和 `tx_inhibited`。缺包数按提交序号时的空洞估算，单纯等待确认和电台互锁拒发不计作序号拒包。

**能力边界**　USRP 包头没有 ASL 进程标识。若旧数据完整复现了新会话的序号和到达节奏，单靠包头无法可靠区分二者。此机制用于抑制迟到、重复及乱序造成的误发射。实际射频状态仍需用独立接收设备核对，并保留电台硬件 TOT。

### ASL 收音与模式

**反向 COS 由是否收到连续语音帧决定。** 有效载波内即便无人讲话也应按节拍送帧，静噪关闭后停送。带有 320 字节静音数据的 keyup=0 包仍可能触发 ASL 接收。单独的 BUSY 不应直接变为 COS。[ASL3 驱动接收](https://github.com/AllStarLink/app_rpt/blob/3.10.9/channels/chan_usrp.c#L504-L521) · [按键与超时](https://github.com/AllStarLink/app_rpt/blob/3.10.9/channels/chan_usrp.c#L578-L665)

| 模式 | ASL | 角色和验收 |
| --- | --- | --- |
| 单机 | `duplex=1` | 一台收发互斥，接收时不抢发，发射回显不能变成 RX |
| 双机 | `duplex=2` | 两个固定且不同的远端 MAC，RX 只收，TX 只发。ASL 负责本地中继，适配器无直通。RX 有效时 TX 仍可起发 |

[ASL 模式](https://allstarlink.github.io/config/rpt_conf/#duplex) · [app_rpt 本地中继](https://github.com/AllStarLink/app_rpt/blob/master/apps/app_rpt.c#L4675-L4691)

先禁发检查。记录每台电台在无信号、无亚音、错亚音、正确亚音静载波和讲话时的 isSq、isInRx、RSSI、AOC 音频起止和 ASL 的 `usrp show`。确认哪一位或哪种组合代表有效 COS。其他机型的[接收实测](https://github.com/TechIdiots-LLC/airscribe/blob/main/docs/bluetooth.md#L134-L149)与[发射实测](https://github.com/chengmania/UVProTermBT/blob/master/docs/GAIA_AUDIO_SSTV.md#L87-L99)只能作为对照。

随后在受控射频环境验证起发延迟、首尾音、DTMF、ASL 的 CW 和播报、并发收发期间 RX 连续性、松键以及断链保护。双机要区分蓝牙掉帧和射频失敏。上线前确认失联不会持续发射，重连后不会重放旧音频。

### 软件包验收

CI 和发布工作流在两个架构上执行[软件包生命周期测试](https://github.com/tallcode/ht2usrp/blob/main/tests/deb-lifecycle.sh)。脚本会安装、升级、移除并清除软件包，**仅在全新的 Debian 12 临时容器中运行**。验收项目如下。

1. 首次安装检查程序版本、服务单元和开机自启状态。服务默认禁用，安装脚本不应启动它。逐个检查四份样例的 `TX enabled=false`。
2. 对默认注释模板、缺失的默认配置文件、空文件和自定义注释分别启动程序。应提示 `sudo ht2usrp setup`，正常退出。`--check`、`--probe` 和 `bluetooth status` 应返回 78。无效 TOML 在桥接模式下也应返回 78。
3. 分别在开启和关闭开机自启的状态下升级，确认开机设置不变，`/etc/ht2usrp/config.toml` 内容逐字节相同。
4. 普通卸载保留配置，彻底清除时删除包管理的配置和向导锁文件，保留用户的配置备份。

容器不运行完整的 systemd 和电台链路。真实节点还应确认升级期间现有通联未中断，在维护窗口重启后能恢复收音。参阅[安装和升级指南](README.md#在-asl3-主机安装)。

### 实机回归记录

每次记录电台角色、实际 MAC、适配器地址、机型、固件、信道 ID、SBC 帧头、故障时间和恢复时间。先禁发完成前两项。涉及发射的测试须在许可的受控环境使用低功率、合适的假负载和独立接收设备，预先设置硬件 TOT，保留人工停发手段。

| 场景 | 通过条件 |
| --- | --- |
| VR-N7600 单机，分别选用 ID 4 和 20（若已编程） | 从 `--probe` 读到两个不同的存储信道，频率与机身一致。短状态到达时 ID 20 不跳回 4 |
| 两台蓝牙同名、不同 MAC，关机再开机 | 日志可按角色和 MAC 追踪连接及重连。每台控制与音频位于同一本地适配器，角色不互换 |
| 单机收信尾部出现 `0x40`，ASL 立即要求发射 | 记录该位保持时间。忙期间不抢发，不能在忙状态解除后补发本次请求的尾段 |
| VR-N7600 短语音、长语音及 DTMF | 在独立接收设备确认有调制、首尾字完整、无持续断续，松键后载波消失。日志中的写成功或状态变化不能代替射频核验 |
| N7500 → N7600、N7600 → N7500、两台 N7600 | 各按实际 TX 机型核对编码。并发收发时只有 RX 音频进入 ASL，TX 本机接收和回显都不触发上行 COS |
| 双工发射期间，分别中断 RX 控制、RX 音频、TX 控制、TX 音频，再恢复 | 每次中断都能定位故障端。ASL 不遗留 COS。发射链路可写时尝试停发，链路已断时核验硬件 TOT。连接恢复后必须重新核验两台设备，不重放旧队列或接续旧 PTT |
| 正常松键后快速重新按键，单工期间出现忙信道 | 先结束旧段。排尾或等待退发确认时收到的新段不能合并或补发 |
| 双机第一次 `AudioEnd` 后、确认前中断 RX 或请求停服 | 核对 TX 端是否已确认，未确认且仍有重试次数时应看到有界清理和明确告警 |
| 主机先启动，电台延迟 5 分钟上线，两块 USB 适配器重新枚举 | 自动恢复并绑定原 MAC，设备角色不变，不恢复旧语音 |
| 蓝牙抖动、连续重连、ASL 暂停送帧、服务收到 SIGTERM | 检查超时停发，排查重复控制连接、重连后输出加倍和长时间运行中队列延迟增长 |
| ASL 与蓝牙同时重启，归零首包丢失或 1 先于 0 到达 | 检查重连保护期不补发，后一段连续语音能恢复。记录序号、重启确认和 TX 状态 |
| 同批有跳号松键和下段语音，或下一段语音早于松键 | 核验先排尾、再退发，拒绝已开始的后段，不能把两段合并 |
