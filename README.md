# XiangqiForge

基于 Rust、egui 和 wgpu 的中国象棋桌面客户端，支持手动对弈、人机对弈、双引擎对弈、无限分析、中文记谱和局面编辑。

当前版本 **0.1.0**。Windows 已完成构建与真实 UCI Pikafish 验证；UCCI 已通过 Mock 进程测试。其他平台、真实 UCCI 引擎和 Fairy-Stockfish 尚待实机验证。

- [更新记录](CHANGELOG.md)
- [设计规划](design.md)（当前实现以本 README 为准）
- [引擎配置示例](engines.example.toml)
- [音效来源与许可状态](crates/xiangqi-gui/assets/audio/NOTICE.md)

## 功能

- 暖木色矢量棋盘，支持点选、拖拽、合法落点、翻转、悔棋与历史导航。
- 顶部“引擎持红 / 引擎持黑”统一切换双方手动、单方引擎和双引擎对弈。
- UCI/UCCI 引擎管理、NNUE 自动发现、超时保护、过期结果隔离与进程回收。
- 无限分析、一至三路 MultiPV、中文主变、推荐箭头和红方视角的评分显示。
- 编辑摆子、六字段 FEN 导入与复制、黑方先行局面、临时分析变化。
- 引擎配置持久化、外部修改冲突检测、折叠日志、可调音量和对局音效。

## 快速开始

使用 Rust 2021 edition，当前验证工具链为 **Rust 1.91.1**。Windows 默认 MSVC 构建需要 Visual Studio C++ Build Tools 与 Windows SDK；`cargo check` 成功不代表链接工具已经齐备。

```sh
git clone https://github.com/lwtyr/XiangqiForge.git
cd XiangqiForge
cargo run --locked -p xiangqi-gui
```

普通启动不会执行外部引擎。在“引擎配置与连接”中选择本地引擎，然后点击“引擎持红”“引擎持黑”或“开始分析”。也可通过命令行预填路径并自动连接：

```sh
cargo run --locked -p xiangqi-gui -- --engine "C:/engines/pikafish/pikafish.exe"
cargo run --locked -p xiangqi-gui -- --config "local-config/engines.toml"
```

引擎可执行文件、NNUE 权重和系统中文字体由使用者本地提供。可用 `XIANGQIFORGE_FONT` 指定字体文件；首次成功加载的完整字体在进程内共享，避免 egui 初始化时复制整份文件，修改字体设置后需要重启。

Windows 默认仅初始化 wgpu 的 OpenGL 后端，以降低空闲内存；若图形初始化失败且应用尚未创建，会尝试一次 wgpu 主后端（如 Vulkan / DX12）。显式设置 `WGPU_BACKEND` 时沿用该设置且不自动回退，例如 `gl` 或 `vulkan`；其他平台保留框架默认策略。GUI 日志会显示实际后端与显卡名称，运行仍需要兼容的显卡驱动。

日常使用建议构建 Release 版本，启用优化并剥离符号以减小 EXE：

```sh
cargo build --locked --release -p xiangqi-gui
```

普通 Cargo 构建的 Windows 产物为 `target/release/xiangqi-gui.exe`，调试构建位于 `target/debug/`。在 Windows 上重新构建前，应退出同一输出目录中正在运行的程序。

### Windows GNU 构建

未安装 MSVC/SDK 时，可在 **Git Bash** 中使用 GNU helper。须安装完整 GNU 主机工具链，仅安装 GNU 标准库目标不够：

```sh
rustup toolchain install 1.91.1-x86_64-pc-windows-gnu --profile minimal --component llvm-tools-preview --component clippy --component rustfmt --no-self-update
bash scripts/cargo-windows-gnu.sh build --locked --release -j 1 -p xiangqi-gui
```

脚本使用固定版本的官方 GCC、LLD 和 LLVM 工具，首次运行下载 MinGW 库并验证固定 SHA256；不执行归档内安装脚本，不改变全局工具链配置。下载和解压使用独立目录。

默认缓存根目录为 `%USERPROFILE%/.xiangqiforge-build-tools`。可通过 `XIANGQIFORGE_BUILD_CACHE` 设置其他路径；缓存路径必须不含空格。以下 `D:/XiangqiForge-build-cache` 仅为可替换示例：

```sh
XIANGQIFORGE_BUILD_CACHE='D:/XiangqiForge-build-cache' bash scripts/cargo-windows-gnu.sh build --locked --release -j 1 -p xiangqi-gui
```

GNU helper 的产物位于 `<缓存根目录>/1.91.1-x86_64-pc-windows-gnu/target/release/xiangqi-gui.exe`；调试构建位于相应的 `target/debug/`。

### Windows 内存实测

2026-12-07 在 Windows / NVIDIA GeForce GTX 1660 Ti 上，以独立空白配置、系统 `msyh.ttc` 字体、未连接引擎和相同窗口尺寸测试。窗口最小化后，在启动约 30～85 秒间分别采样三次：

| 程序 | EXE 大小 | 私有内存 | 工作集 |
| --- | ---: | ---: | ---: |
| 优化前 Debug，默认多后端 | 234.76 MiB | 404～406 MiB | 434～436 MiB |
| 同一 Debug，仅设置 `WGPU_BACKEND=gl` | 234.76 MiB | 232 MiB | 232.5 MiB |
| 优化后 Release，默认配置 | 18.44 MiB | 142 MiB | 138.4 MiB |

本机空白私有内存下降约 65%，EXE 缩小约 92%；两者是不同指标。翻转、缩放和试听后私有内存曾升至约 283 MiB，最小化闲置后回落并稳定在约 145 MiB。

真实 Pikafish 三路无限分析时，GUI 私有内存约 326～336 MiB、工作集约 243 MiB；停止分析并回收引擎后，GUI 私有内存回落至约 196 MiB。独立引擎进程当时约占 264 MiB 私有内存，未计入 GUI 数据。以上为有限时段的场景实测，显卡驱动、窗口大小、音频和引擎状态都会影响内存，不能把空白值当作运行上限或长期无泄漏证明。

## 桌面对弈与分析

| 引擎持红 | 引擎持黑 | 行为 |
| --- | --- | --- |
| 关闭 | 关闭 | 双方手动合法走棋 |
| 开启 | 关闭 | 引擎执红，用户执黑 |
| 关闭 | 开启 | 用户执红，引擎执黑 |
| 开启 | 开启 | 两个独立引擎进程轮流对弈 |

执方切换从当前可见局面继续，保留根 FEN、历史游标、临时变化与重复记录。切换期间先回收旧引擎，再执行最后一次选择。有效配置无需先保存，点击执方按钮即可连接。

- **走棋与历史**：点选或拖拽棋子。悔棋回退一着并暂停自动执方与分析，保留未来历史；“前进”“开局”“末尾”和历史行可导航。翻转只改变显示方向。
- **临时变化**：从历史节点走出新着法会建立临时变化。“返回主线”恢复主线末尾；“采用当前变化”采用当前路径并舍弃未采用的后续着法。
- **无限分析**：双方执方都关闭时可开始分析。按引擎能力提供一至三路 MultiPV；分析输出不会自动落子。停止或导航会清空旧评分与箭头。
- **评分**：统一为红方视角，正分有利红方。条形比例由 `1 / (1 + exp(-cp / 400))` 换算，是启发式显示，不是实测胜率；杀棋显示 `M+n` / `M-n`。
- **对局设置**：设置每步思考时间、双引擎新增着数上限及新局。双引擎默认每步 1000ms、最多新增 400 着，也可分别选择红黑方已保存配置。
- **退出与异常**：终局、停止或引擎错误会保留棋盘和原因，并回收进程；窗口关闭会等待后台退出。迟到的搜索结果不会进入新局面。

日志默认收起，展开后可查看引擎收发文本和 stderr。界面最多保留 1024 条、约 1 MiB，超长单行会截断。完整棋谱与临时变化目前仅保存在内存中。

## 局面编辑与 FEN

点击“编辑局面”从当前可见棋盘建立独立草稿。支持连续放置、替换、点击搬移、拖拽、橡皮擦、右键删除及翻转；可恢复标准开局、仅保留帅将、清空或恢复进入时局面。

选择红先/黑先，设置无吃子半回合计数与回合号后，可导入或复制六字段 FEN。兼容红方 `w/r`、马 `N/H`、象 `B/E`，输出使用 `w`、`N`、`B`。修改输入文本不会立即改变草稿。

应用、导入和复制会检查双方帅将、棋子数量、九宫、士象及兵卒可达位置、将帅照面和非行棋方被将等条件。静态检查不证明局面能从标准开局实际走出。应用后建立新根并保持暂停；取消保留原棋盘、历史和变化，也保持暂停。

FEN 不保存重复历史。黑方先行及非首回合局面按真实行棋方与回合号编号。编辑过程中禁止普通走子、历史导航和引擎启动。

交互参考 [public-Xiangqi](https://github.com/sojourners/public-Xiangqi) 的棋子面板、直接摆子与右键删除，以 Rust/egui 独立实现，未复制其 Java/FXML 代码或图像资源。

## 引擎与配置

“高级引擎设置”可管理名称、协议、NNUE、线程、Hash、MultiPV 及配置条目。Windows 提供原生文件选择窗口，其他平台暂用手动输入；选中文件只更新草稿，不会自动启动或保存。

默认配置路径：

| 平台 | 路径 |
| --- | --- |
| Windows | `%LOCALAPPDATA%/XiangqiForge/engines.toml` |
| macOS | `~/Library/Application Support/XiangqiForge/engines.toml` |
| Linux | `$XDG_CONFIG_HOME/XiangqiForge/engines.toml`，默认 `~/.config/XiangqiForge/engines.toml` |

可用 `--config` 指定其他文件。建议将仓库内的个人配置放在已忽略的 `local-config/`，只提交脱敏示例。

保存通过同目录临时文件写入、同步和替换。GUI 比较加载或上次保存时的原始字节快照；外部修改、删除或新建文件会阻止覆盖并保留草稿，需重新加载后再编辑。新版窗口通过同目录 `<配置文件名>.lock` 的非阻塞系统锁协调保存；锁文件会保留，锁随句柄关闭释放。外部编辑器和旧版程序不参与该锁。序列化保留支持的数据字段，不保留注释和排版。

TOML 相对路径锚定到配置文件目录。GUI 直接输入的相对引擎路径锚定到启动目录，相对 NNUE 路径锚定到引擎工作目录；推荐使用绝对路径。未配置 NNUE 时自动查找 `pikafish.nnue`，仅在引擎广告 `EvalFile` 时发送；显式无效权重路径会报错。

UCI/UCCI 可显式选择或自动探测。搜索接口输入统一使用毫秒；UCCI 未启用 `usemillisec` 时按秒转换，正数向上取整、零增量保持零。单位在连接期间固定。单步限时搜索默认增加“请求思考时间 + 5 秒”的宿主超时保护，显式 `search_timeout` 优先；无限分析、固定深度及双方时钟默认没有额外总时限。

用本地引擎检查握手、权重和合法搜索结果：

```sh
cargo run --locked -p xiangqi-engine --example engine_probe -- "C:/engines/pikafish/pikafish.exe" auto 8
```

## 音效

顶部可切换静音，“音效设置”提供音量与五种试听，默认开启、音量 35%。音量只影响本程序。优先级为 **终局 > 将军 > 吃子 > 普通落子**；历史浏览、编辑、非法走子和迟到结果保持安静。悔棋音在引擎回收完成且实际退回一着后播放。

三份内置 WAV 位于 `crates/xiangqi-gui/assets/audio/`，统一为 22,050 Hz、单声道、16-bit PCM。吃子音由本地原始 `eat.wav` 转换，完整保留 16,947 个样本、约 0.77 秒。运行时无需原始 `sounds/` 目录；该原始素材集合不纳入 Git。替换内置文件后需要重新构建。

音效偏好保存到引擎配置旁的 `<完整文件名>.ui.toml`；普通启动和试听不写入配置。Windows 使用 WinMM 播放，其他平台目前显示音效暂不可用。日志 `Audio backend accepted playback` 仅表示系统接口接受请求。

音效来源、转换方式与许可状态见 [NOTICE](crates/xiangqi-gui/assets/audio/NOTICE.md)。`scripts/generate-voice-cues.ps1` 是使用 Windows 离线 TTS 与 FFmpeg 生成备选语音的工具，不是当前导入音效的生成流程。

## 开发与验证

| Crate | 职责 |
| --- | --- |
| `xiangqi-core` | 纯标准库规则内核、合法走法、FEN、摆设校验、ICCS/中文记谱、基础结果判定、Perft |
| `xiangqi-engine` | UCI/UCCI 编解码、配置、NNUE 发现、Tokio 进程管理、Mock 与实机检查工具 |
| `xiangqi-gui` | eframe/wgpu 界面、对弈与分析、编辑器、历史与变化、配置、日志和音效 |

内核和协议使用 ICCS 坐标：`a0` 为红方左下角，`i9` 为黑方右上角；屏幕方向只在 GUI 转换。同列仕/士、相/象保留来源纵线，例如“仕六进五”“相七进五”。多纵线同名合法着法通过 `[来源纵线]` 后缀消歧。

规则结果包含将死/困毙、三次重复、单方长将判负及 120 半回合无吃子判和；兵卒移动不会清零自然限着。`make_move` 验证走法，控制层负责决定是否在判和后停止。编辑器使用严格的 `Position::from_setup`，分析用 `Position::from_fen` 保留宽松摆设解析。

引擎层通过 session/generation 隔离搜索结果，GUI 再关联局面 revision/request。替换搜索经过 `stop`、旧 `bestmove` 和 readiness 屏障。使用 `session.shutdown().await` 回收进程并继续排空事件。`EngineCatalog::save` 是显式无条件写入，编辑器应使用 `load_with_snapshot` / `save_if_unchanged`。

运行完整测试与静态检查：

```sh
cargo test --locked -j 1 --workspace --features xiangqi-engine/mock-engine,xiangqi-gui/mock-engine -- --test-threads=1
cargo fmt --all -- --check
cargo clippy --locked -j 1 --workspace --all-targets --features xiangqi-engine/mock-engine,xiangqi-gui/mock-engine -- -D warnings
```

两个 Mock feature 启用测试专用引擎与进程集成测试，不影响正常 GUI 入口。`default-members` 仅包含 `xiangqi-core`，所以单独 `cargo test` 不会覆盖整个工作区。Windows GNU 环境可将 `cargo` 换成 `bash scripts/cargo-windows-gnu.sh`；依赖已缓存时可加 `--offline`。

`v0.1.0` 发布前验证：**457 项通过、0 失败、1 项既定耗时 Perft 跳过**；格式检查、严格 Clippy 和 Windows GNU 调试构建通过。桌面试听确认播放接口接受请求，未对扬声器实际听感作验证。

当前 `Unreleased` 优化回归：**470 项通过、0 失败、1 项既定耗时 Perft 跳过**；新增 13 项启动回退与字体缓存测试，格式检查、严格 Clippy 和 Windows GNU Release 构建通过。桌面验证了中文显示、翻转、缩放、吃子音播放接口、真实 Pikafish 三路分析与自动落子、悔棋、历史前进及关闭回收。初始化失败回退由故障注入单测验证，尚未在不支持 OpenGL 的显卡上实测；手动点选与拖拽本轮未完成桌面复测。

耗时 Perft 与逐着节点检查：

```sh
cargo test --locked -p xiangqi-core --release --test perft startpos_depth_5 -- --ignored --exact
cargo run --locked -p xiangqi-core --release --example perft -- 4
```

标准开局深度 1～5 参考节点数为 `44`、`1920`、`79666`、`3290240`、`133312995`。Perft 只检查合法走法，不应用重复或自然限着判和。

## 版本与标签

- `Cargo.toml` 的 `[workspace.package].version` 是版本号来源，三个 crate 统一继承。
- 发布使用附注 Git 标签 `vMAJOR.MINOR.PATCH`，首个公开版本为 `v0.1.0`；预发布使用 `v0.2.0-rc.1` 等形式。
- 每次发布先更新 Cargo 版本、`Cargo.lock` 与 [CHANGELOG](CHANGELOG.md)，完成验证后给对应提交打标签。
- 修复递增 PATCH，功能递增 MINOR；在 `0.x` 阶段，破坏兼容性的变更也递增 MINOR，并在更新记录注明。
- 已公开标签不移动、不覆盖；发布后的修正使用新版本。`main` 为默认开发分支，未发布内容记录在 `Unreleased`。

## 当前限制与许可

完整亚洲棋规（长捉、长兑等）、PGN/XQF 导入导出、完整变着树、走子动画、双方总棋钟、循环赛、Elo 统计和多平台安装包尚未实现。

本仓库目前公开源码，**尚未指定开源许可证**。公开可见不代表授予额外的使用、修改或再分发许可。内嵌音效含外部来源素材，其权利与代码分开，当前授权记录见 [音效 NOTICE](crates/xiangqi-gui/assets/audio/NOTICE.md)。外部引擎、权重和字体不随仓库分发，各自遵循其原有许可；Pikafish 使用 GPLv3。
