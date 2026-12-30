<div align="center">

<img src="assets/logo.png" width="112" alt="DuckLocal logo">

# DuckLocal

**指向你的文件，用 SQL 拿到答案。**

快速的原生桌面数据工作台，直接查询 CSV、Parquet、JSON、Excel 和 DuckDB 文件。<br>
不用配置连接，不用建 schema，也不会上传任何数据。

[![最新版本](https://img.shields.io/github/v/release/JetSquirrel/DuckLocal?label=release&color=3b7bd6)](https://github.com/JetSquirrel/DuckLocal/releases/latest)
[![License](https://img.shields.io/badge/license-Apache--2.0-3b7bd6)](LICENSE)
![Platforms](https://img.shields.io/badge/platforms-macOS%20·%20Windows%20·%20Linux-555)
![Built on DuckDB 2.0](https://img.shields.io/badge/built%20on-DuckDB%202.0-fff100?labelColor=555)

**[下载](#下载)** · **[功能](#功能)** · **[给 AI Agent 用](#为-ai-agent-而建)** · **[快捷键](#键盘快捷键)** · **[隐私](#隐私)** · **[文档](https://ducklocal.app/docs/zh/)** · **[ducklocal.app](https://ducklocal.app/zh/)** · **[English](README.md)**

[![macOS](https://img.shields.io/badge/Download-macOS-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-macos-arm64.dmg)
[![Windows](https://img.shields.io/badge/Download-Windows-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-windows-x86_64.zip)
[![Linux](https://img.shields.io/badge/Download-Linux-3b7bd6?style=for-the-badge)](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-linux-x86_64.tar.gz)

<img src="assets/screenshot-dashboard.png" alt="DuckLocal 中的订单仪表盘：指标卡、按渠道的营收柱状图和每日订单折线图" width="100%">

</div>

## 为什么用 DuckLocal

- **打开就能查**：打开一个文件、文件夹或通配符，里面的每张表都能直接查询。
- **数据不出本机**：数据只留在你的电脑上，不需要账号，也没有遥测。
- **原生且快**：用 Rust 写成，界面基于 GPUI，内置 DuckDB，不是套了壳的浏览器页面。
- **从查询到仪表盘**：查询结果可以直接画图，仪表盘存成纯文本的 `.dash` 文件，和数据放在一起。
- **Agent 也能用**：同一个二进制可以无窗口运行并输出 JSON，AI agent 能自己探索数据，再把结果交回你的窗口。

它和 DuckDB UI、DBeaver 有什么不同，什么时候该选它们：见 [ducklocal.app/zh/#compare](https://ducklocal.app/zh/#compare)。

## 下载

| 平台 | 安装包 | 大小 | 打开前须知 |
| --- | --- | --- | --- |
| macOS 12+（Apple 芯片） | [ducklocal-macos-arm64.dmg](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-macos-arm64.dmg) | 35 MB | 已经过 Apple 签名和公证。包含 Quick Look 预览 |
| Windows 10+（x86_64） | [ducklocal-windows-x86_64.zip](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-windows-x86_64.zip) | 30 MB | 暂未进行代码签名。SmartScreen 提示“Windows 已保护你的电脑”时，点**更多信息**，再点**仍要运行** |
| Linux（x86_64） | [ducklocal-linux-x86_64.tar.gz](https://github.com/JetSquirrel/DuckLocal/releases/latest/download/ducklocal-linux-x86_64.tar.gz) | 41 MB | 需要 glibc 2.35 或更新（Ubuntu 22.04、Debian 12、Fedora 36 及以上），以及支持 Vulkan 的显卡驱动 |

每个文件的 SHA-256 都显示在 [Release 页面](https://github.com/JetSquirrel/DuckLocal/releases/latest)上，那里的发布说明也写明了改动。DuckLocal 只在你要求时检查新版本（也可以打开启动时检查），安装前会核对下载包的大小和 SHA-256。

## 打开数据

```bash
ducklocal ./logs/             # 递归打开文件夹下的所有数据文件
ducklocal ./billing.parquet   # 单个文件
ducklocal './data/*.csv'      # 通配符
ducklocal warehouse.duckdb    # 或已有的 DuckDB 数据库
```

也可以把文件拖进窗口，或者用文件对话框选择。工作区会被记住，下次启动直接恢复。

想看上面截图里的仪表盘，在仓库目录里运行：

```bash
ducklocal examples/orders_dashboard/dashboard.dash
```

## 功能

<table>
<tr>
<td width="50%" valign="top">

### ⌨️ SQL 编辑器
- 按 DuckDB 的读法高亮 SQL：双引号里的是名称，不当作字符串；FROM 开头的查询也会着色
- 自动补全、格式化、多个标签页
- `Cmd+Enter` / `Ctrl+Enter` 运行光标所在的语句，加上 `Shift` 运行全部
- 实时预览（默认关闭，点眼睛按钮开启）：边写边显示前几行结果，只运行读取本机数据的查询
- 报错时在 DuckDB 指出的位置画下划线，常见失误（比如用双引号写字符串）会附一条提示
- 结果旁的“计划”标签把执行计划（`EXPLAIN`）画成树状图，也可以运行查询并测量耗时（`EXPLAIN ANALYZE`），找出慢的算子

</td>
<td width="50%" valign="top">

### 📓 笔记本
- 一个 `.sql` 文件，用 `-- %%` 标记分隔 SQL、Markdown、Plot 和 Dash 单元格
- 每个 SQL 单元格有自己的结果，Plot 单元格把结果画成图，Dash 单元格里可以写整段 `.dash` 仪表盘（支持点击联动筛选）
- 修改或重新运行一个单元格后，下面读取它所建表的结果会标为已过期，点一下就只重新运行这些单元格
- 可以导出为 HTML、不含 SQL 的报告、Jupyter 笔记本或 Markdown
- 保存过的笔记本重新打开时，上次的结果还在，并说明是否仍然有效
- 也支持 Jupyter 快捷键：按 Esc 后，<kbd>A</kbd> 或 <kbd>B</kbd> 添加单元格

</td>
</tr>
<tr>
<td valign="top">

### 🔍 数据探索
- 工作区把不同任务分开：每个都有自己的标签页、打开的数据和查询历史。用标题栏的图层按钮新建和切换
- 一个侧栏放下数据和工作（仪表盘、笔记本、语义模型）：浏览表和列、一键生成 `SELECT`、修改列类型
- “概览”标签页：每一列的空值、不同值、范围和分布。打开“列统计”，点哪一列，表格旁边就显示哪一列的统计
- 查询历史按标签页连成一条线：点一次运行就回到它的结果，结果已经不在时填回 SQL

</td>
<td valign="top">

### 🧮 查询结果
- 结果表格：筛选、复制、导出 CSV/Parquet、内置图表
- 像电子表格那样拖选、⇧ 点击或用行号选中多个单元格：直接看到合计、平均、最小和最大值
- 复制后可贴进表格软件，也可复制成 CSV、Markdown、`INSERT` 或 `IN` 列表
- 右键一个值，只看它或排除它，再把筛选结果转成带同样 `WHERE` 的查询
- 不用重新运行就能翻回查询标签页之前的结果，需要留着的可以固定

</td>
</tr>
<tr>
<td valign="top">

### 📊 仪表盘
- 折线、柱状、堆叠柱状、面积、散点、饼图、热力图、直方图、地图、时间线
- 表格、带注释和色调的指标卡、文字面板
- 交叉筛选，也可以直接输入筛选条件：`last 30 days`、`>= 10 and < 100`
- 查询可以按名称向语义模型要指标，还能根据你的表生成一份初始模型
- 图表可以在仪表盘和笔记本之间移动
- 数字可按金额、百分比或固定小数位显示（`"usd"`、`"pct1"`、`"num2"`）

</td>
<td valign="top">

### 🧩 数据库和扩展
- 在已打开的数据库旁附加更多 DuckDB 或 SQLite 数据库
- 在侧栏的扩展页安装、加载和更新扩展，包括 `mssql`（SQL Server）等社区扩展。加载过的扩展，之后每次打开数据库都会自动加载。未签名的扩展（例如自己编译的）需要先允许才能加载
- 通过 httpfs 支持 S3（凭据只在当前会话有效）
- Amazon Athena（实验性）：连接工作组后，可以把查询标签页放到那边运行，费用由 AWS 收取
- 数据库文件打不开时会说明原因：需要更新版本的 DuckDB、存储格式过旧，或者文件其实是 SQLite

</td>
</tr>
<tr>
<td valign="top">

### 🍎 融入 macOS
- 在访达里双击 Parquet 和 DuckDB 文件即可打开
- 按空格用快速查看（Quick Look）预览 Parquet、DuckDB、CSV、TSV 和 JSON Lines

</td>
<td valign="top">

### 🎨 用着顺手
- 明暗主题
- 四档界面大小
- 中英文界面

</td>
</tr>
</table>

## 键盘快捷键

| 操作 | macOS | Windows 和 Linux |
| --- | --- | --- |
| 运行光标所在的语句，或选中的部分 | <kbd>⌘</kbd> <kbd>↵</kbd> | <kbd>Ctrl</kbd> <kbd>Enter</kbd> |
| 运行全部语句，或笔记本的全部单元格 | <kbd>⇧</kbd> <kbd>⌘</kbd> <kbd>↵</kbd> | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>Enter</kbd> |
| 停止正在运行的查询 | <kbd>⌘</kbd> <kbd>.</kbd> | <kbd>Ctrl</kbd> <kbd>.</kbd> |
| 打开数据 | <kbd>⌘</kbd> <kbd>O</kbd> | <kbd>Ctrl</kbd> <kbd>O</kbd> |
| 新建 / 关闭查询标签页 | <kbd>⌘</kbd> <kbd>T</kbd> / <kbd>⌘</kbd> <kbd>W</kbd> | <kbd>Ctrl</kbd> <kbd>T</kbd> / <kbd>Ctrl</kbd> <kbd>W</kbd> |
| 把标签页存为 `.sql`，或保存笔记本、仪表盘 | <kbd>⌘</kbd> <kbd>S</kbd> | <kbd>Ctrl</kbd> <kbd>S</kbd> |

<details>
<summary><b>更多快捷键，以及笔记本的按键</b></summary>

<br>

| 操作 | macOS | Windows 和 Linux |
| --- | --- | --- |
| 采用选中的补全 | <kbd>Tab</kbd> 或 <kbd>↵</kbd> | <kbd>Tab</kbd> 或 <kbd>Enter</kbd> |
| 在光标处显示补全 | <kbd>⌃</kbd> <kbd>Space</kbd> | <kbd>Ctrl</kbd> <kbd>Space</kbd> |
| 开启或关闭实时预览 | <kbd>⇧</kbd> <kbd>⌘</kbd> <kbd>L</kbd> | <kbd>Ctrl</kbd> <kbd>Shift</kbd> <kbd>L</kbd> |
| 切到第 1–8 个或最后一个标签页 | <kbd>⌘</kbd> <kbd>1</kbd> … <kbd>⌘</kbd> <kbd>9</kbd> | <kbd>Ctrl</kbd> <kbd>1</kbd> … <kbd>Ctrl</kbd> <kbd>9</kbd> |
| 隐藏或显示侧栏 | <kbd>⌘</kbd> <kbd>B</kbd> | <kbd>Ctrl</kbd> <kbd>B</kbd> |
| 放大 / 缩小 / 恢复界面大小 | <kbd>⌘</kbd> <kbd>+</kbd> / <kbd>⌘</kbd> <kbd>−</kbd> / <kbd>⌘</kbd> <kbd>0</kbd> | <kbd>Ctrl</kbd> <kbd>+</kbd> / <kbd>Ctrl</kbd> <kbd>−</kbd> / <kbd>Ctrl</kbd> <kbd>0</kbd> |

在笔记本里，按 <kbd>Esc</kbd> 离开单元格的编辑器，进入 Jupyter 式的命令模式，这时单个按键作用于选中的单元格：

| 在笔记本里 | 按键 |
| --- | --- |
| 在上方 / 下方添加 SQL 单元格 | <kbd>Esc</kbd>，再按 <kbd>A</kbd> / <kbd>B</kbd> |
| 编辑选中的单元格 | <kbd>Enter</kbd> |
| 选中上一个 / 下一个单元格 | <kbd>↑</kbd> / <kbd>↓</kbd>，或 <kbd>K</kbd> / <kbd>J</kbd> |
| 运行单元格并跳到下一个 | <kbd>⇧</kbd> <kbd>↵</kbd> |
| 运行单元格并在下方新建 SQL 单元格 | <kbd>⌥</kbd> <kbd>↵</kbd>（Windows 和 Linux 上是 <kbd>Alt</kbd> <kbd>Enter</kbd>） |

</details>

菜单栏列出了所有命令及其快捷键。编辑相关的按键见 [SQL 编辑器指南](https://ducklocal.app/docs/zh/sql-editor#键盘快捷键)，笔记本的按键见[笔记本指南](https://ducklocal.app/docs/zh/notebooks#keys)。

## 为 AI Agent 而建

同一个二进制可以无窗口运行并输出结构化 JSON。AI agent 不用打开界面就能探索数据，再把结果显示到你的窗口里：

```bash
# 探索
ducklocal schema ./data/                                  # 列出可查询的内容及列
ducklocal query --sql "SELECT * FROM 'sales.csv'" --limit 20
ducklocal project check                                   # 这个分析文件夹能不能在这里用，不能的话原因是什么

# 校验
ducklocal check dashboard.dash                            # 校验仪表盘文件
ducklocal check dashboard.dash --pick channel=Online --preview   # 校验另一种筛选下的视图，并显示每个查询的前几行
ducklocal notebook run analysis.sql --format md           # 运行笔记本的单元格，输出报告
ducklocal notebook cells analysis.sql                     # 每个单元格上次运行的情况，以及之后变了什么

# 交接
ducklocal propose dashboard.dash --from new.dash          # 提出修改，交给人审阅
ducklocal open --run --sql "SELECT ..."                   # 把结果交给正在运行的窗口
ducklocal open --state                                    # 读取窗口当前显示的内容
```

- **[完整排查示例](examples/cloudtrail_investigation/README.md)**（英文）：从第一条查询到审阅过的仪表盘，走完一次虚构的 CloudTrail 安全事件。
- **[官方 agent 技能](skills/ducklocal/SKILL.md)**：教 AI 先查 schema，再做 SQL 分析和格式转换。复制到你的项目即可：

  ```bash
  mkdir -p /path/to/your-project/.claude/skills
  cp -R skills/ducklocal /path/to/your-project/.claude/skills/
  ```

- **默认安全**：数据库文件默认只读，写入要加 `--read-write`。不是你自己写的 SQL，用 `query --restricted --allow-read PATH` 运行；不是你自己写的仪表盘，用 `check --restricted --allow-read PATH` 校验。受限模式下，DuckDB 会拒绝访问其他文件、网络、扩展，也不允许写入。它不是操作系统级别的沙箱，具体限制见[它管什么、不管什么](docs/agent-security.md)（英文）。

全部命令和参数见 [CLI 指南](https://ducklocal.app/docs/zh/cli)。agent 怎样和窗口保持同步，见[交接约定](docs/agent-handoff.md)（英文）。

## 隐私

<img src="assets/intro.png" alt="文件和 DuckDB 数据库流入你电脑上的 DuckLocal，变成表格和图表" width="100%">

数据只留在你的电脑上。DuckLocal 只在用到以下可选功能时才会联网：

- 地图图表的 OpenStreetMap 底图（“视图 → 在线底图”，默认关闭）
- 检查更新：有新版本时从 dl.ducklocal.app 下载，重启后安装（点击状态栏里的版本号，或打开“DuckLocal → 启动时检查更新”，默认关闭）
- 你主动配置的 S3
- Amazon Athena（实验性）：连接工作组并在上面运行查询时，SQL 会发给 AWS，由 AWS 计费
- 你安装的扩展
- SQL 里写明的远程地址

没有任何遥测。[Network and privacy](docs/network-and-privacy.md)（英文）列出了所有联网途径和验证方法。

## 文档

完整指南见 **[ducklocal.app/docs](https://ducklocal.app/docs/zh/)**，共十种语言（源码：[JetSquirrel/ducklocal-site](https://github.com/JetSquirrel/ducklocal-site)）。

| 从这里开始 | 接下来 |
| --- | --- |
| [快速上手](https://ducklocal.app/docs/zh/getting-started)：安装并跑第一条查询 | [SQL 编辑器](https://ducklocal.app/docs/zh/sql-editor)：标签页、自动补全、EXPLAIN 和性能分析 |
| [10 分钟教程](https://ducklocal.app/docs/zh/tutorial)：从一个 CSV 到一个仪表盘 | [笔记本](https://ducklocal.app/docs/zh/notebooks)：SQL、说明、图表和仪表盘放在一个 `.sql` 文件里 |
| [数据源](https://ducklocal.app/docs/zh/data-sources)：文件、文件夹、数据库和 S3 | [仪表盘](https://ducklocal.app/docs/zh/dashboards)：`.dash` 格式 |
| [问题排查](https://ducklocal.app/docs/zh/troubleshooting)：打不开的时候 | [CLI 和 agent 技能](https://ducklocal.app/docs/zh/cli)：所有命令和选项 |

## 开发

```bash
cargo run                     # 启动空工作区
cargo run -- ./data/logs/     # 或直接打开数据
./scripts/bundle.sh           # 生成 target/release/DuckLocal.app（未签名）
```

发布构建支持 macOS 12+（Apple 芯片）、Linux x86_64 和 Windows x86_64；`scripts/package-macos.sh` 生成签名并公证的 dmg。详见[开发文档](https://ducklocal.app/docs/zh/development)。

<details>
<summary><b>Windows 说明</b></summary>

```powershell
cargo build --release --locked
python scripts/check-windows.py target/release/ducklocal.exe
```

可执行文件打开 GUI 时不会弹出控制台窗口，资源管理器和任务栏显示内嵌的鸭子图标。CLI 命令会连接调用方的控制台，重定向的 stdin/stdout/stderr 和 LSP 管道照常可用。在 PowerShell 里需要等待命令结束或拿到退出码时，用 `Start-Process -Wait -PassThru`；要捕获 JSON 就用管道，例如 `./ducklocal.exe query --sql "SELECT 42" | Out-String`。

想要更小的可执行文件，可以用 `cargo build --profile compact --locked` 构建，输出在 `target/compact/ducklocal.exe`。这个配置让 Rust 代码按体积优化，DuckDB 的 C++ 引擎仍用 `opt-level=3`；两种配置都保留 LTO 和符号剥离。默认 release 构建仍以速度优先，实际大小和速度请在目标机器上比较。

重新生成仓库里的 Windows 图标：安装 Pillow 后运行 `python scripts/make-icons.py --windows`。正常构建不需要 Python 或 Pillow；MSVC 构建需要 Visual Studio C++ 工具和 Windows SDK。

性能探针：`cargo test --release perf_g_ -- --nocapture --test-threads=1` 比较分类图表的内存分配，`perf_h_` 比较长文本的列宽自适应；输出包含基线和优化后的耗时、分配次数和字节数。

</details>

## 反馈

欢迎在 [GitHub Issues](https://github.com/JetSquirrel/DuckLocal/issues) 报告问题或提建议。文件打不开时，请附上状态栏里的 DuckLocal 版本号、你的系统，以及显示的错误信息。

## 基于这些项目

| 项目 | 用途 |
| --- | --- |
| [DuckDB](https://duckdb.org/)，通过 [duckdb-rs](https://github.com/duckdb/duckdb-rs) | SQL 引擎、文件读取和扩展 |
| [gpui-kit](https://crates.io/crates/gpui-kit) | 用 GPUI 绘制的原生界面，以及 DuckLocal 高亮所基于的 SQL 语法 |
| [calamine](https://github.com/tafia/calamine) | 读取 Excel 和 OpenDocument 表格 |
| [sqlformat](https://crates.io/crates/sqlformat) | SQL 格式化 |
| [OpenStreetMap](https://www.openstreetmap.org/copyright) | 地图图表的可选底图 |

## 开源协议

[Apache-2.0](LICENSE) · Copyright © 2026 JetSquirrel
