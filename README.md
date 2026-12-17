<div align="center">
  <img src="docs/banner.svg" alt="鼠标电量 - Windows 托盘鼠标电量工具" width="100%">
</div>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011%20x64-0078D6?style=for-the-badge&logo=windows&logoColor=white" alt="Windows 10 / 11 x64">
  <img src="https://img.shields.io/badge/Rust-Native%20Win32-000000?style=for-the-badge&logo=rust&logoColor=white" alt="Rust Native Win32">
  <img src="https://img.shields.io/badge/%E5%B8%B8%E9%A9%BB%E5%86%85%E5%AD%98-~17%20MB-2d6cdf?style=for-the-badge" alt="常驻内存约 17 MB">
  <a href="https://github.com/LLL-404/mouse-battery-tray"><img src="https://img.shields.io/badge/GitHub-LLL--404%2Fmouse--battery--tray-181717?style=for-the-badge&logo=github&logoColor=white" alt="GitHub"></a>
</p>

<p align="center">
  <strong>显示无线鼠标电量</strong> · 常驻系统托盘 · 低电量提醒 · 蓝牙 / 2.4G 双通道
</p>

---

**鼠标电量（Mouse Battery Tray）** 是一个轻量的 Windows 托盘小工具，用于显示无线鼠标电量。主程序使用 **Rust + `windows` crate** 直接调用 Win32 API，单文件 exe 约 308 KB，常驻约 17 MB 工作集 / 5 MB 私有内存，空闲 CPU 接近 0；不依赖 .NET / WinForms，也不需要定时启动 PowerShell 子进程。

## ✨ 功能亮点

| 功能 | 说明 |
| --- | --- |
| **双通道采集** | 蓝牙鼠标走 WinRT `Windows.Devices.Power.Battery`；2.4G 接收器只读监听 vendor HID，并支持官方协议单帧主动查询 |
| **原生托盘图标** | 32×32 圆形电量环 + 居中数字；绿色（>50%）、黄色（21–50%）、红色（≤20%）；充电时显示橙色闪电 |
| **低电量提醒** | 电量 ≤20% 弹出一次气泡；充电或回升到 >25% 后重置 |
| **悬停提示** | Tooltip 列出全部上报电量的设备与数据来源 |
| **右键菜单** | 立即刷新、按需启动、说明、退出 |
| **按需启动** | 可选注册计划任务 `MouseBatteryTray`，由设备就绪事件拉起；设备消失 5 分钟后自动退出 |
| **轻量与可靠** | 单实例互斥；日志超过 1 MB 自动滚动；退出时统一清理托盘图标、窗口与 GDI 句柄 |

## 🎨 图标状态

<div align="center">
  <img src="docs/icon-states.svg" alt="托盘图标状态示意：100% 充电、82%、46%、14%、无数据" width="100%">
</div>

圆形进度环从 12 点方向顺时针填充；白底圆盘保证在深色 / 浅色任务栏上都清晰可辨。无数据时显示灰色 `?`，充电时右上角叠加橙色闪电。

## 🧭 工作原理

<div align="center">
  <img src="docs/architecture.svg" alt="鼠标电量数据流与架构示意" width="100%">
</div>

### 蓝牙通道（系统原生）

进程内直接调用 WinRT `Windows.Devices.Power.Battery`，列出所有上报电量的蓝牙设备，并过滤 ACPI 内置电池（设备 ID 含 `ACPI#` / `PNP0C0A`），避免把笔记本主电池误当成鼠标。

蓝牙鼠标切换到蓝牙模式后，Windows「设置 → 蓝牙和其他设备」中可见的电量会在这里原生显示。

### 2.4G 接收器通道（被动监听 + 主动查询）

只读监听以下接收器的 vendor HID 集合输入流，解析 `AA 30` / `F0 30` 电量帧（电量在 `buf+8`，充电状态在 `buf+9`）：

- `VID_A8A5&PID_2255`（YJX-CHIP，宏碁鼠标接收器，与 MCHOSE G7 同 VID/PID）
- `VID_A8A4&PID_2255`（同芯片家族另一只）
- `VID_1EA7&PID_0066`（前行者键鼠套装接收器）

除了被动监听，程序还会每 8 分钟或鼠标刚唤醒（收到 `F0` 事件帧后立即触发，3 秒冷却）向 A8A5 的 `FF01` 集合发送一次电量查询单帧：

```text
report id 0xF0 + 30 A5 0B 2E 01 01 01 00 00
```

该帧通过 `WriteFile` / 中断 OUT 端点发送，提取自 acer-OMR221 官方网页驱动源码中的 `getBatteryInfo()`。

> [!WARNING]
> **写入纪律**：程序唯一允许的写入操作是上面这帧官方协议电量查询。实测向 `FF03` 通道发送 MCHOSE G7 查询帧会使宏碁固件假死数分钟，因此 `FF03` 及一切未验证通道禁止写入。

## 🚀 快速开始

**环境要求**

- Windows 10 / 11 x64
- [Rust stable](https://www.rust-lang.org/tools/install)（MSVC 工具链）
- Visual Studio Build Tools 中的 `vcvars64.bat`（构建脚本会自动查找）

**构建并运行**

```powershell
git clone https://github.com/LLL-404/mouse-battery-tray.git
cd mouse-battery-tray
powershell -ExecutionPolicy Bypass -File rust\build.ps1
```

脚本会执行 Rust release 构建，并把 `rust\target\release\mouse_battery_tray.exe` 复制到项目根目录的 `鼠标电量.exe`。双击运行即可，exe 为编译产物，不纳入 Git。

也可以手动构建：

```powershell
cd rust
cargo build --release
```

<details>
<summary><strong>旧版 C# WinForms 实现</strong></summary>

仓库保留了早期的 C# WinForms 版本与 SAC 兼容的 PowerShell 承载脚本，仅作参考：

- `鼠标电量.cs`：C# WinForms 托盘实现
- `鼠标电量.ps1`：系统签名 `powershell.exe` + `Add-Type` 动态编译形态
- `build.ps1`：调用系统 `csc.exe` 编译旧版 exe

```powershell
powershell -ExecutionPolicy Bypass -File build.ps1
```

</details>

## 🖱 使用说明

### 右键菜单

| 菜单项 | 行为 |
| --- | --- |
| **立即刷新** | 重新查询蓝牙与 2.4G 设备 |
| **按需启动（检测到鼠标才运行）** | 注册 / 注销计划任务 `MouseBatteryTray`：订阅 Kernel-PnP 设备就绪事件 410，延迟 3 秒启动 `鼠标电量.exe`。默认关闭；启动时若未发现相关接收器会立即退出；运行中所有相关设备消失满 5 分钟自动退出，设备回来时由任务重新拉起 |
| **说明** | 显示程序说明 |
| **退出** | 清理托盘图标并退出 |

### 显示规则

| 项目 | 规则 |
| --- | --- |
| **优先级** | 2.4G 实测帧 > 蓝牙鼠标（名称含 `mouse` / `鼠标` / `acer`）> 其他蓝牙设备（如耳机） |
| **图标颜色** | 绿色 `>50%`；黄色 `21–50%`；红色 `≤20%`；无数据为灰色 `?` |
| **充电标识** | 有效电量且处于充电状态时，右上角显示橙色闪电 |
| **低电量气泡** | `≤20%` 提醒一次；充电或回升至 `>25%` 后重置 |
| **日志** | `鼠标电量.log`（UTF-8）写在 exe 旁；超过 1 MB 滚动为 `鼠标电量.1.log`，只保留一份旧档 |

## 📁 项目结构

```text
鼠标电量/
├─ rust/
│  ├─ src/
│  │  ├─ main.rs        # Win32 托盘窗口、菜单、图标与 2.4G HID 监听
│  │  ├─ bluetooth.rs   # WinRT 蓝牙电量查询
│  │  └─ icon.rs        # 32×32 图标软件光栅绘制
│  ├─ build.ps1         # Rust 构建并复制 exe 到项目根目录
│  ├─ Cargo.toml
│  └─ Cargo.lock
├─ docs/                # README 图形资源（SVG）
├─ 鼠标电量.cs          # 旧版 C# WinForms 实现
├─ 鼠标电量.ps1         # 旧版 PowerShell / SAC 兼容形态
├─ build.ps1            # 旧版 C# 构建脚本
├─ .gitignore
└─ README.md
```

## ⚠️ 已知边界与设计取舍

- 前行者套装（`1EA7`）的 vendor 集合（`FFB5:0001` 8B、`FFBC:0088`）协议未公开；官方 E HUB 驱动能看电量，后续可抓包补充。
- 2.4G 主动查询必须走 `WriteFile`（中断 OUT）：实测 `HidD_SetOutputReport` 返回成功但接收器不回包；同一唤醒窗口用 `WriteFile` 发 64 字节帧，约 1–2 ms 即收到回包。鼠标休眠时不回包，因此查询循环每秒轮询唤醒信号，收到 `FF01` 事件帧立即触发查询，另有 8 分钟周期兜底。
- 图标由 GDI 动态绘制：进程启动时声明系统 DPI 感知，右键菜单文字保持原生清晰；图标位图固定按 96 DPI 绘制，避免高缩放屏下数字被挤成两行。
- 蓝牙通道的实际设备枚举依赖系统电量设备上报；目前主要针对宏碁鼠标实测。
- `.gitignore` 排除了 `*.exe`、`*.log` 与 `rust/target/`，源码与构建脚本入库。

## 📝 版本记录

| 日期 | 变更 |
| --- | --- |
| 2026-10-25 | C# WinForms 初版 |
| 2026-12-17 | 迁移到 Rust 原生 Win32 版，修复 WinRT 线程退出竞态导致的偶发 `0xC0000005` 崩溃；当前主形态为仓库根目录的 Rust 工程 |

---

<p align="center"><sub>Windows 10 / 11 x64 · Rust stable · 原生 Win32</sub></p>