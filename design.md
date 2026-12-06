# XiangqiForge — 基于 Rust 的中国象棋桌面客户端技术开发文档

> 本文保留设计规划与开发约定，包含尚未实现的方案；当前功能、依赖、平台验证范围和构建方式以 [README](README.md) 为准。SQLite、rodio、完整变着树、棋谱文件与多平台安装包等描述不代表当前版本已经实现。

本技术文档面向采用 Rust 开发的跨平台中国象棋桌面界面软件（**XiangqiForge**），核心目标是在保持低内存占用与高帧率渲染的同时，提供完整的中国象棋规则校验、对弈与复盘交互，以及对 **Pikafish（皮卡鱼）**、**Fairy-Stockfish**（UCI 协议）和传统 **ElephantEye（象眼）/ 旋风**（UCCI 协议）等外部 AI 引擎的无缝加载与管理能力。

## 1. 系统架构与技术选型

### 1.1 技术栈对比与推荐方案

| 层次 | 推荐方案 | 备选方案 | 选型理由 |
| :--- | :--- | :--- | :--- |
| GUI 渲染层 | `eframe` + `egui` (`wgpu`) | `iced` / `Tauri 2.0` | 纯 Rust 即时模式，自绘 2D 棋盘、箭头、胜率条极易实现，无 WebView 内存开销 |
| 异步与进程通信 | `tokio` (`process`, `sync`) | `std::thread` + `crossbeam` | 原生异步管道读写（stdin/stdout），优雅处理超时、并发分析与多引擎对战 |
| 序列化与配置 | `serde` + `toml` + `serde_json` | `ron` | 引擎配置清单、用户偏好设置读写直观，易于手工编辑 |
| 棋谱与开局库 | `rusqlite` (SQLite) | 本地文件系统 | 支持大规模开局库检索、变着树存储与历史对局管理 |
| 音频与日志 | `rodio` + `tracing` | `kira` + `log` | 轻量级落子/吃子/将军音效播放，结构化引擎协议日志追踪 |

### 1.2 总体分层架构

系统采用 **Cargo Workspace 多 Crate 解耦设计**，确保象棋规则内核与引擎协议层完全不依赖 GUI 框架，便于独立单元测试和未来扩展 CLI/Web 版本。

```mermaid
graph TD
    subgraph UI["表现层 (xiangqi-gui / egui)"]
        BoardView["棋盘与动画渲染"]
        EvalBar["实时胜率条与PV箭头"]
        MoveTree["着法列表与变着树"]
        EnginePanel["引擎监控与参数面板"]
    end

    subgraph App["应用控制层 (AppState)"]
        GameCtrl["对局状态机 (人机/机机/分析)"]
        Channel["跨线程消息总线 (mpsc)"]
    end

    subgraph Core["规则内核层 (xiangqi-core)"]
        Board["棋盘表示与Zobrist哈希"]
        MoveGen["走法生成与合法性校验"]
        Notation["FEN / ICCS / 中文纵线记谱"]
        Rules["长将/60回合自然限着判定"]
    end

    subgraph Engine["引擎管理层 (xiangqi-engine)"]
        Mgr["子进程生命周期管理器"]
        UCI["UCI 协议适配器 (Pikafish)"]
        UCCI["UCCI 协议适配器 (传统引擎)"]
    end

    UI --> App
    App --> Core
    App <--> Channel
    Channel <--> Mgr
    Mgr --> UCI
    Mgr --> UCCI
    UCI -.->|"stdin/stdout"| Ext1["Pikafish 可执行文件"]
    UCCI -.->|"stdin/stdout"| Ext2["ElephantEye 等引擎"]
```

### 1.3 Cargo Workspace 目录规划

```text
xiangqi-forge/
├── Cargo.toml                  # Workspace 根配置
├── assets/                     # 棋盘纹理、矢量棋子、中文字体(NotoSerifSC)、音效
├── crates/
│   ├── xiangqi-core/           # 纯规则内核（零异步/零GUI依赖）
│   │   └── src/
│   │       ├── board.rs        # 10x9 棋盘状态、Zobrist 哈希
│   │       ├── movegen.rs      # 伪合法/合法走法生成、将军与照面检测
│   │       ├── fen.rs          # FEN 编解码
│   │       ├── notation.rs     # ICCS <-> 中文纵线记谱双向转换
│   │       ├── rules.rs        # 重复局面、长将/长捉基础判定、60回合规则
│   │       └── pgn.rs          # PGN / XQF 棋谱解析与变着树
│   ├── xiangqi-engine/         # 外部引擎通信层
│   │   └── src/
│   │       ├── protocol.rs     # 统一抽象 Trait 与指令/事件枚举
│   │       ├── uci.rs          # Pikafish / Fairy-Stockfish 解析器
│   │       ├── ucci.rs         # UCCI 协议解析器
│   │       ├── manager.rs      # Tokio 子进程托管、看门狗、多实例池
│   │       └── config.rs       # 引擎配置与 NNUE 权重自动发现
│   └── xiangqi-gui/            # 桌面客户端入口
│       └── src/
│           ├── main.rs         # 窗口初始化、字体加载、Tokio 后台桥接
│           ├── state.rs        # UI 全局状态与对局控制器
│           ├── widgets/        # 棋盘画布、胜率条、引擎日志控制台
│           └── audio.rs        # 音效触发器
└── tests/                      # 集成测试与 Mock 引擎
```

## 2. 象棋规则内核设计 (`xiangqi-core`)

### 2.1 坐标系与棋盘数据结构

采用与 UCI/UCCI 协议完全一致的坐标系，避免反复翻转坐标引发 Bug：

- **列（File）**：`0..9` 对应 `'a'..='i'`（红方视角从左到右）。
- **行（Rank）**：`0..10` 对应 `'0'..='9'`（红方底线为 `0`，黑方底线为 `9`）。
- **格子索引（Square）**：`sq = rank * 9 + file`，范围 `0..90`。例如红方初始右炮位于 `h2`（`rank=2, file=7, sq=25`），炮二平五记为 `h2e2`。

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Color {
    Red,
    Black,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PieceKind {
    King,     // 帅 / 将
    Advisor,  // 仕 / 士
    Elephant, // 相 / 象
    Horse,    // 马
    Rook,     // 车
    Cannon,   // 炮
    Pawn,     // 兵 / 卒
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Piece {
    pub color: Color,
    pub kind: PieceKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Move {
    pub from: u8, // 0..90
    pub to: u8,   // 0..90
}

#[derive(Debug, Clone)]
pub struct Position {
    pub squares: [Option<Piece>; 90],
    pub side_to_move: Color,
    pub halfmove_clock: u16, // 无吃子半回合计数（用于60回合自然限着）
    pub fullmove_number: u16,
    pub zobrist_hash: u64,   // 增量维护，用于重复局面与开局库查询
    pub history_hashes: Vec<u64>,
}
```

### 2.2 走法合法性与特殊规则校验

走法生成分为**伪合法生成（Pseudo-legal）**与**合法性过滤（Legal）**两步：

1. **棋子约束**：帅/士限制在九宫格内；象不过河且校验“塞象眼”；马校验“蹩马腿”；炮非吃子路径无阻挡、吃子路径恰有 1 枚炮架；兵过河前仅向前、过河后可左右平移。
2. **王安全与老将照面（Flying General）**：执行 `make_move` 后，检查己方帅/将是否被对方车、马、炮、兵攻击，同时检查红黑双王是否处于同一纵线且中间无任何棋子阻隔。
3. **FEN 兼容性**：标准初始局面 FEN 为 `rnbakabnr/9/1c5c1/p1p1p1p1p/9/9/P1P1P1P1P/1C5C1/9/RNBAKABNR w - - 0 1`。解析器需同时兼容红方行棋标志 `w`（Pikafish/UCI 标准）与 `r`（部分老 UCCI 引擎习惯）。
4. **重复局面与判例分级**：
   - **第一阶段（基础规则）**：利用 `zobrist_hash` 检测 3 次重复局面与 120 半回合无吃子（60 回合自然限着）；若重复循环中某一方每步均处于“将军”状态，直接判定为**长将判负**。
   - **第二阶段（亚洲棋规扩展）**：记录循环内每一步的攻击目标变化，区分“长捉”（追击无根子或高价值子）与“长兑/一将一闲”，并在 UCCI 模式下支持向引擎发送 `banmoves` 禁止违规重复着法。

### 2.3 中文纵线记谱双向转换

界面需将引擎输出的 ICCS 坐标（如 `b0c2`）实时转换为可读中文着法（如 `马八进七`）：

- 红方纵线从右向左编号 `一` 到 `九`；黑方从红方左侧向右编号 `1` 到 `9`。
- **同列多子消歧**：同一纵线上存在 2 枚相同己方棋子（如双车、双炮、双马）时，按行进方向以 `前`/`后` 区分；若同一纵线存在 3 枚及以上兵/卒，按 `前`/`中`/`后` 或 `一`/`二`/`三` 标注。

## 3. 外部 AI 引擎接入架构 (`xiangqi-engine`)

### 3.1 UCI 与 UCCI 协议差异与统一适配

以 **Pikafish** 为代表的现代引擎使用 **UCI** 协议，而国内大量经典引擎使用 **UCCI** 协议。二者命令格式存在关键差异，需通过统一抽象层屏蔽：

| 协议能力 | UCI（Pikafish / Fairy-Stockfish） | UCCI（ElephantEye / 传统引擎） |
| :--- | :--- | :--- |
| 握手初始化 | `uci` -> 响应 `id` / `option` -> `uciok` | `ucci` -> 响应 `id` / `option` -> `ucciok` |
| 参数设置 | `setoption name Threads value 4` | `setoption threads 4`（无 `name`/`value` 关键字） |
| 权重文件 | `setoption name EvalFile value pikafish.nnue` | 通常内置或通过自定义 option 指定 |
| 局面与思考 | `position fen ... moves ...` + `go wtime ... btime ...` | `position fen ... moves ...` + `go time ...` |
| 禁手支持 | 不原生支持 `banmoves`（通过规则选项控制） | 支持 `banmoves <m1> <m2>` 禁止长捉/长将着法 |
| 退出指令 | `quit` | `quit` -> 响应 `bye` |

### 3.2 统一引擎事件与指令模型

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolKind {
    Uci,
    Ucci,
    AutoDetect,
}

#[derive(Debug, Clone)]
pub enum EngineCommand {
    SetOption { name: String, value: String },
    NewGame,
    StartSearch {
        fen: String,
        moves: Vec<String>,
        limits: SearchLimits,
        ban_moves: Vec<String>, // 仅 UCCI 生效
    },
    Stop,
    Quit,
}

#[derive(Debug, Clone)]
pub enum SearchLimits {
    Infinite,                       // 无限分析模式
    Depth(u32),                     // 固定深度
    MoveTimeMs(u64),                // 单步限时
    Clock {
        wtime_ms: u64,
        btime_ms: u64,
        winc_ms: u64,
        binc_ms: u64,
    },
}

#[derive(Debug, Clone)]
pub enum EngineEvent {
    Ready {
        protocol: ProtocolKind,
        name: String,
        author: String,
        options: Vec<EngineOptionMeta>,
    },
    SearchInfo(SearchInfo),         // 深度、评分、NPS、MultiPV 主变线
    BestMove {
        best: String,
        ponder: Option<String>,
    },
    RawLog { direction: LogDir, line: String }, // 供调试控制台展示
    Error(String),
    Terminated(Option<i32>),
}

#[derive(Debug, Clone)]
pub struct SearchInfo {
    pub depth: u32,
    pub seldepth: Option<u32>,
    pub multipv: u32,               // 多变着序号（1 为最优线）
    pub score: Score,               // Cp(i32) 或 Mate(i32)
    pub nodes: u64,
    pub nps: u64,
    pub time_ms: u64,
    pub pv: Vec<String>,            // ICCS 走法序列
}
```

### 3.3 引擎生命周期状态机与进程安全

```mermaid
stateDiagram-v2
    [*] --> Stopped
    Stopped --> Starting : "spawn 子进程"
    Starting --> Handshaking : "发送 uci (超时回退 ucci)"
    Handshaking --> Ready : "收到 uciok/ucciok 且 isready -> readyok"
    Ready --> Searching : "发送 position + go"
    Searching --> Stopping : "用户悔棋/切换局面/点击停止"
    Stopping --> Ready : "收到 bestmove"
    Searching --> Ready : "思考完成收到 bestmove"
    Ready --> Stopped : "发送 quit"
    Starting --> Crashed : "启动失败或非零退出"
    Handshaking --> Crashed : "握手超时 (3s)"
    Searching --> Crashed : "stdout EOF / 进程崩溃"
```

**关键工程细节（跨平台避坑指南）**：

1. **协议自动探测**：启动进程后优先发送 `uci`，若 1500ms 内未收到 `uciok` 则尝试发送 `ucci`；若 3000ms 内仍无响应则判定启动失败并回收进程。
2. **Windows 隐藏黑框**：在 Windows 平台使用 `tokio::process::Command` 启动引擎时，必须通过 `creation_flags(0x08000000)`（即 `CREATE_NO_WINDOW`）隐藏控制台窗口，避免界面弹出黑色终端。
3. **防僵尸进程**：设置 `cmd.kill_on_drop(true)`，并在应用退出或引擎切换时先发 `quit`，等待 500ms 优雅退出，超时后调用 `child.kill().await` 强制清理。
4. **Pikafish NNUE 权重自动配置**：Pikafish 强依赖同目录下的 `pikafish.nnue` 文件。启动引擎时应将子进程工作目录（`current_dir`）设为引擎可执行文件所在目录；若配置中指定了自定义 `EvalFile` 路径，在握手完成后自动下发 `setoption name EvalFile value <path>`。
5. **切换局面时的竞态处理**：在无限分析模式下，用户快速连续点击悔棋或翻看历史着法时，UI 层需维护一个递增的 `search_generation: u64` 令牌。新局面下发前先发 `stop`，忽略旧 `generation` 返回的延迟 `SearchInfo` 和 `BestMove`，防止界面闪现旧局面的箭头与评分。

## 4. 界面交互与渲染设计 (`xiangqi-gui`)

### 4.1 线程模型与无阻塞通信

`egui` 运行在主渲染线程，`tokio` 运行时托管在独立后台线程，二者通过双通道异步解耦：

- **下行通道**（UI -> EngineManager）：`tokio::sync::mpsc::UnboundedSender<ManagerRequest>`，发送加载引擎、设置参数、开始/停止思考指令。
- **上行通道**（EngineManager -> UI）：`std::sync::mpsc::Sender<EngineEvent>`，引擎后台每解析出一条 `SearchInfo` 或 `BestMove`，写入通道后立即调用 `egui_ctx.request_repaint()` 唤醒渲染帧，避免空闲时高频轮询消耗 CPU。

### 4.2 界面布局与视觉组件

主窗口采用经典两栏/三栏自适应布局：

- **左侧/中央主视区**：
  - **动态胜率条（Eval Bar）**：位于棋盘左侧，将引擎返回的厘兵值（`cp`）通过 Sigmoid 函数映射为胜率百分比：`P_win = 1 / (1 + exp(-cp / 400))`。若返回 `Mate(n)`（杀棋步数），胜率条直接推满并标注 `M+n` / `M-n`。
  - **矢量/纹理棋盘画布**：基于 `egui::Painter` 绘制 10×9 网格、九宫斜线、楚河汉界、兵/炮星标；支持翻转棋盘（红在下/黑在下）、合法落点圆点提示、上一步起止高亮框，以及 **MultiPV 推荐着法箭头**（第 1 推荐线用深绿/蓝色粗箭头，第 2/3 推荐线用半透明次级箭头）。
  - **平滑落子动画**：记录 `MoveAnimation { piece, from_pos, to_pos, start_time, duration: 180ms }`，使用 `ease_out_cubic` 缓动插值渲染移动轨迹。
- **右侧功能面板**：
  - **引擎分析卡片**：显示当前引擎名称、深度（Depth/SelDepth）、算力（NPS）、哈希表占用（Hashfull），以及可点击预览的 MultiPV 主变线列表（自动转为中文着法）。
  - **着法列表与变着树**：支持分支变着（复盘拆棋时试走不同变化而不覆盖主线）、一键复制/粘贴 FEN、导入导出 PGN 棋谱。
  - **引擎原始日志抽屉（可折叠）**：带时间戳显示 `>>>`（发送）与 `<<<`（接收）原始协议文本，支持手工输入命令调试引擎。

### 4.3 引擎配置持久化 (`engines.toml`)

```toml
[[engines]]
id = "pikafish-avx2"
name = "Pikafish 2026 (AVX2)"
executable = "/path/to/pikafish-avx2"
protocol = "Uci"
working_dir = "/path/to/"

[engines.options]
Threads = "4"
Hash = "512"
MultiPV = "3"
EvalFile = "pikafish.nnue"
"Sixty Move Rule" = "true"
```

## 5. 测试验证与跨平台发布策略

### 5.1 核心测试矩阵

1. **Perft 走法生成器验证**：在 `xiangqi-core` 中针对标准开局与复杂中残局运行 1~5 层 Perft 节点计数（标准开局 Depth 1 = 44），与 Pikafish / Fairy-Stockfish 的 `go perft <depth>` 官方结果逐层比对，确保走法生成零误差（包括塞象眼、蹩马腿、炮架、照面）。
2. **协议解析与 Mock 引擎集成测试**：在 `tests/` 下编写极简 Rust Mock 可执行文件（同时模拟 UCI 与 UCCI 响应、慢响应超时、异常崩溃场景），在 CI 中验证 `EngineManager` 的自动探测、状态机切换、`generation` 防串台和进程清理逻辑。
3. **中文记谱往返测试**：抽取真实 PGN 棋谱验证 `Move -> 中文着法 -> Move` 与 `Position -> FEN -> Position` 的 100% 无损往返。

### 5.2 跨平台打包与字体处理

- **中文字体嵌入**：`egui` 默认字体不包含完整汉字，需在 `assets/fonts/` 打包开源字体（如思源宋体 `NotoSerifSC` 子集或霞鹜文楷）或回退加载系统字体（Windows `simhei.ttf`/`msyh.ttc`，macOS `PingFang.ttc`，Linux `NotoSansCJK`），启动时注入 `egui::FontDefinitions`，确保棋子字面（帥仕相傌俥炮兵 / 將士象馬車砲卒）与中文记谱一致清晰。
- **构建与分发**：使用 `cargo-packager` 或 `cargo-dist` 生成 Windows `.msi` / 绿色免安装 `.zip`、macOS `.app` / `.dmg` 与 Linux `AppImage`。引擎二进制文件遵循各自开源协议（如 Pikafish 为 GPLv3），推荐软件本体通过配置加载用户本地引擎。

## 6. 迭代开发里程碑

| 阶段 | 周期参考 | 核心交付内容 |
| :--- | :--- | :--- |
| M1：内核与基础棋盘 | 1~2 周 | 完成 `xiangqi-core`（规则、FEN、Perft 通过）与 `egui` 静态棋盘、鼠标点选/拖拽双人对弈 |
| M2：Pikafish UCI 接入 | 1~2 周 | 完成 `xiangqi-engine` 进程托管、UCI 协议解析、人机对弈模式、基础引擎参数配置面板 |
| M3：复盘分析与 UCCI 扩展 | 2 周 | 实现无限分析模式、胜率条、MultiPV 箭头、中文纵线记谱、变着树、UCCI 兼容与协议控制台 |
| M4：体验打磨与打包 | 1 周 | 增加落子动画与音效、机机对战（引擎测试赛）、PGN/XQF 导入导出及多平台安装包构建 |

## 7. AI 编码代理执行指令与验收清单（可直接下发给 GPT / Codex）

### 7.1 强约束与避坑规范

1. **依赖版本锁定**：使用 Cargo Workspace 管理 `xiangqi-core`、`xiangqi-engine`、`xiangqi-gui`。统一采用 Rust 2021 edition，GUI 统一使用 `eframe = "0.29"`（全项目 API 一致，不混用旧版 `egui` 方法），异步使用 `tokio = { version = "1", features = ["full"] }`。
2. **坐标系硬规范**：规则内核与协议层统一采用 ICCS（`a0` 为红方左下角，`i9` 为黑方右上角，`sq = rank * 9 + file`）。仅在 `xiangqi-gui` 渲染层做屏幕 Y 轴映射（红在下时 `screen_y = 9 - rank`，翻转时 `screen_y = rank`），禁止在 core 层混入 UI 坐标。
3. **规则正确性门禁**：完整实现老将照面、蹩马腿、塞象眼、炮架吃子判定；标准初始局面 Perft Depth 1 必须为 44；FEN 解析同时兼容红方标识 `w` 和 `r`。
4. **引擎管理硬规范**：启动引擎子进程时将 `current_dir` 设为可执行文件所在目录以加载 `pikafish.nnue`；Windows 使用 `#[cfg(windows)]` + `creation_flags(0x08000000)` 隐藏黑框并开启 `kill_on_drop(true)`；通过递增 `search_generation: u64` 丢弃旧局面延迟输出；后台推送事件后必须调用 `ctx.request_repaint()`。
5. **中文字体渲染**：`xiangqi-gui` 启动时优先加载项目内置或系统常见中文字体并注册到 `egui::FontDefinitions`，确保棋子汉字与中文记谱无方块乱码。

### 7.2 分阶段执行指令与验收点

每次仅推进一个阶段，通过对应测试门禁后再进入下一阶段：

1. **Step 1 — `xiangqi-core` 规则内核**：初始化 Cargo Workspace，完成棋盘、走法生成、FEN、ICCS 与中文纵线记谱及单元测试。
   - **验收点**：`cargo test -p xiangqi-core` 全部通过；验证初始局面 Perft Depth 1 = 44、老将照面拦截生效、`h2e2` 准确转换为 `炮二平五`。
2. **Step 2 — `xiangqi-engine` 引擎通信层**：完成 UCI/UCCI 自动探测、子进程生命周期管理、Pikafish 选项下发与 Mock 引擎集成测试。
   - **验收点**：接入本地真实 `pikafish` 可执行文件运行单步搜索，确认 `pikafish.nnue` 正常加载、Windows 不弹黑框、退出程序后无残留进程。
3. **Step 3 — `xiangqi-gui` 基础对弈界面**：完成棋盘绘制、点选走子、人机对弈接入 Pikafish、右侧基础控制栏与引擎原始日志。
   - **验收点**：中文字体显示清晰无方块，人机对弈完整跑通至绝杀/认输，引擎日志实时可见。
4. **Step 4 — 进阶分析与持久化**：补齐无限分析模式、胜率条、MultiPV 箭头、着法历史/悔棋与 `engines.toml` 持久化。
   - **验收点**：无限分析模式下连续快速点击悔棋，确认胜率条与 MultiPV 箭头不会闪回旧局面数据。
