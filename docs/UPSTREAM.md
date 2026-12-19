# Windows v0.2.0 移植记录

本次从 Windows [v0.1.8](https://github.com/FHfanshu/Pulse-Windows/releases/tag/v0.1.8) 出发，直接核对 [qunqin24/Pulse 的更新记录](https://github.com/qunqin24/Pulse/blob/685ecb72aad507eaba49fee84884c89985f5469c/CHANGELOG.md)、Swift 实现和测试。对照的 [v1.22.1](https://github.com/qunqin24/Pulse/releases/tag/v1.22.1) 提交为 `3767d955c00d528dcd07bffefb98f3a95d83b5b4`，原仓库当时的 main 为 `685ecb72aad507eaba49fee84884c89985f5469c`。Windows 使用独立版本号。

## 功能对照

| 上游版本 | Windows 端可用的变化 |
| --- | --- |
| 1.9–1.11 | 浅色面板、日志归档、历史口径、Qoder 积分拆分和到期批次、俄语、代理模式、截图隐藏、无套餐与登录更新时的缓存处理。 |
| 1.12.x | 接入 16 个服务状态页映射、API 估算货币、连接诊断、本地 agy、MiniMax 两个站点、分段进度条、可关闭吸附、日期范围、日报周报、Grok Build 周限额与企业额度、DimAgent 和通知测试。 |
| 1.13–1.15 | 本地扩展的 PNG 图标和自定义指标、Open Design、活动环、Claude Code 产品占比、Kimi Code 月度额度与 Copilot 已发放请求量。 |
| 1.16.x | 按账号定制卡片和名称、Copilot 数值、模型四项趋势、Codex 上一步速度、Antigravity 新版额度与关闭的对话。已启用的窗口启动器会检查最新读数和允许时段。 |
| 1.17 | TrustedRouter、SiliconFlow 国际与中国站、Tripo、WorkBuddy、Helmcode。增加 Codex 每周重置与重置券到期提醒、压缩归档会话、超额可用状态和默认收起的连接诊断。 |
| 1.18–1.19.x | 自定义价格、来源选择、Antigravity 分组额度推算、Devin 价格、WorkBuddy 桌面与企业额度、Claude 产品占比、服务状态折叠、Grok Build 与 Gemini CLI 名称。保留 Cursor 原有账号 ID。 |
| 1.20 | 额度曲线可选本轮周期、24 小时或 7 天，支持鼠标读数和方向键。凭据变更清理旧读数、曲线和关联推算。 |
| 1.21.1–1.22.1 | Meshy、Orca、T3 Code、OpenClaw、TriliumNext 会话发现，支持手动添加 ACP 会话目录和 Paperclip 的 acpx 目录。复用未变化的 OpenCode 与 Kilo 消息，增量读取 Codex 和 Claude 长日志。设置页取消无效的浏览器探测。 |

## Windows 选择

- 悬浮栏和托盘优先显示 5 小时限额，也可以固定到其他限额。详细卡片默认开启，主力模型按今天和前六个本地自然日的 Token 数排名。图表仍覆盖 31 天。
- Magpie 支持本机、来自本机缓存的远端账号、直接添加的远程网关三种使用方式。只读已缓存额度。网关密钥由当前用户的 Windows DPAPI 加密并与地址绑定，远端建议使用 HTTPS。
- 运行 `pulse.exe --json` 只读本机已有缓存，过期额度不参与展示。命令行回顾沿用 Windows 的回顾 JSON，开启隐藏项目后使用编号代替项目名。
- Windows 继续使用原生标题栏、托盘、亚克力背景、品牌图标和 Tauri 更新器。保留 ChatGPT 图标代表 Codex。macOS 刘海、Raycast、SwiftUI 动效、机器人头像及水滴式吸附没有移植。
- 账号目录按 Windows 版提供的 31 个内置来源维护，未覆盖上游全部服务。服务状态也只为有映射的服务显示。部分网页服务需粘贴会话，DeepSeek 与 OpenCode 使用 Pulse 的 WebView2 登录窗口。暂不直接读取 Chrome 或 Edge 的个人浏览器配置文件。
- 诊断中的服务器回复仅覆盖已接入的 HTTP 读取路径。只在进程内保留当前检查的脱敏摘要，不保存头部、查询参数或完整 URL。非 JSON 和过大内容会隐藏，服务端数据仍可能包含个人信息。
- 更换显示货币只影响估算金额。代理策略适用于 Pulse 发起的网络请求，第三方桌面应用及其登录窗口遵循各自的设置。只允许代理连接且无可用代理时，Pulse 会停用对应的外部请求。当前更新器不支持 SOCKS 代理。

<a id="extensions"></a>
## 本地扩展

打开「管理扩展」并在文件资源管理器中查看目录。每个扩展在 `%APPDATA%\Pulse\Extensions` 下占一个子文件夹，里面放 `pulse-extension.json`、本地 Windows 可执行文件和可选的 PNG 图标。程序和清单需保存在同一扩展目录内。示例清单如下。

```json
{
  "schemaVersion": 1,
  "id": "team-quota",
  "name": "Team quota",
  "executable": "quota.exe",
  "timeoutSeconds": 20,
  "icon": "quota.png"
}
```

程序无参数运行，通过标准输出返回一份符合[上游扩展协议](https://github.com/qunqin24/Pulse/blob/v1.22.1/Docs/extensions.md)的 JSON，最多 256 KiB。例如：

```json
{"schemaVersion":1,"limits":[{"id":"month","label":"Monthly requests","used":42,"limit":100}]}
```

点击「重新查找」后在该扩展的设置中启用面板显示。仅启用可信程序，扩展拥有当前 Windows 用户的文件和网络访问权限。Pulse 不向它提供保存的服务商凭据。更换可执行文件或路径后重新扫描、核对并启用。关闭开关会撤销该扩展的运行授权。

## 复核

```powershell
npm ci
npm run build
cargo test --workspace --all-targets --locked
node --test scripts/check-rhythm.mjs ui/src/recap/recap.test.mjs
node scripts/check-native-shapes.mjs
node --experimental-transform-types scripts/check-berth.mjs
node scripts/check-upstream.mjs
node scripts/check-card-motion.mjs fixed
npm run tauri build -- --target x86_64-pc-windows-msvc -- --locked
node scripts/check-cli.mjs
```

两项浏览器测试使用 Playwright 和模拟 IPC，动画测试还需要 Playwright 的 FFmpeg。可通过 `PULSE_PLAYWRIGHT_MODULE` 和 `PULSE_CHROMIUM_EXECUTABLE` 指向本机安装。只在自己有权访问的网关中验证真实的 Remote Magpie 登录。服务端回包测试不能代替真实登录或跨设备验证。
