# DuckLocal 0.8.0 · 从用户问题倒推发布条件

[新闻稿](press-release.md) · [架构图](architecture.svg) · [演示脚本](materials.md)

## 用户问答

**已经能读 S3，为什么还要接入 Athena？**

此前，S3 决定数据存在哪里，本机 DuckDB 负责执行 SQL。现在你还可以选择把 SQL 交给能访问这些数据的 Athena 工作组。比如，先在本机对着一个小时的 S3 网关日志调好字段解析和过滤口径，确认无误后再把范围放开到过去三十天，留在原来的编辑器中换一个执行位置跑全量。速度和费用取决于实际负载。

**怎么知道下一次查询会在哪里跑？**

发行版已默认启用 Athena 支持，可从打开菜单连接 `athena://区域/工作组`。连接后，「运行」旁出现目标选择器。首次向该地址发送查询前会请求确认。远程结果标明执行位置和执行 ID。需要 EXPLAIN 或 Profile 时切回本机。

**切换后，本地文件、临时表和业务定义会自动同步吗？**

不会。DuckLocal 按原文提交 SQL，工作组必须能独立解析查询、访问所引用的数据。不要把本机路径、仅存在于本机的视图或临时表直接带到远端。SQL 中的字面值也会发送到 AWS。远程结果返回本机查看。

**哪些 AWS 配置能用？**

当前实现检查工作组是否采用 DuckDB 引擎，结果流要求 Athena 托管查询结果。按需从环境、配置文件静态密钥或 credential_process 获取凭据。DuckLocal 不自带 SSO 登录和角色切换界面。S3 浏览器与 Athena 的凭据路径分开，能浏览某个桶不保证工作组能查询它。

**怎样把结果交给同事？**

笔记本导出 HTML 可保留代码，HTML 报告可隐藏代码，也可选择 Jupyter 或 Markdown。导出使用已有结果。分享前检查表格、错误信息和图表里的数据。此功能独立于 SQL 编辑器的执行位置切换。

## 内部发布判断

**首批用户是谁？** 已经在本机用 DuckDB 分析 S3 数据，同时有可用 Athena 工作组的分析师。让试用者演示最近一次从抽样走到全量的过程，记录复制 SQL、重新配置数据源和确认执行位置各花多少时间。

**什么算成功？** 建议让 5 位试用者在无提示下完成单小时抽样查询、放开范围并切换工作组、复查执行 ID 和切回本机。目标是至少 4 人完成全程，所有人都能在发送前指出 SQL 去向。记录真实耗时和费用，再决定是否宣传性能优势。

**什么会影响发布？** 自 `v0.8.0`/`v0.8.1` 起，`athena` 已作为默认 Cargo 功能包含在发行版中，并已在真实 AWS Athena 工作组完成联调验证（涵盖取消首次发送、权限不足、凭据处理、结果读取与切回本机）。发布前仍需核对两端在相同时间范围的结果，并确保演示视频/截图脱敏真实账号与执行 ID。

**四层如何分工？** 工作区保存和呈现分析，Context 组织分析目标、语义模型和目录，Compute 负责执行查询，Storage 负责数据源访问及持久化。图中连线描述用户可用的数据路径，不能据此推断任意数据源与执行目标都能直接组合。

## 依据

- [架构决策](../adr/0001-separate-workspace-resources-from-execution-targets.md)、[四层拆分 #145](https://github.com/JetSquirrel/DuckLocal/pull/145)、[执行后端 #164](https://github.com/JetSquirrel/DuckLocal/pull/164)、[Athena #172](https://github.com/JetSquirrel/DuckLocal/pull/172)、[实现限制](../../src/compute/athena.rs)。
- [概览 #169](https://github.com/JetSquirrel/DuckLocal/pull/169)、[计划树 #170](https://github.com/JetSquirrel/DuckLocal/pull/170)、[侧栏 #171](https://github.com/JetSquirrel/DuckLocal/pull/171)、[语义模型 #173](https://github.com/JetSquirrel/DuckLocal/pull/173)、[仪表盘 #174](https://github.com/JetSquirrel/DuckLocal/pull/174)、[导出 #175](https://github.com/JetSquirrel/DuckLocal/pull/175)、[图表顺序 #178](https://github.com/JetSquirrel/DuckLocal/pull/178)。
- [AWS 预览公告](https://aws.amazon.com/about-aws/whats-new/2026/12/amazon-athena-now-powered-by-duckdb/)。
