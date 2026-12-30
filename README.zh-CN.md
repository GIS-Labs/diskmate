# diskmate

[English](README.md) | 简体中文

diskmate 是开源的 Windows C 盘清理工具：说明每项占用是什么、能不能删，支持安全清理、把持续变大的文件夹迁移到其他盘，以及撤销。

<img src="docs/screenshots/overview-dark.jpg" alt="diskmate 概览页：C 盘剩余空间、建议和本周涨得最多的文件夹">

> 状态：v0.3 预览版（[v0.3.0-preview.1](https://github.com/GIS-Labs/diskmate/releases/tag/v0.3.0-preview.1)）。预览版用于试用，功能还可能调整。截图是中文界面和示例数据；diskmate 也支持英文。

## 功能

截图跟随你的 GitHub 主题显示深色或浅色。

**概览**：C 盘剩余空间、最近一周涨了多少、按这个速度多久会低于提醒线，占用最大的几条建议（每条一个按钮），以及和上次扫描相比涨得最多的文件夹。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/overview-dark.jpg">
  <img src="docs/screenshots/overview-light.jpg" alt="概览页">
</picture>

**清理**：统计每条规则在 C 盘上匹配到的内容（缓存、临时文件、聊天软件文件、虚拟磁盘等），分成“可放心清理”“建议迁移”“需要确认”三组。每一项都写明它是什么、删掉会怎样、能不能恢复。会自动重新生成的缓存直接删除，你自己的文件进回收站。清理后留在本页：底部列出“本次已清理”，不用重新扫描就能接着清理。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/clean-dark.jpg">
  <img src="docs/screenshots/clean-light.jpg" alt="清理后的清理页，列出本次已清理的项">
</picture>

**增长**：每次读到整盘的扫描都会保存一份各文件夹大小的快照。增长页对比两次快照，列出涨了的文件夹，看清是谁在把 C 盘填满。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/growth-dark.jpg">
  <img src="docs/screenshots/growth-light.jpg" alt="增长页">
</picture>

**迁移**：用向导把会持续变大的文件夹（下载、视频、文档等）搬到其他盘，做法和资源管理器里“位置 → 移动”相同；微信、QQ、企业微信的文件给出修改指引。先预览，再复制并核对文件；取消或出错时全部改回原样。迁移可以撤销。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/migrate-dark.jpg">
  <img src="docs/screenshots/migrate-light.jpg" alt="迁移向导的预览步骤">
</picture>

**软件**：已安装的程序按占用排序，可以直接打开卸载程序；另列出 AppData 和 ProgramData 里、程序已经不在了的卸载残留。残留只是推测，默认一个都不勾，勾选的进回收站。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/software-dark.jpg">
  <img src="docs/screenshots/software-light.jpg" alt="软件页">
</picture>

**空间分布（色块图）**：整盘的色块图，每个文件夹是一块，面积按实际占用，颜色按里面的文件类型（视频、图片、安装包、程序、缓存……），清理规则覆盖的部分加描边。默认显示 2 层（滑块可调到 5 层）；单击色块在右侧看详情和最大的 10 项，双击或点带斜纹的块进入下一层。从“磁盘”页打开。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/space-map-dark.jpg">
  <img src="docs/screenshots/space-map-light.jpg" alt="C 盘的空间分布色块图">
</picture>

另外：

- **磁盘**：查看其他本地盘，列出最大的文件夹和文件，每个盘各自保存增长快照。
- **托盘和空间不足提醒**：通知区域图标每 10 分钟看一次 C 盘剩余空间，低于提醒线时弹 Windows 通知；可以开机启动。
- **操作记录和撤销**：每次操作都有记录，移到回收站的删除和迁移可以在“操作记录”页撤销。
- **按需申请管理员权限**：diskmate 以普通用户身份运行，只在处理需要管理员权限的项时启动一个以管理员身份运行的辅助程序（见[管理员权限](#管理员权限)）。

## 下载和安装

从 [Releases](https://github.com/GIS-Labs/diskmate/releases) 下载。每个版本有安装版和便携版两种，每个文件旁边同名的 `.sha256` 文件是它的 SHA256 校验值。

**安装版**（`diskmate-v<版本>-setup.exe`）

1. 运行安装程序。为所有用户安装到 `C:\Program Files\diskmate`，安装时需要管理员权限（弹一次 UAC）。装到 Program Files 是因为 diskmate 的辅助程序以管理员身份运行，这里的程序只有管理员能改。安装程序会在开始菜单里加上 diskmate；勾选后也会在桌面放快捷方式。
2. 卸载：在“设置 > 应用 > 已安装的应用”（“应用和功能”）里卸载，同样需要管理员权限。卸载时会询问是否同时删除 `%LOCALAPPDATA%\diskmate`（配置、日志、操作日志和增长快照）。

**便携版**（`diskmate-v<版本>-windows-x64.zip`）

1. 解压到任意位置，双击 `diskmate.exe` 即可。不需要安装；规则已编译进程序。`diskmate-helper.exe` 要和 `diskmate.exe` 放在一起：需要管理员权限的项由 diskmate 启动它来处理。辅助程序以管理员身份运行，请把便携版放在可信、其他程序改不了的目录；如果所在目录不需要管理员权限就能修改，diskmate 会在日志里提示。
2. 卸载：如果打开过“开机启动”，先在设置里关掉；然后删除解压出来的文件夹。如果也不想保留配置、日志、操作日志和快照，再删除 `%LOCALAPPDATA%\diskmate`。

**SmartScreen**：安装程序和程序都还没有代码签名。第一次运行时 Windows SmartScreen 可能提示“Windows 已保护你的电脑”：点“更多信息”，再点“仍要运行”。

## 环境要求

从源码构建需要：

- Windows 10 1809 及以上
- Rust stable（用 [rustup](https://rustup.rs/) 安装，使用 MSVC 工具链，Windows 上默认就是）
- Visual Studio Build Tools，勾选“使用 C++ 的桌面开发”工作负载（提供 MSVC 链接器和 Windows SDK）

## 构建和运行

```powershell
git clone https://github.com/GIS-Labs/diskmate.git
cd diskmate
cargo run -p diskmate --release
```

第一次构建要下载并编译全部依赖，需要几分钟。生成的程序在 `target\release\diskmate.exe`。用 `cargo build --release --workspace` 会同时构建提权辅助程序 `target\release\diskmate-helper.exe`，放在同一目录。

在本地跑和 CI 相同的检查：

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 管理员权限

diskmate 默认以普通用户身份启动，扫描和大部分操作这样就能做。以下几项需要管理员权限：

- Windows 临时文件（`C:\Windows\Temp`）
- Windows 更新下载缓存
- 旧版 Windows（`Windows.old`）
- 放在 `C:\Windows` 或 `C:\ProgramData` 下的崩溃转储和 Windows 错误报告（用户目录下的不需要）
- 传递优化缓存
- 休眠文件（`powercfg /hibernate off`）
- 系统组件存储清理（WinSxS，用 DISM）
- 压缩 WSL 和 Docker Desktop 的虚拟磁盘（用 `diskpart`）

diskmate 以普通用户身份运行时执行这些项，会以管理员身份启动同目录下的辅助程序 `diskmate-helper.exe`。Windows 只弹一次 UAC 确认；之后的项直接交给辅助程序，不再询问，辅助程序空闲 5 分钟后自动退出。diskmate 本身始终以普通用户身份运行。

辅助程序只执行这些规则自己的操作，只处理规则在本机匹配到的路径，禁区路径一律拒绝；只接受同目录下 `diskmate.exe` 的请求，自己不写任何文件，做了什么照常记进 diskmate 的操作记录。安全设计见 `crates/helper/src/lib.rs`。

拒绝 UAC 提示或找不到辅助程序时，什么都不会执行，结果里会出现“以管理员身份重启”，确认后会打开一个以管理员身份运行的 diskmate。也可以一开始就右键“以管理员身份运行”。

## 安全说明

- **只有会自动重新生成的缓存才直接删除**。程序会自己重建的缓存和临时文件（浏览器和开发工具的缓存、临时文件夹、缩略图、崩溃转储、Windows 更新下载等）直接删除，空间立即释放；其他内容，尤其是你自己的文件，都进回收站。每条规则写明了用哪种方式（规则文件里的 `delete = "permanent"`），说明和确认框里也会写。路径太长、进不了回收站的文件会跳过并列出来。`Windows.old` 这类特别大的内容，Windows 可能不会把它留在回收站里，这一项的说明里有提醒。
- **移到回收站的删除和迁移可以撤销**：在“操作记录”页撤销，回收站里的文件放回原处，迁移的文件夹移回原位并去掉链接。直接删除、命令（DISM、`powercfg` 等）和磁盘压缩不能撤销，每一项的说明里写了它的效果能不能、怎样还原。
- **禁区路径永不处理**。`rules/forbidden/` 里的规则保护 `C:\Windows\System32`、`C:\Windows\Installer`、`C:\Program Files`、页面文件、`System Volume Information` 等位置。任何会碰到它们的操作都会被拒绝，撤销也一样。盘符根目录、相对路径和带 `..` 的路径同样会被拒绝。
- 正在使用的文件会跳过并列出来，不会强行处理。

## 规则

diskmate 对每一项的认识来自 `rules/` 下的规则文件：一条规则一个 TOML 文件，按文件夹分组（`system`、`browser`、`chat`、`personal`、`dev`、`forbidden`）。规则在构建时打包进程序，改了或新增规则后重新 `cargo run` 构建即可。

文件格式见 [docs/rules.md](docs/rules.md)。欢迎贡献规则：给某个占 C 盘的程序加一条规则，通常只是一个 TOML 文件。提交前请先在真机上跑一遍，说明里写清这是什么、删掉会怎样、能不能恢复。

## 目录结构

```
diskmate/
├─ crates/
│  ├─ scan/      扫描引擎
│  ├─ rules/     规则加载、路径展开、匹配、检测条件
│  ├─ actions/   删除、迁移、执行命令、压缩虚拟磁盘
│  ├─ journal/   操作日志和撤销
│  ├─ growth/    增长追踪：磁盘快照和对比
│  ├─ drives/    其他本地盘：列出盘符、整盘扫描、最大文件
│  └─ helper/    diskmate-helper.exe：按请求执行需要管理员权限的操作
├─ rules/        *.toml 规则文件（构建时打包进程序）
├─ docs/         rules.md：规则文件格式；signing.md：代码签名计划；
│               screenshots/：README 截图（en/ 下是英文版）；
│               design/：界面设计稿
├─ installer/    安装包的 Inno Setup 脚本
└─ app/          Slint 界面和 diskmate 程序本身
```

## diskmate 写入的文件

| 内容 | 位置 |
| --- | --- |
| 配置文件 | `%LOCALAPPDATA%\diskmate\config.toml` |
| 日志（按天滚动，保留最近 14 个） | `%LOCALAPPDATA%\diskmate\logs\` |
| 操作日志（用于历史和撤销） | `%LOCALAPPDATA%\diskmate\journal\` |
| 增长快照（每次读到整盘的扫描后各文件夹的大小） | `%LOCALAPPDATA%\diskmate\snapshots\` |

设置环境变量 `DISKMATE_DATA_DIR` 可以换成别的目录；设置 `RUST_LOG`（例如 `RUST_LOG=debug`）可以调整日志级别。

配置项（大部分也可以在设置页里改）：

```toml
# "auto" 跟随系统语言；"zh" 或 "en" 固定为中文或英文。
language = "auto"
# "system" 跟随 Windows 的深浅色设置；"dark" 或 "light" 固定为深色或浅色。
# 也可以在标题栏的外观按钮里切换。
theme = "system"
# 扫描时跳过的目录。
exclude_dirs = ['D:\data']
# diskmate 运行时在通知区域（托盘）显示图标。
tray = true
# 关闭窗口时隐藏到托盘，而不是退出。
close_to_tray = false
# C 盘剩余空间低于多少 GB 时弹通知；0 表示不提醒。需要托盘图标，每 10 分钟检查一次。
low_space_gb = 20
# 每个盘保留的增长快照数，更早的自动删除。
snapshot_keep = 10
# 在清理页用“忽略此项，不再提示”隐藏的规则；可以在“设置 > 排除和忽略”里恢复。
ignored_rules = []
```

开机启动默认关闭。打开后，`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `diskmate` 值会运行 `diskmate.exe --tray`，只显示托盘图标。diskmate 已在运行时再次打开，会把已有的窗口调到前面。

## 许可协议

可任选以下一种协议使用：

- Apache License 2.0（[LICENSE-APACHE](LICENSE-APACHE)）
- MIT 协议（[LICENSE-MIT](LICENSE-MIT)）

界面使用 [Slint](https://slint.dev) 构建，按 Slint 的免费协议（Royalty-free Desktop, Mobile, and Web Applications License）使用。

除非你明确声明，你有意提交并被本项目收录的贡献（按 Apache-2.0 协议的定义）都按上面的双协议授权，不附加其他条款。
