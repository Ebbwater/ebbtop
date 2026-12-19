# EbbTop — Microsoft Store listing pack

Everything Partner Center asks for, ready to paste. The identity values were
issued when the app name was reserved, and are the same ones in
`deploy/windows/msix/AppxManifest.xml`:

| Field | Value |
|---|---|
| Package/Identity Name | `Ebbwater.EbbTop` |
| Package Family Name | `Ebbwater.EbbTop_46f4w9xy8kqdr` |
| Publisher | `CN=32700780-5AAE-4D15-A591-B49543B86C16` |
| Publisher display name | `Ebbwater` |
| Store ID | `9PJJXH1SBQ23` |
| Package | `EbbTop-<version>-x64.msix` (x64, packaged Win32 desktop app) |

These are public distribution identities, not secrets.

Status: the Store catalog reported `EbbTop-0.5.2` on 2026-12-12
(`Ebbwater.EbbTop_0.5.2.0_x64__46f4w9xy8kqdr`).
The **0.5.2** submission this pack prepared is the version now served.
The **0.5.3** What's-new blocks below are prepared for the next submission
(not yet published).
Read the live listing and recheck
the served version before reusing a block:

```sh
curl -s 'https://displaycatalog.mp.microsoft.com/v7.0/products/9PJJXH1SBQ23?market=US&languages=en-us&fieldsTemplate=Details' \
  | python3 -c 'import json,sys; p=json.load(sys.stdin)["Product"]; print(p["DisplaySkuAvailabilities"][0]["Sku"]["Properties"]["Packages"][0]["PackageFullName"])'
```

Publication record and readback commands: [SIGNING.md](SIGNING.md).

## Languages

`deploy/windows/msix/AppxManifest.xml` declares three resource languages,
matching the three UI languages the desktop client ships:

| Manifest tag (BCP-47) | UI language | Stored in-app setting (`language`) |
|---|---|---|
| `en-US` | English (default and fallback) | `en` |
| `zh-CN` | Simplified Chinese (Mainland) | `zh-Hans-CN` |
| `zh-TW` | Traditional Chinese (Taiwan) | `zh-Hant-TW` |

The UI language is chosen inside the app (Settings -> Display), not from the OS
locale: the translations are compiled into `ebbtop.exe` and the package carries
no PRI resource, so the declared languages describe the client's capability to
the Store rather than switching the app by system language.

The listing text below is provided for all three storefront languages:
`en-US`, `zh-CN` and `zh-TW`. Terminology follows the app's own strings in
`crates/ebbtop-gui/src/l10n.rs`, for example `进程` / `處理程序` for process,
`工作负载` / `工作負載` for workload and `实时` / `即時` for LIVE, so each
storefront reads the way the installed app does. Each language has its own
short description, full description, What's new text and screenshot captions.

## Product name

`EbbTop`

## Short description (max 270 characters)

```
Monitor your own Linux and Apple Silicon Mac hosts from Windows: CPU, memory, network, disk and a sortable, filterable process table. One small agent per host, a WebSocket over your tailnet, VPN or LAN, and a token you hold. No cloud, no telemetry.
```

## Description

Written in the README's "Start Here" voice: what it does, then what you need.

```
EbbTop is a native, btop-style monitor for the machines you already run: Linux x86-64 hosts and Apple Silicon Macs (macOS 13+).

Point it at your own hosts and watch them live: CPU with per-core meters, memory and swap, network and disk capacity, plus a sortable, filterable process table with a per-process detail inspector (command line, working directory, children, threads, CPU and memory history). On Linux hosts you also get per-core temperature, per-disk throughput, GPU load and VRAM, and processes grouped by workload, so a systemd service or a container shows up as one row with its own totals. On Apple Silicon Macs, values macOS does not expose, including temperature, GPU metrics, per-disk throughput and cgroups, are shown as unavailable rather than guessed.

It is built for a handful of machines you own, not a fleet in someone's cloud.

HOW IT WORKS

A small agent runs on each host you add, Linux or macOS. It answers one WebSocket with metrics, the process table and on-demand process detail. The desktop app connects to as many hosts as you like, keeps one token per host in the Windows credential store, and reconnects on its own.

Pairing takes a minute. Run `ebbtop-agent --pair` on the host, type the six-digit code it prints into EbbTop, and the app stores the read-only token it issues. Static addresses and tokens work too, for hosts on a tailnet or another subnet.

WHAT IT DOES NOT DO

- No cloud account, no sign-in, no telemetry. The app talks only to the hosts you configure.
- Read-only monitoring. On Linux hosts the one action it can take is an explicit, confirmed SIGTERM/SIGINT to a process owned by your own user, chosen by you in the table; the macOS agent reports terminate as unsupported. There are no container or service controls.
- No SSH, no agent on the Windows side, no background service on your PC.

WHAT YOU NEED

- Windows 10 version 1809 (build 17763) or newer, or Windows 11, x64.
- The EbbTop agent on each Linux host you want to monitor (x86-64, glibc 2.31 or newer, systemd user session), or on each Apple Silicon Mac (macOS 13 or newer, per-user LaunchAgent). One published one-line script installs either package; it chooses from `uname` before downloading. No root or administrator rights are needed for the per-user service. The agent writes a token only you can read.
- A private path between the PC and the hosts: the same LAN, a VPN, or a tailnet. EbbTop is not a public relay and needs no port forwarding. The macOS agent requires a token and refuses a public bind address.

Free and open source (MIT). The GitHub Releases page stays available for the Windows ZIP (the same app, without the Store's automatic updates), the Linux agent, the macOS agent and the macOS desktop build.
```

## Localized listing copy: zh-CN (Simplified, Mainland China)

Paste into the Partner Center listing for `zh-CN`. Terminology follows the
app's own strings (`进程` for process, `工作负载` for workload,
`实时` for LIVE), so the storefront matches what the user sees after install.
The short description is 137 characters, inside the 270 limit.

### zh-CN short description

```
在 Windows 上监控自己的 Linux 或 Apple Silicon Mac（macOS 13+）主机：CPU、内存、网络、磁盘，以及可排序、可筛选的进程表和进程详情。每台主机一个小型代理，通过局域网、VPN 或 tailnet 通信，令牌由你保管。无云端、无遥测。
```

### zh-CN description

```
EbbTop 是一款原生的类 btop 监控工具，用于监控你自己运行的 Linux 主机和 Apple Silicon Mac（macOS 13 或更新版本）。

连接你自己的主机并实时查看：CPU 每核占用、内存与交换分区、网络与磁盘容量，以及一个可排序、可筛选的进程表，附带进程详情面板（命令行、工作目录、子进程、线程、CPU 与内存历史曲线）。在 Linux 主机上还可以查看每核温度、每磁盘吞吐、GPU 占用与显存，以及按工作负载归组的进程；一个 systemd 服务或一个容器会显示为一行，并带有自己的合计值。macOS 不提供的数值（温度、GPU 指标、每磁盘吞吐和 cgroups）会显示为不可用，而不会猜测。

它为少数几台你自己拥有的机器而做，而不是为云上的机器集群而做。

工作原理

每台 Linux 或 macOS 主机上运行一个很小的代理，通过一个 WebSocket 返回指标、进程表以及按需请求的进程详情。桌面应用可以连接任意多台主机，每台主机一个令牌，保存在 Windows 凭据管理器中，断线后会自动重连。

配对只需一分钟。在主机上运行 ebbtop-agent --pair，把它打印的六位数字输入 EbbTop，应用会保存它签发的只读令牌。也可以直接填写地址和令牌，适用于 tailnet 或其他网段上的主机。macOS 代理要求非空令牌，并拒绝公网绑定地址。

它不做什么

- 没有云端账号，没有登录，没有遥测。应用只连接你配置的主机。
- 只读监控。在 Linux 主机上，唯一能执行的操作，是你在进程表中选中的、属于你自己用户的进程，经过确认后发送 SIGTERM 或 SIGINT；macOS 代理不支持终止进程。没有任何容器或服务控制功能。
- 没有 SSH，Windows 端不安装代理，你的电脑上也没有后台服务。

你需要准备

- Windows 10 版本 1809（内部版本 17763）或更新版本，或 Windows 11，x64。
- 每台要监控的 Linux 主机（x86-64、glibc 2.31 或更新版本、systemd 用户会话），或每台 Apple Silicon Mac（macOS 13 或更新版本，按用户的 LaunchAgent）。同一个一行安装脚本会根据系统选择对应安装包，无需 root 或管理员权限；代理写出的令牌只有你能读取。
- 电脑与主机之间的私有网络通路：同一局域网、VPN 或 tailnet。EbbTop 不是公共中继，也不需要端口转发。macOS 代理要求令牌，并拒绝公网绑定地址。

免费且开源（MIT 许可证）。GitHub Releases 页面继续提供 Windows ZIP（同一个应用，但没有 Store 的自动更新）、Linux 代理、macOS 代理和 macOS 桌面版本。

EbbTop 由汐度（Ebbwater）开发。
```

### zh-CN What's new

适用于 **0.5.3** 提交。Partner Center 的“最新变化”字段上限为 1500 个字符，下面这段为 366 个字符。

```
自 0.5.2 以来的新功能：每块 GPU 单独列出，查找代理可以到达 tailnet 主机，配对拒绝会确切说明下一步。

- 所有 GPU 独立成图。多 GPU 主机现在会为每块显卡（G0、G1……）分别显示负载、显存和历史；相同型号不再合并成同一条曲线。
- 跨网段查找代理。除广播外，扫描还可以探测手输的地址或小网段，以及在线的 Tailscale 对等节点，因此无需先输入 ws:// 地址也能找到 tailnet 或跨子网的代理。
- 配对拒绝更确切。五次猜错现在只锁定该地址（代码对你的其他设备仍有效）；限流的“slow down”也已与锁定区分，提示重试同一代码而非重新生成。
- 显存悬停说明。鼠标悬停在显存条上会解释其已用数值包含驱动保留池（与 btop 一致），因此空闲时可能高于 nvidia-smi 的显示。
```

### zh-CN Previous releases

0.5.2

```
自 0.5.0 以来的新功能：与最新版本落后的主机会被标明确切版本，更新检查不再依赖 GitHub API。

- 落后的主机会标明确切版本。每台主机都会与最新版本比较，提示会写明该版本号并给出可复制的升级命令。在 GitHub 版本中，Linux 主机选择加入后也可以直接从应用接收升级。
- 更新检查。应用改通过 GitHub 网页重定向查找最新版本，不再走 API，因此 API 速率限制不会再阻断检查。
```

0.5.0

```
自 0.4.4 以来的新功能：屏幕阅读器可以读取仪表盘数值，深色主题的文字更清晰。

- 仪表盘数值。屏幕阅读器可以读取资源仪表的数值和进程表中的 CPU 使用率。
- 深色主题对比度。状态栏和交替底色表格行中的次要文字更易阅读。
- 旧版连接设置。应用迁移最初的默认连接时会保留已保存的凭据。
- 键盘操作。方向键和 Page 键可以移动面板分隔条，将焦点移到面板标题上时，其被截断的数值会滚动到可见位置（150%-200% 缩放）。
- 焦点与播报。行、标题和分隔条有可见的焦点框，连接状态和终止结果的变化会向屏幕阅读器播报。
- 点击目标。按钮、下拉框、文本框、表头和表格行现在至少有 24 像素高。
- 进程 IO 速率。Linux 代理会在宽窗口的列中报告每个进程的磁盘读取和写入速率；无法读取的计数器显示为不可用，绝不显示为零。
```

0.4.4

```
自 0.4.1 以来的新功能：对话框自动获得键盘焦点、可依赖的连接设置，以及更清楚的工作负载数字。

- 对话框打开时会获得键盘焦点。终止确认框会聚焦第一个按钮（此前它在进程表之后，需要按 84 次 Tab 才能到达）；设置会聚焦当前选项卡，因此按 Tab 会进入设置本身，而不是在背后的面板间移动。
- 保存只接受经过测试的值。测试通过后修改名称、地址或令牌，保存会保持锁定，直到你测试新的值。在你离开之后才完成的测试会被丢弃。
- 已保存的令牌在升级后仍然保留。启动时会读回令牌，在“连接”选项卡上直接保存不会再危及它。
- 每个需要输入凭据的地方都会在旁边说明传输方式。本构建的监控使用未加密的明文 ws://，因此应用会说明代理应放在 VPN 或 tailnet 上，并提示共享网络会暴露什么。
- 工作负载的合计说明了它合计的内容。汇总已标注为进程内存之和，不会被误认为容器自身的内存。
- 点击工作负载名称会打开按该工作负载筛选的进程表，而不是隐藏这些行。
```

```
首个 Store 版本（0.3.2）。

- 每台添加的主机都有实时面板：CPU、内存、网络、磁盘和进程表；Linux 主机还提供 GPU 与工作负载汇总。
- 支持 Apple Silicon Mac（macOS 13+）主机，安装使用同一个一行脚本。
- 可排序、可筛选的进程表，附带进程详情面板。
- 六位数字配对码；只读令牌保存在 Windows 凭据管理器中。
- 界面支持英文、简体中文和繁体中文。
- Store 版本通过 Microsoft Store 更新。
```

## Localized listing copy: zh-TW (Traditional, Taiwan)

Paste into the Partner Center listing for `zh-TW`. Taiwan terminology is used
(`處理程序` not `進程`, `記憶體` not `内存`, `網路` not `网络`), matching the
app's `zh-Hant-TW` strings.

### zh-TW short description

```
在 Windows 上監控自己的 Linux 或 Apple Silicon Mac（macOS 13+）主機：CPU、記憶體、網路、磁碟，以及可排序、可篩選的處理程序表與詳細資料。每台主機一個小型代理程式，透過區域網路、VPN 或 tailnet 通訊，權杖由你保管。無雲端、無遙測。
```

### zh-TW description

```
EbbTop 是一款原生的類 btop 監控工具，用來監控你自己執行的 Linux 主機和 Apple Silicon Mac（macOS 13 或更新版本）。

連線到你自己的主機並即時檢視：CPU 每核心使用率、記憶體與置換空間、網路與磁碟容量，以及一個可排序、可篩選的處理程序表，附處理程序詳細資料面板（命令列、工作目錄、子處理程序、執行緒、CPU 與記憶體歷史曲線）。在 Linux 主機上還可檢視每核心溫度、每磁碟吞吐量、GPU 使用率與視訊記憶體，以及依工作負載分組的處理程序；一個 systemd 服務或一個容器會顯示為一列，並帶有自己的合計值。macOS 不提供的數值（溫度、GPU 指標、每磁碟吞吐量和 cgroups）會顯示為無法使用，而不會猜測。

它是為少數幾台你自己擁有的機器而做，而不是為雲端上的機器叢集。

運作方式

每台 Linux 或 macOS 主機上執行一個很小的代理程式，透過一個 WebSocket 回傳指標、處理程序表以及隨選的處理程序詳細資料。桌面應用程式可以連線任意多台主機，每台主機一個權杖，儲存在 Windows 認證管理員中，連線中斷後會自動重新連線。

配對只需一分鐘。在主機上執行 ebbtop-agent --pair，將它顯示的六位數字輸入 EbbTop，應用程式會儲存它簽發的唯讀權杖。也可以直接填入位址和權杖，適用於 tailnet 或其他網段上的主機。macOS 代理程式要求非空權杖，並拒絕公用位址綁定。

它不做什麼

- 沒有雲端帳號，沒有登入，沒有遙測。應用程式只連線你設定的主機。
- 唯讀監控。在 Linux 主機上，唯一能執行的動作，是你在處理程序表中選取、屬於你自己使用者的處理程序，經確認後送出 SIGTERM 或 SIGINT；macOS 代理程式不支援終止處理程序。沒有任何容器或服務控制功能。
- 沒有 SSH，Windows 端不安裝代理程式，你的電腦上也沒有背景服務。

你需要準備

- Windows 10 版本 1809（組建 17763）或更新版本，或 Windows 11，x64。
- 每台要監控的 Linux 主機（x86-64、glibc 2.31 或更新版本、systemd 使用者工作階段），或每台 Apple Silicon Mac（macOS 13 或更新版本，每位使用者的 LaunchAgent）。同一個一行安裝指令會依系統選擇對應套件，不需要 root 或系統管理員權限；代理程式寫出的權杖只有你能讀取。
- 電腦與主機之間的私有網路通路：同一個區域網路、VPN 或 tailnet。EbbTop 不是公共中繼，也不需要連接埠轉送。macOS 代理程式要求權杖，並拒絕公用綁定位址。

免費且開源（MIT 授權）。GitHub Releases 頁面繼續提供 Windows ZIP（同一個應用程式，但沒有 Store 的自動更新）、Linux 代理程式、macOS 代理程式和 macOS 桌面版本。

EbbTop 由汐度（Ebbwater）開發。
```

### zh-TW What's new

適用於 **0.5.3** 提交。Partner Center 的「最新變化」欄位上限為 1500 個字元，下面這段為 384 個字元。

```
自 0.5.2 以來的新功能：每塊 GPU 獨立列出，尋找代理程式可以到達 tailnet 主機，配對拒絕會確切說明下一步。

- 所有 GPU 獨立成圖。多 GPU 主機現在會為每塊顯示卡（G0、G1……）分別顯示負載、視訊記憶體和歷史；相同型號不再合併成同一條曲線。
- 跨網段尋找代理程式。除廣播外，掃描還可以探測手輸的位址或小網段，以及線上的 Tailscale 對等節點，因此無需先輸入 ws:// 位址也能找到 tailnet 或跨子網的代理程式。
- 配對拒絕更確切。五次猜錯現在只鎖定該位址（配對碼對你的其他裝置仍有效）；限流的「slow down」也已與鎖定區分，提示重試同一配對碼而非重新產生。
- 視訊記憶體懸停說明。滑鼠停留在視訊記憶體條上會解釋其已用數值包含驅動保留池（與 btop 一致），因此閒置時可能高於 nvidia-smi 的顯示。
```

### zh-TW Previous releases

0.5.2

```
自 0.5.0 以來的新功能：與最新版本落後的主機會標明確切版本，更新檢查不再依賴 GitHub API。

- 落後的主機會標明確切版本。每台主機都會與最新版本比較，通知會寫明該版本號並提供可複製的升級命令。在 GitHub 版本中，Linux 主機選擇加入後也可以直接從應用程式接收升級。
- 更新檢查。應用程式改用 GitHub 網頁重新導向查找最新版本，不再走 API，因此 API 速率限制不會再阻斷檢查。
```

0.5.0

```
自 0.4.4 以來的新功能：螢幕閱讀器可以讀取儀表板數值，深色佈景主題的文字更清楚。

- 儀表板數值。螢幕閱讀器可以讀取資源儀表的數值和處理程序表中的 CPU 使用率。
- 深色佈景主題對比。狀態列和交替底色表格列中的次要文字更容易閱讀。
- 舊版連線設定。應用程式移轉最初的預設連線時會保留已儲存的認證。
- 鍵盤操作。方向鍵和 Page 鍵可以移動面板分隔條，將焦點移到面板標題時，其被截斷的數值會捲動到可見位置（150%-200% 縮放）。
- 焦點與播報。列、標題和分隔條有可見的焦點框，連線狀態和終止結果的變化會向螢幕閱讀器播報。
- 點擊目標。按鈕、下拉式選單、文字方塊、表頭和表格列現在至少有 24 像素高。
- 處理程序 IO 速率。Linux 代理程式會在寬視窗的欄位中回報每個處理程序的磁碟讀取和寫入速率；無法讀取的計數器顯示為無法使用，絕不顯示為零。
```

0.4.4

```
自 0.4.1 以來的新功能：對話方塊自動取得鍵盤焦點、可依賴的連線設定，以及更清楚的工作負載數字。

- 對話方塊開啟時會取得鍵盤焦點。終止確認方塊會聚焦第一個按鈕（先前它在處理程序表之後，需要按 84 次 Tab 才能到達）；設定會聚焦目前的索引標籤，因此按 Tab 會進入設定本身，而不是在背後的窗格間移動。
- 儲存只接受經過測試的值。測試通過後修改名稱、位址或權杖，儲存會保持鎖定，直到你測試新的值。在你離開之後才完成的測試會被捨棄。
- 已儲存的權杖在升級後仍然保留。啟動時會讀回權杖，在「連線」索引標籤上直接儲存不會再危及它。
- 每個需要輸入認證的地方都會在旁邊說明傳輸方式。本組建的監控使用未加密的明文 ws://，因此應用程式會說明代理程式應放在 VPN 或 tailnet 上，並提示共用網路會暴露什麼。
- 工作負載的合計說明了它合計的內容。彙總已標註為處理程序記憶體之和，不會被誤認為容器本身的記憶體。
- 點選工作負載名稱會開啟依該工作負載篩選的處理程序表，而不是隱藏這些列。
```

```
首個 Store 版本（0.3.2）。

- 為每台新增的主機提供即時面板：CPU、記憶體、網路、磁碟和處理程序表；Linux 主機另提供 GPU 與工作負載彙總。
- 支援 Apple Silicon Mac（macOS 13+）主機，安裝使用同一個一行指令。
- 可排序、可篩選的處理程序表，附處理程序詳細資料面板。
- 六位數字配對碼；唯讀權杖儲存在 Windows 認證管理員中。
- 介面支援英文、簡體中文和繁體中文。
- Store 版本透過 Microsoft Store 更新。
```

### What's new for 0.5.3: where it comes from

The Store catalog serves 0.5.2. These app changes are in the 0.5.3
release after the `v0.5.2` tag (the closing-the-known-gaps release).
Agent, installer and release-tooling changes in 0.5.3 (NVML
auto-discovery, signed release manifests) are not in this block: a
Store user gets only the app, and the block lists app changes only.

| Bullet | Evidence |
|---|---|
| All GPUs, separately graphed | `gpu_panel_shows_two_identical_gpus_by_index` in `crates/ebbtop-gui/src/app.rs`; `gpu_history_separates_identical_models_by_index` in `crates/ebbtop-core/src/history.rs` |
| Find agents beyond this network | `parse_probe_targets` tests in `crates/ebbtop-core/src/pairing.rs`; `scan_finds_a_fixture_responder_and_prefills_its_url` in `crates/ebbtop-gui/src/discovery.rs` |
| Pairing refusals are precise | `five_wrong_guesses_lock_only_the_attacker_source` in `crates/ebbtop-agent/src/pairing.rs`; `an_attacker_source_cannot_spend_the_victim_sources_enrollment` in `crates/ebbtop-agent/tests/pairing_http.rs`; `PairFailure::RateLimited` in `crates/ebbtop-core/src/pairing.rs` |
| VRAM tooltip | `vram_meter_hover_explains_the_definition_in_every_locale` in `crates/ebbtop-gui/src/app.rs` |

## What's new in this version

Applies to the **0.5.3** submission. Partner Center's What's new field takes
1500 characters. The block below is 935 characters.

Format rule for every submission: the block lists **app changes only** since the
version the Store currently serves (agent, installer and release tooling are out:
a Store user gets only the app). It opens with one line, `New since <Store
version>: <highlights>.`, then one `- Topic. What changed.` bullet per feature,
merging every release in between. Keep it at or under 1500 characters, and keep
zh-CN and zh-TW as the same bullets in the same order.

```
New since 0.5.2: every GPU is listed separately, discovery can reach tailnet hosts, and pairing refusals say exactly what to do next.

- All GPUs, separately graphed. A multi-GPU host now shows each card (G0, G1, …) with its own load, VRAM and history; identical models no longer merge into one graph.
- Find agents beyond this network. Alongside broadcast, the scan can probe a typed address or small network and your online Tailscale peers, so a tailnet or routed agent can be found without typing its ws:// address first.
- Pairing refusals are precise. Five wrong guesses now lock out only that address (the code stays valid for your other device), and a rate-limit slow-down is distinguished from a lockout so you retry the same code instead of re-minting.
- VRAM tooltip. Hovering the VRAM meter explains that its used figure includes the driver-reserved pool (like btop), which is why it can read higher than nvidia-smi at idle.
```

## How these lengths were measured

Partner Center counts characters, not bytes, and a count recorded here that
disagrees with the field limit is a false claim even when the text fits. Every
number below was produced by decoding the shipped block and calling `len()` on
it, so CJK text counts per character (`FENCE` is three backticks):

```sh
python3 - <<'PY'
FENCE = chr(96) * 3
t = open('docs/store-listing.md', encoding='utf-8').read()
for head in ("### zh-CN What's new", "### zh-TW What's new",
             "## What's new in this version"):
    i = t.index(head)
    s = t.index(FENCE + '\n', i) + len(FENCE) + 1
    print(head, len(t[s:t.index('\n' + FENCE, s)]))
h = t.rindex('keywords / search terms')      # the section, not this script
s = t.index(FENCE + '\n', h) + len(FENCE) + 1
block = t[s:t.index('\n' + FENCE, s)].replace('\n', ' ')
e = [k.strip() for k in block.split(',') if k.strip()]
print(len(e), 'entries', sum(len(x.split()) for x in e), 'words',
      max(map(len, e)), 'longest', repr(max(e, key=len)))
PY
```

Measured: en-US 935, zh-CN 366, zh-TW 384 characters against the 1500 limit,
and the keyword set 7 entries, 10 words and a 15-character longest entry
(`process monitor`) against caps of 7, 21 and 40.

## Previous releases (kept for the record)

### 0.5.2

```
New since 0.5.0: hosts behind the newest release are flagged with the exact version, and the update check no longer depends on the GitHub API.

- Behind hosts are flagged with the exact version. Each host is compared with the newest release, and the notice names that version with a copyable upgrade command. In the GitHub build, a Linux host that opts in can also be upgraded from the app itself.
- Update check. The app finds the newest release through the GitHub web redirect instead of the API, so API rate limits no longer block the check.
```

### 0.5.0

```
New since 0.4.4: dashboard readings for screen readers and clearer text in the dark theme.

- Dashboard readings. Screen readers can read the resource gauges and CPU percentages in the process table.
- Dark-theme contrast. Secondary text is easier to read on the status bar and in striped table rows.
- Older connection settings. The app preserves the saved credential when it migrates the original default connection.
- Keyboard operation. Arrow and Page keys move the pane splitter, and tabbing to a pane title scrolls its values into view at 150-200% zoom.
- Focus and announcements. Rows, titles and the splitter show a visible focus frame, and connection or kill-result changes are announced to screen readers.
- Pointer targets. Buttons, drop-downs, text fields, headers and table rows now measure at least 24 pixels high.
- Process IO rates. Linux agents report per-process disk read and write rates in wide-window columns; an unreadable counter shows as unavailable, never zero.
```

### 0.4.4

```
New since 0.4.1: dialogs take the keyboard, connections you can rely on, and clearer workload numbers.

- Dialogs take the keyboard when they open. The kill confirmation focuses its first button, which was 84 Tab presses away behind the process table; Settings focuses its active tab, so Tab reaches its controls instead of walking the dashboard behind it.
- Save accepts only what Test tested. Change a name, address or token after a green Test and Save stays locked until you test the new values. A Test that finishes after you have moved on is discarded, not announced for a host you are no longer looking at.
- Your saved token survives an upgrade. It is read back on launch, and a blank Save on the Connection tab no longer puts it at risk.
- Every place that takes a credential now names the transport beside it. Monitoring is plain unencrypted ws:// in this build, so the app says the agent belongs on a VPN or tailnet and warns what a shared network exposes.
- The Workloads total says what it sums. The roll-up is labelled as a sum of process memory, so it is not mistaken for a container's own memory.
- Clicking a workload name opens the process table filtered to that workload, instead of hiding the rows.
```

### 0.4.2

```
New since 0.4.1: connection settings you can rely on, and clearer workload numbers.

- Save accepts only what Test tested. Change a name, address or token after a green Test and Save stays locked until you test the new values. A Test that finishes after you have moved on is discarded, not announced for a host you are no longer looking at.
- Your saved token survives an upgrade. It is read back on launch, and a blank Save on the Connection tab no longer puts it at risk.
- Every place that takes a credential now names the transport beside it. Monitoring is plain unencrypted ws:// in this build, so the app says the agent belongs on a VPN or tailnet and warns what a shared network exposes.
- The Workloads total says what it sums. The roll-up is labelled as a sum of process memory, so it is not mistaken for a container's own memory.
- Clicking a workload name opens the process table filtered to that workload, instead of hiding the rows.
```
### 0.4.1

```
New since 0.3.2: themes, sortable workloads, container names, pinning, and an easier way to add a host.

- Themes. Settings has a Theme tab: Dark (the default), Light and High contrast, applied at once and saved. Add your own as JSON files; a broken file is never applied. Switching Windows between dark and light mode no longer resets the colours, and Light theme graph lines are easier to read.
- Sortable workloads. Click any Workloads column to sort, and again to reverse. In a wide window the process table's Workload column sorts too, and a mouse click on any process table header now sorts it.
- Container names. Rootless podman containers show their name instead of libpod-<id>, and sort by it (needs agent 0.4.1).
- Pin a process to keep it at the top of the table; the app says when it exits.
- Time spent disconnected is shaded on the graphs, not drawn as a flat line.
- Ctrl+, opens Settings, even while you type in a field.
- Add a host and its token in one place, on the Sources tab. If the credential store refuses the token, the app keeps it for the session or says so.
- When a host scan finds nothing, the app names likely causes and the exact pairing command.
- Agent version. The status bar, Settings and Sources show the agent's version, and an outdated agent gets a notice with the exact upgrade command.
- Read-only pairing. A client paired read-only no longer asks for process detail; the detail pane says why, and Kill is disabled.
```
### 0.3.2

```
First Store release (0.3.2).

- Live dashboard for every host you add: CPU, memory, network, disk and the process table, with GPU and workload roll-up on Linux hosts.
- Apple Silicon Mac hosts (macOS 13+) alongside Linux x86-64 hosts, installed by the same one-line script.
- Sortable, filterable process table with a per-process detail inspector.
- Pairing with a six-digit code; read-only tokens kept in the Windows credential store.
- The Store build updates through the Microsoft Store.
```

## Product features (up to 20 bullets, Partner Center "Product features")

```
Live CPU, memory, network and disk panels; GPU on Linux hosts
Apple Silicon Mac hosts (macOS 13+) as well as Linux x86-64 hosts
Sortable, filterable process table
Sort by any column of the Workloads pane and the process table
Per-process detail: command, working directory, children, threads, CPU and memory graphs
Workload grouping by systemd unit and container on Linux hosts
Container names for rootless podman workloads, in Workloads and the process table
Three colour themes (dark, light, high contrast) plus your own theme files
Settings opens with Ctrl+, or Cmd+,
Multiple hosts in one window, switchable inline
Pairing with a six-digit code (read-only token)
Tokens kept in the Windows credential store
No account, no cloud relay, no telemetry
Private-network first: LAN, VPN or tailnet
Free and open source (MIT)
```

## Box art (1:1)

Partner Center's 1:1 box art is
`docs/store-art/ebbtop-store-1080x1080-box-art.png`, exactly 1080x1080 PNG.
It is rendered at native resolution from the approved app icon source
(`crates/ebbtop-gui/assets/brand/svg/ebbtop-app-icon.svg`) through the repo's
brand builder, not upscaled from a smaller PNG. The tile is fully opaque,
with the graphite ground and the teal and frost mark. No text is baked in.

Public raw URL after publication:

```
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1080x1080-box-art.png
```

## App tile icons (1:1)

Three opaque PNG app tiles, each rendered natively at its own size from the
approved app icon source, not resized from a larger PNG:

- `docs/store-art/ebbtop-store-app-tile-300x300.png`
- `docs/store-art/ebbtop-store-app-tile-150x150.png`
- `docs/store-art/ebbtop-store-app-tile-71x71.png`

These are listing tile icons. The MSIX package's `StoreLogo` sizes are
generated separately by `deploy/windows/msix/make-assets.py`.

Public raw URLs after publication:

```
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-app-tile-300x300.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-app-tile-150x150.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-app-tile-71x71.png
```

## Poster art (portrait, 2:3)

Poster art is provided at both requested sizes and in all three storefront
languages, matching the per-language screenshot policy: the unsuffixed files
carry the English tagline, sub-line and footer caption with the English
dashboard card; the `-zh-cn` and `-zh-tw` files carry the same layout with
localized text (Noto Sans SC/TC) and the localized dashboard screenshot.
Each storefront listing uploads its own language's pair:

- `docs/store-art/ebbtop-store-720x1080-poster.png` (720x1080) — en-US
- `docs/store-art/ebbtop-store-1440x2160-poster.png` (1440x2160) — en-US
- `docs/store-art/ebbtop-store-720x1080-poster-zh-cn.png` (720x1080) — zh-CN
- `docs/store-art/ebbtop-store-1440x2160-poster-zh-cn.png` (1440x2160) — zh-CN
- `docs/store-art/ebbtop-store-720x1080-poster-zh-tw.png` (720x1080) — zh-TW
- `docs/store-art/ebbtop-store-1440x2160-poster-zh-tw.png` (1440x2160) — zh-TW

All are opaque PNG with the graphite ground, the Ledger mark, the Exo 2
Medium wordmark, and the dashboard card as the only imagery. The localized
variants reuse the English poster's brand block pixel-for-pixel; only the
tagline (`监控你自己的主机` / `監控你自己的主機`), the sub-line, the footer
caption and the embedded dashboard differ. If the dashboard scene or the
English poster changes, re-composite the localized pairs (ImageMagick over
the English poster, the localized 1366x768 screenshot, and the bundled Noto
faces).

Note: the two sizes are 2:3, not 9:16 — true 9:16 would be 720x1280 and
1440x2560. Partner Center's own upload form specifies exactly 720x1080 and
1440x2160 under the "9:16 Poster art" heading, so the sizes are confirmed
correct as-is.

Public raw URLs after publication:

```
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-720x1080-poster.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1440x2160-poster.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-720x1080-poster-zh-cn.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1440x2160-poster-zh-cn.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-720x1080-poster-zh-tw.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1440x2160-poster-zh-tw.png
```

## Super hero art (16:9)

Provided at both requested sizes in all three storefront languages, under the
same per-language policy as the posters. Partner Center's rule for this image
is that it must not include the product's title, so the hero has no wordmark
and the dashboard screenshot is cropped below its window title bar (row 44 of
the 1366x768 source) — the row where "EbbTop" would otherwise appear. The
layout is the brand mark (`ebbtop-mark-dark-512.png`), the localized tagline
and sub-line (Noto Sans SC/TC) on the left, and the bordered dashboard card on
the right; graphite ground `#23272B`, frost `#F5F7F8`, grey `#6B7680`:

- `docs/store-art/ebbtop-store-1920x1080-hero.png` (1920x1080) — en-US
- `docs/store-art/ebbtop-store-3840x2160-hero.png` (3840x2160) — en-US
- `docs/store-art/ebbtop-store-1920x1080-hero-zh-cn.png` (1920x1080) — zh-CN
- `docs/store-art/ebbtop-store-3840x2160-hero-zh-cn.png` (3840x2160) — zh-CN
- `docs/store-art/ebbtop-store-1920x1080-hero-zh-tw.png` (1920x1080) — zh-TW
- `docs/store-art/ebbtop-store-3840x2160-hero-zh-tw.png` (3840x2160) — zh-TW

This image is optional for the first submission: Partner Center requires it
only when a trailer plays at the top of the listing, and the pack ships no
trailers. It is still worth uploading — it becomes the top banner of the Store
page on Windows 10 1607+ and Xbox.

If the dashboard scene changes, re-composite alongside the posters (crop the
fresh localized 1366x768 screenshot at row 44 before scaling).

Public raw URLs after publication:

```
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1920x1080-hero.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-3840x2160-hero.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1920x1080-hero-zh-cn.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-3840x2160-hero-zh-cn.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-1920x1080-hero-zh-tw.png
https://github.com/Ebbwater/ebbtop/raw/main/docs/store-art/ebbtop-store-3840x2160-hero-zh-tw.png
```

## Screenshots

Thirteen images, all exactly 1366x768, in `docs/store-screenshots/`: nine
English scenes and the four localized ones that carry the dashboard and detail
scene in the language of each storefront listing, so a Chinese listing never
shows an English screenshot. The two 0.3.4-era scenes (pinned process, empty
discovery) ship in English only.

Partner Center takes a caption per image. Use these — they describe what the
scene shows, in the language of the listing they belong to.

**en-US**

| Image | Caption |
|---|---|
| `dashboard-en.png` | Live dashboard for one Linux host: CPU with per-core meters and temperature, memory and swap, network and disk throughput, GPU load and VRAM, the workload roll-up, and the process table. Status reads LIVE. |
| `process-detail-en.png` | The process detail inspector: command line with Copy, CPU time, virtual memory, start time, working directory, executable, child processes, top threads, and CPU and memory history graphs for the selected process. |
| `pairing-discovered.png` | First run: EbbTop finds the agents on your own network, showing each host name, agent version and address. |
| `pairing-code.png` | Pairing with a six-digit code: the app exchanges the code for a read-only token and stores it, so no token is typed by hand. |
| `pinned-process.png` | A process pinned to the top of the table: the pinned chip beside the row count names it, and the rest of the table stays sorted by the CPU% header. |
| `discovery-empty.png` | A discovery scan that found nothing: the three real causes, the exact ebbtop-agent --pair command, and the manual address and token fields below it. |

**zh-CN**

| Image | Caption |
|---|---|
| `dashboard-zh-cn.png` | 单台 Linux 主机的实时面板：CPU 每核占用与温度、内存与交换分区、网络与磁盘吞吐、GPU 占用与显存、工作负载汇总，以及进程表。状态显示为“实时”。 |
| `process-detail-zh-cn.png` | 进程详情面板：命令行与复制按钮、CPU 时间、虚拟内存、启动时间、工作目录、可执行文件、子进程、主要线程，以及所选进程的 CPU 与内存历史曲线。 |

**zh-TW**

| Image | Caption |
|---|---|
| `dashboard-zh-tw.png` | 單台 Linux 主機的即時面板：CPU 每核心使用率與溫度、記憶體與置換空間、網路與磁碟吞吐量、GPU 使用率與視訊記憶體、工作負載彙總，以及處理程序表。狀態顯示為「即時」。 |
| `process-detail-zh-tw.png` | 處理程序詳細資料面板：命令列與複製按鈕、CPU 時間、虛擬記憶體、啟動時間、工作目錄、執行檔、子處理程序、主要執行緒，以及所選處理程序的 CPU 與記憶體歷史曲線。 |

| File | Scene | Listing language |
|---|---|---|
| `ebbtop-store-1366x768-dashboard-en.png` | Dashboard (Linux host): CPU, memory, network, GPU, disk, workloads, process table, LIVE | en-US |
| `ebbtop-store-1366x768-process-detail-en.png` | A selected process: detail inspector with command line, CPU time, memory, cwd/exe, children, threads and two history graphs | en-US |
| `ebbtop-store-1366x768-pairing-discovered.png` | Pairing wizard: agents found on this network | en-US |
| `ebbtop-store-1366x768-pairing-code.png` | Pairing wizard: the six-digit code step | en-US |
| `ebbtop-store-1366x768-pinned-process.png` | A pinned process held at the top of the table, with its chip | en-US |
| `ebbtop-store-1366x768-discovery-empty.png` | Discovery scan with zero results and its coaching panel | en-US |
| `ebbtop-store-1366x768-dashboard-zh-cn.png` | Dashboard, Simplified Chinese interface | zh-CN |
| `ebbtop-store-1366x768-process-detail-zh-cn.png` | Process detail inspector, Simplified Chinese | zh-CN |
| `ebbtop-store-1366x768-dashboard-zh-tw.png` | Dashboard, Traditional Chinese interface | zh-TW |
| `ebbtop-store-1366x768-process-detail-zh-tw.png` | Process detail inspector, Traditional Chinese | zh-TW |

The four unsuffixed files (`dashboard.png`, `processes.png`, `pairing-code.png`,
`pairing-discovered.png`) are the original English scene set. `dashboard.png`
is the same scene as `dashboard-en.png` without the final workload rows;
`processes.png` is the table without a selection. Keep them because the README
and older notes reference them, but the Store listing uses the suffixed set.

Every image is generated, not captured by hand, from the app's own offscreen
renderer with fixture data (no real host names, addresses or tokens). Exact
commands:

```sh
cd <repo>
mkdir -p docs/store-screenshots
EBBTOP_SHOT_DIR=$PWD/docs/store-screenshots \
  cargo test -p ebbtop-gui --locked store_screenshots -- --ignored
```

The localized scenes set `language` in the `Config` they render with, which is
the same field the app reads at draw time, so these are real localizations and
not overlaid text. The bundled Noto faces are what make the Chinese render
offline.

Re-render after any UI change and commit the PNGs in the same change;
a listing screenshot that no longer matches the app is a review finding.

## Age rating (IARC questionnaire guidance)

Answer the questionnaire for what the app actually does. EbbTop is a
monitoring utility with no user-generated content, no communication features
and no purchases:

| Question area | Answer | Why |
|---|---|---|
| App category | Utility / productivity | It shows system metrics; there is no game or social element. |
| Violence, blood, sexual content, nudity, profanity, drugs, gambling, horror | No, all | The app renders numbers, charts and process names. |
| User-generated content shared with others | No | Nothing is uploaded anywhere; there is no feed, chat or profile. |
| Users can communicate with each other | No | No chat, comments, messaging or voice. |
| Shares user location | No | The app never requests location. |
| Shares personal information with third parties | No | There is no third party. Host addresses and tokens stay on the device. |
| Digital purchases, ads, in-app advertising | No | Free and open source; nothing is sold or advertised. |
| Unrestricted internet access | No | The app opens only the hosts the user configures. |
| Microsoft account sign-in | Not required | The Store handles installation; the app itself has no sign-in. |

Expected outcome: the lowest tier for every category (IARC "3+"-class in
most territories). If the questionnaire asks whether the app can display
third-party content, answer no: process names come from the user's own hosts.

## Privacy note (Partner Center privacy policy URL / description)

EbbTop connects only to hosts the user configures. It has no analytics, no
crash reporting, no advertising identifier and no account system, and it
sends nothing to the maintainers.

- **What is stored, and where:** host names, addresses and display settings
  in `%APPDATA%\ebbtop\config.json`; one token per host in the Windows
  credential store (service `ebbtop`, account = the host name you gave);
  a local log in `%LOCALAPPDATA%\ebbtop\ebbtop.log` with connection events and
  one stats line a minute. Nothing leaves the PC unless the user exports it
  (the support summary is written only when the user clicks Copy).
- **What goes over the network:** the WebSocket to each configured host, on
  the address and port the user typed. The Store build makes no other
  outbound request: unlike the GitHub download build, it has no update check
  (the Microsoft Store delivers updates).
- **What is never sent:** tokens, host lists or metrics to the maintainers;
  there is no endpoint to send them to. Log lines scrub URL query strings,
  and the support summary omits the host, address, path and token.
- **Tokens:** read-only for paired clients. The single write path is a
  user-confirmed kill signal to a process owned by the same user.

The project's public site states the same handling at
`https://ebbwater.net/ebbtop/privacy.html`.

## Accessibility statement (Partner Center "Accessibility" / product features)

Claims only what `docs/accessibility-audit.md` proves. The audit's own draft is
the source; this is that text with the two findings added since (A-11, the
UI-language tags on every tree node; and the note that the picker labels are
localized) and it deliberately does not claim full screen-reader support.

```
EbbTop is built to work with the keyboard and with Windows assistive technology.

Keyboard: the dashboard, the process table and the first-run wizard are operable
without a pointer. Tab reaches the resource and process panes and each module's actions
menu (Move up, Move down, Remove), the Add module control, the filter field of
each process table, the
column headers of the workload and process tables and Settings; the process
table is driven by
the arrow keys (Up/Down move the selection through the visible, filtered and
sorted rows), and with a row selected the Pin control holds that row at the top of
the table (also bound to the P key, which stays inert while a text field has the
keyboard). A column header sorts its table when clicked, and the same header is a
Tab stop whose Space key sorts it too. The selected process opens a detail pane
whose Kill action is reachable with Tab and opened with Space. The kill
confirmation takes the keyboard when it opens, with the signal choice already
focused, so Tab and Space pick the signal and run it without walking the table
behind it. Settings likewise takes the keyboard on its active tab when it opens.
Every step of the first-run wizard (host name, address, token, pairing code) can be reached and
activated from the keyboard. Settings also opens with the standard keyboard
chord (Ctrl+, on Windows and Linux, ⌘, on macOS) from anywhere in the window,
with the same chord named in the Settings button's hover text; it does not type
the comma into a field that has the keyboard, and pressing it again with
Settings open leaves the window (and its unsaved edits) alone.

Screen readers: buttons, text fields, check boxes, drop-downs, sliders and dialog
titles are exposed with their names and roles through the Windows UI Automation
tree (AccessKit). Connection state is shown as a word ("LIVE", "STALE",
"CONNECTING", "DOWN"), never by colour alone.

Display: the interface scales with Ctrl/Cmd + and -, and the chosen scale is
remembered between launches. Three colour themes ship — dark (the default),
light and a high-contrast dark scheme — and each is measured separately: body
text, headings, buttons, warnings, the connection badges and the selected row
meet WCAG 2.2 AA contrast on all three. On the default dark theme the selection
fill (#2a6d8f) is 3.09:1 against a panel, above the 3:1 non-text minimum, and
its cell text is white at 5.70:1 (light: 6.69:1 and 6.69:1; high contrast:
3.48:1 and 5.57:1). Secondary grey text clears AA on the default dark theme
too (4.56:1 and 4.67:1 on its two tightest surfaces); the light and
high-contrast themes clear it by wider margins. A theme file can be edited by hand for anything else, and it is not
contrast-checked — the app says so where the theme is chosen.

Language: the interface is available in English, Simplified Chinese and
Traditional Chinese, chosen in Settings > Display and remembered between
launches.

Known limitations, stated rather than glossed over: at 150-200% zoom
some values start below the visible area until the pane is tabbed to or
scrolled. Screen-reader language hints: every node in the accessibility
tree — the app's own rows and gauges and the built-in buttons and fields
alike — carries the active UI language, so assistive technology is told
which language the interface is in. Pointer targets meet the 24-pixel minimum WCAG 2.2 asks for:
buttons, drop-downs, text fields, pane titles, table headers and table
rows (27px pitch) all measure at least 24px high. Each limitation above is a recorded gap
with a retained test in the audit behind this statement.
```

Do not use "fully accessible", "WCAG 2.2 AA compliant", or "screen-reader
friendly": the audit is headless tree evidence, and the native
screen-reader pass (Windows Narrator, issue #92) is still pending, so a
blanket compliance claim would go beyond what is proven.

## Notes for certification

The one intake risk for a client-server app: a tester installs on a clean machine
with no EbbTop agent anywhere and sees only the first-run wizard. Paste this into
**Submission options -> Notes for certification** so the reviewer knows why.

```
EbbTop is a monitor for the customer's own Linux and Apple Silicon Mac machines,
not a hosted service. The Windows app has no account, no sign-in and no server
of its own: it connects over the customer's LAN, VPN or tailnet to a small
agent the customer installs on each host.

A reviewer testing on a clean machine therefore sees the first-run wizard with no
hosts listed, which is the correct empty state. Nothing is wrong and no
configuration is missing on Microsoft's side. To see a populated dashboard:

1. Use any Linux machine (a VM is fine) or an Apple Silicon Mac (macOS 13+) on
   the same network as the test PC.
2. On that host, run the one-line installer from our public repository:
   curl -fsSL https://github.com/Ebbwater/ebbtop/releases/latest/download/ebbtop-install.sh | bash
   It chooses the package from `uname`, installs a per-user systemd service or
   LaunchAgent, and prints a host address and a token path.
3. On the Windows PC, in the EbbTop wizard, type that address (format
   ws://<address>:45976/ws) and paste the token from the printed path, then Test
   and Save and connect. The dashboard reads LIVE within about a second.
   On macOS the token is at `~/Library/Application Support/ebbtop-agent/ebbtop.token`;
   the agent requires a token and refuses a public bind address. Alternatively
   run `~/Library/Application Support/ebbtop-agent/bin/ebbtop-agent --pair` on
   the Mac and enter the six-digit code.

Without a host, the screenshots on the listing show the populated dashboard, the
process table, the pinned row, the zero-result scan and both steps of the
pairing wizard; they are rendered from the shipping build, not mocked up.

The app makes no outbound connection except to the hosts the customer configures.
The Store build has no update check and no in-app updater, because the Store
delivers updates; the GitHub download build is the one with the updater. There is
no telemetry, no analytics and no crash reporting in either build.

The one write action in the app is an explicit, confirmed SIGTERM or SIGINT sent
by a Linux agent to a process owned by the same user who runs it; it cannot
signal root processes, PID 1, kernel threads, or another user's processes. The
macOS agent reports terminate as unsupported, and paired read-only tokens are
refused that action.
```

## Store listing keywords / search terms

Partner Center caps keywords at 7 entries, 40 characters each and 21 words in
total. This set is 7 entries, 10 words, longest entry 15 characters
(`process monitor`):

```
linux, macos, apple silicon, system monitor, process monitor, btop, homelab
```

## Support and additional information

| Field | Value |
|---|---|
| Support contact | `hello@ebbwater.net` (role address; change if it moves) |
| Website | `https://ebbwater.net/ebbtop` |
| Privacy policy | `https://ebbwater.net/ebbtop/privacy.html` |
| License | MIT (`LICENSE` in the repository) |
| Source code | `https://github.com/Ebbwater/ebbtop` |
| System requirements | Windows 10 1809+ / Windows 11, x64; for each machine monitored, a Linux x86-64 host (glibc 2.31+, systemd user) or an Apple Silicon Mac (macOS 13+, per-user LaunchAgent) running the EbbTop agent |
| Age rating | Lowest tier; see the questionnaire guidance above |

## Pricing and availability

Free. Available in every market where the Store lists desktop apps. No
in-app purchases, no subscriptions, no ads.

## Before submitting (checklist)

- [ ] Version bumped in `Cargo.toml` **and**
      `deploy/windows/msix/AppxManifest.xml` (the packaging script refuses a
      mismatch).
- [ ] `EbbTop-<version>-x64.msix` built by the `store-package` job for the
      release tag, and its `sha256` recorded.
- [ ] `wack-gate` job report XML downloaded from the run and read: no FAIL
      rows on a non-optional test (`deploy/windows/msix/parse-wack-report.ps1`
      is the same reader the job runs; `OPTIONAL="TRUE"` failures are findings,
      not blockers).
- [ ] Screenshots re-rendered at 1366x768 from the same commit.
- [ ] Unsigned MSIX submitted by the `store-publish` workflow
      (`store-publish.yml`, which runs after a green `windows-build` for the
      tag); the Store re-signs it. That workflow is off until the owner sets
      `STORE_PUBLISH_ENABLED=true` and provisions the `store-publish`
      environment (see [SIGNING.md](SIGNING.md), "Automatic Store publishing"),
      so a manual Partner Center upload is still the fallback.
      `verify-msix.py` and `wack-gate` must pass, and the submission summary
      must report an accepted status (`PreProcessing`, `Certification`,
      `Release`, `Publishing` or `Published`). The CLI prints a submission id
      only with a failure or a certification report, so on a clean success
      read the id from Partner Center. Being in
      certification is a successful submission; the listing appears up to
      three business days later.
- [ ] Listing text above pasted; age rating questionnaire answered as above.
