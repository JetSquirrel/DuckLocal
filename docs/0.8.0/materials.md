# DuckLocal 0.8.0 · 发布素材

## 首屏

**工作区在本地，SQL 在哪里跑，由你选。**

先用本机 DuckDB 对着一小时日志调通 SQL，再让 Amazon Athena 扫描过去三十天。结果回到同一个窗口，带上这次查询的执行位置和 ID。

按钮用「查看实验功能条件」，链接到 [FAQ](FAQ.md)。配图用[四层架构图](architecture.svg)。截图应保留运行按钮和结果标记，使用测试工作组，隐藏真实账号与执行 ID。

## 社区预告

从本机拿一小时日志调通 SQL，到放开范围扫过去三十天，你会在哪一步换工具？DuckLocal 0.8.0 正在试验另一种做法。在「运行」旁选本机或 Athena，继续用手边的编辑器写 SQL。我们想了解，你最希望先确认的是数据能否访问、查询费用，还是这条 SQL 会在哪里运行？

## 30 秒宣传片提案

| 秒 | 计划画面 | 旁白 |
|---|---|---|
| 00–04 | 新侧栏展开「数据」，打开 S3 网关日志查询 | 哪个接口变慢了，从哪天开始的？ |
| 04–09 | 选择本机，对着单小时日志跑出 P95 分组结果 | 先在本机查一小时日志，把过滤和口径调对。 |
| 09–14 | 路径放开到过去三十天，编辑器保持原位 | 口径对了，要拉过去三十天呢？ |
| 14–20 | 选择已连接的 Athena 工作组，停在首次确认框 | 选好工作组，确认把 SQL 发到云端。 |
| 20–26 | 结果返回，高亮执行位置及脱敏 ID | 结果回到这里，在哪儿跑的，也看得见。 |
| 26–30 | 四层架构图收尾，标注 Athena 实验功能 | DuckLocal 0.8.0。工作区留在本地。 |

使用真实测试工作组录制，注意隐藏账号与执行 ID。剪掉等待时间时加转场，不暗示全量查询瞬时完成。旧片仅作节奏参考。

## 拍摄用 SQL

直接使用公开、免凭据的 AWS S3 Web 访问日志数据集（ClickBench `athena_partitioned`，位于 `eu-central-1`，共 100 个分片 `hits_0.parquet`–`hits_99.parquet`，总计 1 亿行 / 约 14 GB）。字段 `EventTime` 为 Unix 秒级时间戳，`RegionID` 为地区编号，`ResponseEndTiming` 为响应结束耗时（毫秒）。本机侧已通过 DuckLocal 实测匿名直连 `s3://`，Athena 远端执行亦已在真实 AWS 工作组验证；拍摄前在测试工作组上核对同一分片的两端结果，再将 `hits_0.parquet` 放开到多分片（如 `hits_[0-2].parquet` 或全量 `hits_*.parquet`）。

```sql
SELECT
  date_trunc('day', to_timestamp(EventTime))::DATE AS day,
  RegionID,
  count(*) AS requests,
  round(quantile_cont(ResponseEndTiming, 0.95), 1) AS p95_ms
FROM read_parquet('s3://clickhouse-public-datasets/hits_compatible/athena_partitioned/hits_0.parquet')
WHERE ResponseEndTiming > 0
GROUP BY day, RegionID
HAVING count(*) >= 1000
ORDER BY p95_ms DESC
LIMIT 5;
```

本机单分片（`hits_0.parquet`，100 万行）实测前 3 行：`2013-07-15` 区域 `15762`（1,054 次，P95 `6317.8` ms）、`23`（1,194 次，P95 `5210.4` ms）、`54`（1,220 次，P95 `4348.6` ms）；放开至 `hits_[0-2].parquet`（300 万行）后，区域 `15762` 变为 1,159 次、P95 `7300.0` ms。首次在本机查 `s3://` 前需确保已安装 `httpfs` 扩展。

以下 CloudTrail 样例只展示本地文件关联，独立于宣传片主线。

## 离线演示

进入本目录下的 demo，运行以下命令。也可以把 SQL 中两个相对路径换成本机绝对路径，在 DuckLocal 编辑器执行。

```powershell
duckdb -csv :memory: ".read investigate.sql"
```

[合成日志](demo/events.json.gz) · [本地发布表](demo/releases.csv) · [查询](demo/investigate.sql)

| 发布 | 函数 | 事件 | UTC | 错误 |
|---|---|---|---|---|
| R42 | checkout | demo-3 | 2026-12-10 09:02:13 | ResourceConflictException |

讲解时先显示全部事件，再执行查询。09:01 的错误属于 catalog，09:05 的错误正好落在窗口结束边界。时间区间含起点、不含终点。去掉最后的错误过滤条件，可看到 09:04:01 的无错误记录。样例简化了字段，按 UTC 解析，仅供演示。不能直接套用到所有实际日志。
