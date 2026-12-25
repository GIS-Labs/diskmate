# diskmate

[English](README.md) | 简体中文

diskmate 是开源的 Windows C 盘清理工具：说明每项占用是什么、能不能删，支持安全清理、迁移到其他盘和撤销。

> 状态：早期开发中。目前只有工程骨架，扫描、规则、处理动作和正式界面正在开发。

## 环境要求

- Windows 10 1809 及以上
- Rust stable（用 [rustup](https://rustup.rs/) 安装）和 MSVC 工具链

## 构建和运行

```powershell
cargo build
cargo run -p diskmate
```

在本地跑和 CI 相同的检查：

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 目录结构

```
diskmate/
├─ crates/
│  ├─ scan/      扫描引擎
│  ├─ rules/     规则加载、路径展开、匹配、检测条件
│  ├─ actions/   删除、迁移、执行命令、压缩虚拟磁盘
│  └─ journal/   操作日志和撤销
├─ rules/        *.toml 规则文件
└─ app/          Slint 界面
```

## diskmate 写入的文件

| 内容 | 位置 |
| --- | --- |
| 配置文件 | `%LOCALAPPDATA%\diskmate\config.toml` |
| 日志（按天滚动，保留最近 14 个） | `%LOCALAPPDATA%\diskmate\logs\` |

设置环境变量 `DISKMATE_DATA_DIR` 可以换成别的目录；设置 `RUST_LOG`（例如 `RUST_LOG=debug`）可以调整日志级别。

配置项：

```toml
# "auto" 跟随系统语言；"zh" 或 "en" 固定为中文或英文。
language = "auto"
# 扫描时跳过的目录。
exclude_dirs = ['D:\data']
```

## 许可协议

可任选以下一种协议使用：

- Apache License 2.0（[LICENSE-APACHE](LICENSE-APACHE)）
- MIT 协议（[LICENSE-MIT](LICENSE-MIT)）

界面使用 [Slint](https://slint.dev) 构建，按 Slint 的免费协议（Royalty-free Desktop, Mobile, and Web Applications License）使用。

除非你明确声明，你有意提交并被本项目收录的贡献（按 Apache-2.0 协议的定义）都按上面的双协议授权，不附加其他条款。
