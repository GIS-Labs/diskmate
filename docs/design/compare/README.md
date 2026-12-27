# 风格方案对比（第二轮，记录）

> 2026-12-27 选定**方案 C：Fluent 2 深色优先**，完整设计稿见 `docs/design/README.md`。本目录只作记录，不再更新。

第一版设计稿（`docs/design/README.md` 和 `diskmate-ui.html`）没有通过：太像后台管理系统，分类没有颜色区分，重点数字不突出。这一轮先出 6 个风格方案，对比同样的画面，选定一个后再重做全部页面。

## 文件

- `styles.html`：6 个方案的设计稿，浏览器直接打开。顶部工具条切方案、页面和深浅色。
  - 地址参数：`scheme=A..F`、`page=home|results`、`theme=light|dark`、`shot=1` 隐藏工具条。
- `<方案>-home-light.png`、`<方案>-results-light.png`、`<方案>-results-dark.png`：每个方案 3 张，1280 × 800。
- `compare-home-light.png`、`compare-results-light.png`、`compare-results-dark.png`：同一画面 6 个方案排成 3 × 2。
- `compare.html`：拼对比图用的页面。

## 每个方案都满足的要求

- **标题栏合成一排**：程序图标、名称、导航（清理 / 操作记录 / 关于）和窗口按钮在同一排。Fluent 方案用 Windows 11 的窗口按钮；F 按 macOS 习惯画在左上角。
- **结果页只有一个主数字**：「已选可释放 8.6 GB」。直接释放和进回收站的量用小字写在下面。
- **分类色贯穿**：系统、浏览器、开发、个人、聊天各一种颜色，用在图标、横条、环形图或堆叠条上。每个项目有自己的图标（npm 包、浏览器、缩略图、崩溃、虚拟磁盘、休眠等），不再全部用「系统」图标。
- **以可释放为重点**：环形图和堆叠条显示「已选可释放」按类别拆分，点类别筛选列表。
- **标明处理方式**：每一项写「直接删除，可重新生成」「移到回收站，可找回」「运行系统命令」「压缩虚拟磁盘，数据不变」「迁移到其他盘，留链接」之一。
- **小项也看得到**：横条用平方根比例，最短 6%。可回收量未知的项（WinSxS、Docker 虚拟磁盘）横条变淡或画斜纹，不计入主数字。

## 对比

| 方案 | 一句话取舍 | Slint 难度 | 推荐度 |
| --- | --- | --- | --- |
| A 克制 Fluent | 最像 Windows 11 设置；Mica 背景和留白显得高级，但数据不够抢眼 | 中（Mica 要原型验证） | ★★★★ |
| B 数据突出 Fluent | 顶部蓝色大区放主数字和分类堆叠条，一眼看到能腾多少；列表保持克制 | 低 | ★★★★★ 推荐 |
| C 深色优先 Fluent | 深色下分类色有发光感，最有「工具」气质；浅色版相对平淡 | 中（发光要叠层模拟） | ★★★ |
| D Material 3 | 圆润、色块强、底部操作条加 FAB 很醒目；但在 Windows 上像安卓应用 | 低到中 | ★★ |
| E 极简深色专业 | 等宽大数字、细线条、表格密度高，信息最多；对普通用户偏冷、偏专业 | 低到中（控件都要自己画） | ★★★ |
| F Cupertino | 精致克制，但红黄绿按钮、居中标题、分段控件在 Windows 上很违和；毛玻璃侧栏 Slint 做不了 | 中 | ★ 仅作参考 |

推荐 B：最直接回应「重点数字不突出、看不出大小」的问题，全部效果 Slint 都能直接做，风险最小。也可以 B 的顶部数据区 + A 的左侧类别导航组合。

## Slint 可行性（按当前锁定的 Slint 1.19）

### 自绘标题栏（所有方案共用）

- 去掉系统标题栏：`Window` 设 `no-frame: true`。
- 拖动窗口：标题栏空白处按下时调用 winit 的 `drag_window()`（通过 `slint::winit_030::WinitWindowAccessor`，需要开 slint 的 `unstable-winit-030` 特性）。系统接管拖动，拖到屏幕边缘的贴靠照常可用。
- 双击最大化、最小化 / 最大化 / 关闭按钮：`slint::Window` 的 `set_maximized`、`set_minimized`、`hide`，按钮自己画。
- **悬停最大化按钮弹出贴靠布局：做不到原生效果的风险高。** Windows 只在窗口对 `WM_NCHITTEST` 返回 `HTMAXBUTTON` 时弹出，需要用 Win32 子类化窗口过程（`SetWindowSubclass`），winit 不提供这个入口。先做原型：成功就保留；不成功的替代方案是 `Win + Z` 和拖到屏幕边缘贴靠，这两种都不受影响。
- 窗口边缘拉伸、Windows 11 圆角和阴影：去掉边框后要原型验证；圆角不对时用 `DwmSetWindowAttribute(DWMWA_WINDOW_CORNER_PREFERENCE)` 指定。

### 各方案的特殊效果

| 效果 | 方案 | 结论 |
| --- | --- | --- |
| Mica 半透明背景 | A（C 的深色背景也可用） | Slint 没有 API。要让窗口背景透明，再对窗口句柄调用 `DwmSetWindowAttribute(DWMWA_SYSTEMBACKDROP_TYPE)`，是否和 Slint 的渲染器配合要原型验证。不行就用稿里的浅渐变或纯色代替，观感差别不大。 |
| 渐变大色块 | B、D | 可以：`Rectangle` 的 `background: @linear-gradient(...)` |
| 分类环形图、堆叠条 | 全部 | 可以：环形图用 `Path` 画圆弧，堆叠条用几个 `Rectangle` 并排 |
| 发光的环形图、横条 | C | `drop-shadow` 只对 `Rectangle` 生效。横条可以直接用；环形图在下面再叠一层更粗的半透明圆弧模拟 |
| 斜纹（可回收量未知） | B | 没有图案填充；用一张小的平铺 SVG 图片代替，或者改成浅色实心 |
| Material 控件 | D | Slint 自带 `material` 样式（`material-light`、`material-dark`），按钮、勾选框、开关、进度条、输入框、滚动区可以直接用；筛选标签（chip）、悬浮大按钮（FAB）、底部操作条要自己画。Roboto 字体要打包进程序 |
| 等宽数字、细线条 | E | 可以：数字用 `Cascadia Mono`（Windows 11 自带，Windows 10 回退到 `Consolas`）。Slint 没有现成的这类主题，按钮、勾选框、表格行、快捷键提示都要自己画，但都是简单的矩形和文字 |
| 毛玻璃侧栏 | F | Slint 不支持背景模糊，只能用纯色侧栏。Slint 有 `cupertino` 样式可用于基础控件 |

## 选定之后

按选定的方案重做全部页面：首页、扫描中、结果页、详情抽屉、完成页，深浅两套；扫描中的数字递增、图形按类别生长，完成页的「已释放 X GB」反馈和「另有 Y GB 已移到回收站，可找回」，都在那一轮画。
