# 鸳鸯 · 发布素材

## 首屏

**工作区在本地，SQL 在哪里跑，由你选。**

先用本机 DuckDB 核对一天的订单，再让 Amazon Athena 汇总全年。结果回到同一个窗口，带上这次查询的执行位置和 ID。

按钮用「查看实验功能条件」，链接到 [FAQ](FAQ.md)。配图用[四层架构图](architecture.svg)。截图应保留运行按钮和结果标记，使用测试工作组，隐藏真实账号与执行 ID。

## 社区预告

从一天的订单查到一整年，你会在哪一步换工具？DuckLocal 0.8.0「鸳鸯」正在试验另一种做法。在「运行」旁选本机或 Athena，继续用手边的编辑器写 SQL。我们想了解，你最希望先确认的是数据能否访问、查询费用，还是这条 SQL 会在哪里运行？

## 30 秒宣传片提案

| 秒 | 计划画面 | 旁白 |
|---|---|---|
| 00–04 | 新侧栏展开「数据」，切到订单查询 | 昨天，各地区有多少订单？ |
| 04–09 | 选择本机，显示一天的分组结果 | 先用电脑查一天，核对一下。 |
| 09–14 | 日期改为全年，编辑器保持原位 | 想看一整年的变化呢？ |
| 14–20 | 选择已连接的 Athena 工作组，停在首次确认框 | 选好工作组，确认把 SQL 发到云端。 |
| 20–26 | 结果返回，高亮执行位置及脱敏 ID | 结果回到这里，在哪儿跑的，也看得见。 |
| 26–30 | 四层架构图收尾，标注 Athena 实验功能 | DuckLocal 鸳鸯。工作区留在本地。 |

上线前用真实测试工作组补录。未验证前只能标作概念演示。剪掉等待时间时加转场，不暗示全年查询瞬时完成。旧片仅作节奏参考。

## 拍摄用 SQL

使用双方均可访问的合成订单数据，替换示意地址。字段 order_date 为 DATE，每行一笔订单。先在本机和云端分别运行相同的一天并核对结果，再将起始日期改成 2025-01-01。查询未在 AWS 上执行。

```sql
SELECT order_date, region, count(*) AS orders
FROM read_parquet('s3://example-bucket/orders/2025/*.parquet')
WHERE order_date >= DATE '2025-12-31' AND order_date < DATE '2026-01-01'
GROUP BY order_date, region
ORDER BY order_date, region;
```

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
