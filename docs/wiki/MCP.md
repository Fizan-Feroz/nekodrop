# AI 助手 · MCP

简体中文 · [English](MCP-en)

用一句话开始：“我的 iPhone 搜不到电脑。先检查运行状态，对照 Wiki 告诉我下一步怎么试。”

## 连接

1. 安装时勾选 **AI 助手 (MCP)**。打开 nekodrop，选左侧闪电图标，开启 **启用 MCP 服务**。
2. 选 **配置提示词 → 复制**，粘贴给 Codex、Claude Code 等支持本地 MCP 的客户端。手动配置时用 **MCP 配置 → 复制**，将 nekodrop 这一项合并到已有服务器列表。
3. 让客户端调用 `overview`，核对版本、服务状态和可见设备数量。若客户端尚未刷新服务器列表，重启该客户端。

Codex 的 TOML 示例（以页面生成的实际路径为准）：

```toml
[mcp_servers.nekodrop]
command = 'C:\Program Files\nekodrop\nekodrop-mcp.exe'
args = ["--stdio"]
```

每次启动默认关闭。开启后为只读；**允许写入**生效 30 分钟，关闭可立即撤权。**允许网卡调优**在开启写入后单独选择。页面显示本次调用与修改次数。重新运行安装程序并取消勾选 AI 助手可以移除组件。

## 排查与修复

- `diagnose` 汇总协议、服务、无线电和匿名传输阶段。用 `wiki_search` 查找中英文小节，通过 `nekodrop://wiki/页面名` 阅读对应的随版本发布的离线文档。
- `repair_discovery` 让系统服务重试唤醒无线电；再看 `overview`，检查发现和收发。用 `set_speed_display` 开关传输速度显示，`undo` 恢复上一次显示设置。
- `workflow` 或 MCP Prompts 提供 `fix-nekodrop`、`add-wifi-card`、`wifi-card-adapter`、`throughput`、`field-testing` 和 `report-regression`。在源码目录中，支持委派的客户端可把网卡适配交给同名 Agent。

## 传输测试

从页面复制相应提示词，在同一客户端连接内用 `test_begin` 标记起点，完成一轮后调用 `test_results`。每轮只测一对设备。

| 测试 | 操作 | 核对 |
| --- | --- | --- |
| 双端对测 · peer | 两台电脑分别开始测量，用同一文件来回各发一次 | 对照两端协议、方向、字节数和完成事件，用 Get-FileHash 比较 SHA-256 |
| 手机或其他终端 · phone | 用手机发到电脑，再发回手机 | 电脑读取本机事件，用户在对端确认文件能打开、内容一致 |

## 网卡调优

1. 用 `profile_export` 保存网卡、模式和当前参数。保持对端、方向、文件大小、距离不变，先做至少三轮基线测试。
2. 查看 `overview` 里的 supportedOptions、lost_windows 和当前值。空闲时用 `trial_start` 提交一个参数及其基线值。可选项依网卡而定：highThroughput、coexPlan、dataPlaneAccel。
3. 等 radioTrial 显示目标值且无线电恢复工作，再做相同测试。AirDrop 样本按方向记录 MiB/s；`compare_runs` 比较两组样本的中位数。事件不完整则重新采样。
4. `trial_stop` 可提前结束。服务在 120 秒后自动恢复，下一轮间隔 120 秒。选择稳定且更快的配置，在 **网卡与高级** 中保存。

## 反馈与修复 PR

用 `audit` 查看本次会话最近 32 条写入请求及结果。调用 `prepare_feedback` 生成反馈草稿，让客户端加载 `report-regression`，用已连接的 GitHub MCP 或 gh 搜索已有 Issue，整理版本、网卡、复现步骤和诊断摘要。确认引入问题的提交后，对照 GitHub 返回的合并 SHA 和作者字段，用 `pr_reference` 关联原 PR 并 @ 该 PR 作者。修复 PR 附修复前后的测试结果。预览正文和附件后再提交。

本地桥接使用标准输入输出和 Windows 命名管道。诊断摘要包含网卡型号、协议、阶段和计数，文件名、路径、SSID、账号及密钥留在本机。客户端使用云模型时，返回的数据随客户端的会话发送。
