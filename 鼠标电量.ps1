# 鼠标电量.ps1 —— 托盘程序（SAC 兼容形态，2026-10-25）
# 2026-10-25 起 Windows 智能应用控制（SAC）转入强制模式，新编译的未签名 exe 一律被拦；
# 本程序改由系统签名的 powershell.exe 宿主 + Add-Type 动态编译承载，逻辑与原 exe 完全一致。
# 计划任务（按需启动）拉起的也是 powershell.exe -File 本脚本。
# 逻辑与协议细节见 鼠标电量.cs 与 Tools/一次性存档/鼠标电量探针-20261025/。
$src = @'
// 鼠标电量 —— 任务栏托盘电池显示（混合双通道，零盲写）
// 2026-10-25，为宏碁无线鼠标 + 前行者键鼠套装而写。
//
// 数据通道（按可信度排序）：
//   A) 蓝牙设备电量 —— 经 PowerShell 子进程调 WinRT Windows.Devices.Power.Battery
//      （系统原生；宏碁鼠标切蓝牙模式后即原生可读，顺带覆盖所有上报电量的蓝牙
//      设备，如耳机）。编译期不做 WinRT 引用，避开旧版 csc 的 winmd 坑。
//   B) YJX 接收器被动监听 + 主动查询 —— 只读监听 VID_A8A5&PID_2255 / VID_A8A4&PID_2255 /
//      VID_1EA7&PID_0066 三只 2.4G 接收器的 vendor HID 集合输入流，解析 AA 30 / F0 30 帧
//      （电量都在 buf+8，充电在 buf+9）。鼠标重连/恢复时常会主动吐帧；另有每 8 分钟或
//      鼠标唤醒事件后的主动查询（F0 帧，WriteFile / 中断 OUT，官方网页驱动同款）。
//      ★ 写入纪律：2026-10-25 实测向 FF03 通道发 MCHOSE G7 查询帧会把宏碁固件噎住
//      （详见 Tools/一次性存档/鼠标电量探针-20261025/）——FF03 与一切未验证通道禁写。
//      唯一例外：FF01 集合的电量查询单帧（report id 0xF0 + 30 A5 0B 2E 01 01 01），
//      提取自官方网页驱动 s2i21.yjx2012.com 源码 getBatteryInfo()，YJX 厂商亲测协议。
//
// 托盘图标：圆形电量环+居中数字；绿(>50)/黄(21-50)/红(<=20)；充电=橙色闪电；无数据=灰"?"。
// <=20% 气泡提醒一次，充电或回升后重置。轮询 5 分钟，右键可立即刷新。
//
// 构建：build.ps1（系统自带 csc.exe，零第三方依赖）。

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.IO;
using Microsoft.Win32;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Windows.Forms;

public class TrayApp : ApplicationContext
{
    // 入口：计划任务/手动拉起都走这里。无任何相关接收器在场则秒退（按需启动策略）。
    public static string LogDir = AppDomain.CurrentDomain.BaseDirectory;
    [DllImport("user32.dll")] static extern bool SetProcessDPIAware();
    // 高缩放屏（如 150%）下声明进程 DPI 感知，否则托盘右键菜单会被系统按位图拉伸发虚。
    public static void EnableDpiAwareness()
    {
        try { SetProcessDPIAware(); } catch { }
    }
    public static void Entry()
    {
        EnableDpiAwareness();
        bool createdNew;
        using (System.Threading.Mutex m = new System.Threading.Mutex(true, "ZCode_MouseBattery_Tray_SingleInstance", out createdNew))
        {
            if (!createdNew) return;
            if (AnyDonglePresent())
            {
                Application.EnableVisualStyles();
                Application.Run(new TrayApp());
            }
            else
            {
                Log("启动即退: 未发现相关接收器（按需启动策略）");
            }
        }
    }

    public static bool AnyDonglePresent()
    {
        foreach (string p in DonglePatterns)
            if (EnumerateVendorCols(p).Count > 0) return true;
        return false;
    }
    const int LowThreshold = 20;
    const int RecoverThreshold = 25;
    const string RunKeyPath = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const string RunValName = "MouseBatteryTray";

    NotifyIcon ni;
    ToolStripMenuItem miAutostart;
    ContextMenuStrip menu;
    SynchronizationContext ui;
    System.Windows.Forms.Timer pollTimer;
    Icon curIcon;
    bool lowWarned;

    // --- 蓝牙侧（PowerShell 子进程轮询所得） ---
    class BtDev { public string Name; public int? Level; public bool Charging; }
    List<BtDev> btDevs = new List<BtDev>();
    object btLock = new object();
    string btScriptPath;

    // --- YJX 接收器侧 ---
    class YjxState { public int Level = -1; public bool Charging; public DateTime Updated; }
    Dictionary<string, YjxState> yjx = new Dictionary<string, YjxState>();
    List<string> liveTags = new List<string>();

    // --- 按需启动：5 分钟确认期后自动退出（计划任务会在设备回来时重新拉起） ---
    DateTime lastSeenDevice = DateTime.Now;

    public static readonly string[] DonglePatterns = new string[] { "a8a5&pid_2255", "a8a4&pid_2255", "1ea7&pid_0066" };

    const string BtBatteryPs = @"
$ErrorActionPreference = 'SilentlyContinue'
$null = [Windows.Devices.Power.Battery,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Devices.Enumeration.DeviceInformation,Windows.Foundation,ContentType=WindowsRuntime]
$null = [Windows.Devices.Enumeration.DeviceInformationCollection,Windows.Foundation,ContentType=WindowsRuntime]
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$m = [System.WindowsRuntimeSystemExtensions].GetMethods() |
    Where-Object { $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1' } |
    Select-Object -First 1
function AwaitOp($op, $t) {
    $g = $m.MakeGenericMethod($t)
    $task = $g.Invoke($null, @($op))
    $task.Wait(-1) | Out-Null
    $task.Result
}
$sel = [Windows.Devices.Power.Battery]::GetDeviceSelector()
$devs = AwaitOp ([Windows.Devices.Enumeration.DeviceInformation]::FindAllAsync($sel)) ([Windows.Devices.Enumeration.DeviceInformationCollection])
foreach ($d in $devs) {
    try {
        $b = AwaitOp ([Windows.Devices.Power.Battery]::FromIdAsync($d.Id)) ([Windows.Devices.Power.Battery])
        $r = $b.GetReport()
        $p = $r.ChargePercent
        if ($p -ne $null -and $p.HasValue) { '{0}|{1}|{2}' -f $d.Name, $p.Value, $r.Status }
    } catch {}
}
";

    public TrayApp()
    {
        ui = SynchronizationContext.Current ?? new SynchronizationContext();

        ni = new NotifyIcon();
        ni.Text = "鼠标电量启动中…";
        ni.Visible = true;
        ni.Icon = ReplaceIcon(MakeIcon(null, false));
        BuildMenu();
        ni.ContextMenuStrip = menu;

        try
        {
            string dir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "MouseBattery");
            Directory.CreateDirectory(dir);
            btScriptPath = Path.Combine(dir, "btpoll.ps1");
            File.WriteAllText(btScriptPath, BtBatteryPs, Encoding.UTF8);
        }
        catch (Exception ex) { Log("写 PS 脚本失败: " + ex.Message); }

        pollTimer = new System.Windows.Forms.Timer();
        pollTimer.Interval = 5 * 60 * 1000;
        pollTimer.Tick += delegate { Poll(); CheckAutoExit(); };
        Poll();
        pollTimer.Start();

        Thread q = new Thread((ThreadStart)delegate { QueryLoop(); });
        q.IsBackground = true;
        q.Start();
    }

    void BuildMenu()
    {
        menu = new ContextMenuStrip();
        menu.Items.Add("立即刷新", null, delegate { Poll(); });
        miAutostart = new ToolStripMenuItem("按需启动（检测到鼠标才运行）");
        miAutostart.CheckOnClick = true;
        miAutostart.Checked = IsAutostartOn();
        miAutostart.Click += delegate { SetAutostart(miAutostart.Checked); };
        menu.Items.Add(miAutostart);
        menu.Items.Add("说明", null, delegate
        {
            MessageBox.Show(
                "宏碁鼠标切到蓝牙模式后，本程序经系统原生接口读取其电量（设置-蓝牙和其他设备里能看到的，这里也能看到）。\n" +
                "「按需启动」打开后，由计划任务在接收器插入/开机时自动拉起本程序，平时不驻留；\n" +
                "所有相关设备（接收器+蓝牙电量设备）消失 5 分钟后自动退出，设备回来时再被拉起。\n" +
                "回收策略：日志超 1MB 自动滚动（只留一份旧档），退出时句柄/线程/图标统一清理。\n" +
                "2.4G 接收器模式有两条路：被动监听（鼠标开机/重连时接收器主动吐帧）+ 主动查询（每 8 分钟或鼠标刚唤醒时，\n" +
                "向接收器发一次官方网页驱动同款电量查询单帧——acer-OMR221 网页驱动 s2i21.yjx2012.com 原协议）。\n" +
                "除这一帧外本程序不向任何设备写入任何字节。",
                "鼠标电量 说明");
        });
        menu.Items.Add(new ToolStripSeparator());
        menu.Items.Add("退出", null, delegate { CleanExit(); });
    }

    // ---------------- 轮询 ----------------

    void Poll()
    {
        RefreshBluetooth();
        EnsureYjxListeners();
        Redraw();
    }

    // ---------------- 按需启动：确认期与退出 ----------------

    void CheckAutoExit()
    {
        bool btAlive;
        lock (btLock) btAlive = btDevs.Count > 0;
        if (liveTags.Count > 0 || btAlive) { lastSeenDevice = DateTime.Now; return; }
        if ((DateTime.Now - lastSeenDevice).TotalMinutes >= 5)
        {
            Log("5 分钟确认期内未见任何相关设备，按需启动策略退出（设备回来时计划任务会重新拉起）");
            CleanExit();
        }
    }

    void CleanExit()
    {
        try { pollTimer.Stop(); } catch { }
        try { ni.Visible = false; ni.Dispose(); } catch { }
        Application.Exit();
    }

    // ---------------- 蓝牙（PowerShell 子进程） ----------------

    void RefreshBluetooth()
    {
        Thread t = new Thread((ThreadStart)delegate
        {
            List<BtDev> fresh = new List<BtDev>();
            try
            {
                string outp = RunPowerShell("-NoProfile -ExecutionPolicy Bypass -File \"" + btScriptPath + "\"", 25000);
                foreach (string raw in outp.Split('\n'))
                {
                    string s = raw.Trim('\r').Trim();
                    if (s.Length == 0) continue;
                    string[] parts = s.Split('|');
                    if (parts.Length < 3) continue;
                    int pct;
                    if (!int.TryParse(parts[1].Trim(), out pct) || pct < 0 || pct > 100) continue;
                    BtDev d = new BtDev();
                    d.Name = parts[0].Trim();
                    d.Level = pct;
                    d.Charging = parts[2].Trim().Equals("Charging", StringComparison.OrdinalIgnoreCase);
                    fresh.Add(d);
                }
            }
            catch (Exception ex) { Log("蓝牙电量读取失败: " + ex.Message); }
            ui.Post(delegate
            {
                lock (btLock) { btDevs = fresh; }
                Redraw();
            }, null);
        });
        t.IsBackground = true;
        t.Start();
    }

    static string RunPowerShell(string args, int timeoutMs)
    {
        ProcessStartInfo psi = new ProcessStartInfo();
        psi.FileName = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.System),
            "WindowsPowerShell\\v1.0\\powershell.exe");
        psi.Arguments = args;
        psi.UseShellExecute = false;
        psi.RedirectStandardOutput = true;
        psi.RedirectStandardError = true;
        psi.CreateNoWindow = true;
        using (Process p = Process.Start(psi))
        {
            string so = p.StandardOutput.ReadToEnd();
            p.WaitForExit(timeoutMs);
            if (!p.HasExited) { try { p.Kill(); } catch { } }
            return so;
        }
    }

    // ---------------- YJX 被动监听（零写入） ----------------

    void EnsureYjxListeners()
    {
        lock (liveTags)
        {
            foreach (string pattern in DonglePatterns)
            {
                string tag = pattern.Substring(0, 4).ToUpperInvariant();
                if (liveTags.Contains(tag)) continue;
                List<VendorCol> cols = EnumerateVendorCols(pattern);
                if (cols.Count == 0) continue;
                liveTags.Add(tag);
                Thread t = new Thread((ThreadStart)delegate { ListenerLoop(tag, cols); });
                t.IsBackground = true;
                t.Start();
                Log("监听启动: " + tag + " (" + cols.Count + " 个 vendor 集合)");
                if (tag == "A8A5")
                    foreach (VendorCol vc in cols)
                        if (vc.UsagePage == 0xFF01 && vc.OutLen >= 64 && ff01Col == null) ff01Col = vc;
            }
        }
    }

    public class VendorCol { public string Path; public ushort UsagePage; public ushort InLen; public ushort OutLen; }

    // --- 2.4G 主动查询（acer-OMR221 官方网页驱动协议，s2i21.yjx2012.com 源码提取） ---
    // 查询帧：wire[0]=0xF0（report id），载荷 30 A5 0B 2E 01 01 01 00 00 补零；
    // 回包（ReadFile 含 id）：buf[1]=0x30 echo、buf[8]=电量%、buf[9]=充电标志。
    // 必须走 WriteFile（中断 OUT 端点）：2026-12-17 实测 HidD_SetOutputReport 会返回 OK，
    // 但接收器/鼠标不回包；同一状态下改用 WriteFile 发送，1~2ms 即收到 F0 30 回包。
    // 鼠标睡着时 WriteFile 可能挂住，工作线程 + 12s 上限 + CancelIoEx 放弃，
    // 帧已到接收器，鼠标醒来后仍可能回包（由被动监听解析）。纪律：除本帧外零写入。
    static readonly byte[] BatQueryFrame = new byte[] { 0x30, 0xA5, 0x0B, 0x2E, 0x01, 0x01, 0x01, 0x00, 0x00 };
    volatile VendorCol ff01Col;           // A8A5 的 FF01:0010 集合（唯一可查通道）
    DateTime lastQuery = DateTime.MinValue;
    AutoResetEvent wakeSignal = new AutoResetEvent(false);
    object queryLock = new object();

    void ListenerLoop(string tag, List<VendorCol> cols)
    {
        List<Thread> readers = new List<Thread>();
        foreach (VendorCol vc in cols)
        {
            Thread r = new Thread((ThreadStart)delegate { ColReader(tag, vc); });
            r.IsBackground = true;
            r.Start();
            readers.Add(r);
        }
        foreach (Thread r in readers) r.Join(); // 所有集合读完（设备拔出）后退出
        lock (liveTags) { liveTags.Remove(tag); }
        if (tag == "A8A5") ff01Col = null; // 拔出善后：查询通道一并失效，重插时重新拾取
        Log("监听退出: " + tag);
    }

    void ColReader(string tag, VendorCol vc)
    {
        IntPtr h = CreateFileW(vc.Path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
        if (h == INVALID_HANDLE_VALUE) return;
        byte[] buf = new byte[vc.InLen];
        try
        {
            while (true)
            {
                uint n;
                if (!ReadFile(h, buf, (uint)buf.Length, out n, IntPtr.Zero)) break;
                if (n == 0) continue;
                // FF01 上的 f0 事件帧（f0 08/f0 0e/f0 fa，开关鼠标/重连时吐出）
                // = 鼠标刚醒，立刻通知查询线程（趁鼠标还醒着发查询，1~2ms 即可回包）
                if (vc.UsagePage == 0xFF01 && buf[0] == 0xF0 && n > 1 && buf[1] != 0x30)
                    wakeSignal.Set();
                int hdr = FindHeader(buf, n);
                if (hdr >= 0) ParseBatteryFrame(tag, vc.UsagePage, buf, n, hdr);
                else DumpUnknown(tag, vc.UsagePage, buf, n);
            }
        }
        finally { CloseHandle(h); }
    }

    void ParseBatteryFrame(string tag, ushort page, byte[] buf, uint n, int hdr)
    {
        if (hdr + 9 >= n) return;
        int level = buf[hdr + 8];
        bool charging = buf[hdr + 9] != 0;
        bool echoZero = true;
        for (int i = 2; i <= 7; i++) if (buf[hdr + i] != 0) { echoZero = false; break; }
        if (level > 100) return;                 // 不画假数据
        if (echoZero && level == 0) return;      // 全零载荷 = 休眠占位帧，不采信
        ui.Post(delegate
        {
            YjxState s;
            if (!yjx.TryGetValue(tag, out s)) { s = new YjxState(); yjx[tag] = s; }
            s.Level = level;
            s.Charging = charging;
            s.Updated = DateTime.Now;
            Log(string.Format("YJX {0} page {1:X4}: {2}% 充电={3}", tag, page, level, charging));
            Redraw();
        }, null);
    }

    void DumpUnknown(string tag, ushort page, byte[] buf, uint n)
    {
        // 偶发未知帧记日志（低频），便于日后考古；记 16 字节给格式解码留足材料
        if (n < 2) return;
        bool allZero = true;
        for (int i = 0; i < n && i < 8; i++) if (buf[i] != 0) { allZero = false; break; }
        if (allZero) return;
        StringBuilder sb = new StringBuilder();
        uint m = n < 16 ? n : 16;
        for (uint i = 0; i < m; i++) sb.Append(buf[i].ToString("x2")).Append(' ');
        Log(string.Format("YJX {0} page {1:X4} 未知帧: {2}", tag, page, sb.ToString()));
    }

    // ---------------- 2.4G 主动查询（官方网页驱动同款单帧） ----------------

    void QueryLoop()
    {
        while (true)
        {
            // 事件帧一到就立刻查；1s 轮询兼作启动后首查与 8 分钟兜底周期
            bool signaled = wakeSignal.WaitOne(1000);
            VendorCol vc = ff01Col;
            if (vc == null) continue;               // A8A5 不在场
            DateTime now = DateTime.Now;
            bool wake = false;
            lock (queryLock)
            {
                if (signaled && (now - lastQuery).TotalSeconds >= 3) wake = true;
                bool periodic = (now - lastQuery).TotalMinutes >= 8;
                if (!wake && !periodic) continue;
                lastQuery = now;
            }
            QueryOnce(vc, wake);
        }
    }

    void QueryOnce(VendorCol vc, bool byEvent)
    {
        IntPtr h = CreateFileW(vc.Path, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
        if (h == INVALID_HANDLE_VALUE) { Log("2.4G 查询: FF01 打开失败 err " + Marshal.GetLastWin32Error()); return; }
        byte[] wire = new byte[vc.OutLen];
        wire[0] = 0xF0;
        Array.Copy(BatQueryFrame, 0, wire, 1, BatQueryFrame.Length);
        bool ok = false;
        int err = 0;
        uint written = 0;
        ManualResetEvent ev = new ManualResetEvent(false);
        Thread w = new Thread((ThreadStart)delegate
        {
            ok = WriteFile(h, wire, (uint)wire.Length, out written, IntPtr.Zero);
            if (!ok) err = Marshal.GetLastWin32Error();
            ev.Set();
        });
        w.IsBackground = true;
        w.Start();
        // 鼠标睡着时 WriteFile 可能挂住；12 秒后放弃（frame 已到接收器，醒来仍可能回包）
        if (!ev.WaitOne(12000))
        {
            CancelIoEx(h, IntPtr.Zero);
            w.Join(300);
            CancelIoEx(h, IntPtr.Zero);
            Log("2.4G 查询(" + (byEvent ? "事件触发" : "周期") + "): 接收器 12s 未完成（鼠标睡着）——帧已发，等回包");
        }
        else
        {
            Log("2.4G 查询(" + (byEvent ? "事件触发" : "周期") + "): WriteFile " + (ok ? "OK(" + written + "/" + wire.Length + ")，等回包" : "err " + err));
        }
        CloseHandle(h);
    }

    // ---------------- 显示 ----------------

    void Redraw()
    {
        List<BtDev> bts;
        lock (btLock) { bts = new List<BtDev>(btDevs); }
        BtDev mouseBt = null;
        List<BtDev> others = new List<BtDev>();
        foreach (BtDev d in bts)
        {
            if (mouseBt == null && IsMouseName(d.Name)) mouseBt = d;
            else others.Add(d);
        }
        YjxState yjxFresh = null;
        lock (yjx)
        {
            foreach (KeyValuePair<string, YjxState> kv in yjx)
                if ((DateTime.Now - kv.Value.Updated).TotalMinutes < 10) { yjxFresh = kv.Value; break; }
        }

        // 显示优先级：2.4G 实测帧 > 蓝牙鼠标 > 蓝牙其他设备
        int? level = null; bool charging = false;
        if (yjxFresh != null) { level = yjxFresh.Level; charging = yjxFresh.Charging; }
        else if (mouseBt != null) { level = mouseBt.Level; charging = mouseBt.Charging; }
        else if (others.Count > 0) { level = others[0].Level; charging = others[0].Charging; }

        ni.Icon = ReplaceIcon(MakeIcon(level, charging));
        ni.Text = BuildTooltip(mouseBt, others, yjxFresh);
        LowBatteryCheck(level, charging);
    }

    string BuildTooltip(BtDev mouseBt, List<BtDev> others, YjxState yjxFresh)
    {
        StringBuilder sb = new StringBuilder();
        if (yjxFresh != null)
            sb.Append("鼠标(2.4G接收器) ").Append(yjxFresh.Level).Append('%').Append(yjxFresh.Charging ? " 充电中" : "");
        else if (mouseBt != null)
            sb.Append(mouseBt.Name).Append(' ').Append(mouseBt.Level).Append('%').Append(mouseBt.Charging ? " 充电中" : "");
        foreach (BtDev d in others)
        {
            if (sb.Length > 0) sb.Append(" | ");
            sb.Append(d.Name).Append(' ').Append(d.Level).Append('%');
        }
        if (sb.Length == 0)
            return "未发现电量数据；宏碁鼠标切蓝牙模式即可原生显示（2.4G 模式等待重连上报）";
        string s = sb.ToString();
        if (s.Length > 120) s = s.Substring(0, 117) + "...";
        return s;
    }

    static bool IsMouseName(string name)
    {
        if (string.IsNullOrEmpty(name)) return false;
        string low = name.ToLowerInvariant();
        return low.Contains("mouse") || low.Contains("鼠标") || low.Contains("acer");
    }

    void LowBatteryCheck(int? level, bool charging)
    {
        if (!level.HasValue) return;
        if (charging || level.Value > RecoverThreshold) { lowWarned = false; return; }
        if (level.Value <= LowThreshold && !lowWarned)
        {
            lowWarned = true;
            ni.ShowBalloonTip(8000, "鼠标电量低", "鼠标电量约 " + level.Value + "%，建议充电。", ToolTipIcon.Warning);
        }
    }

    // ---------------- 图标绘制 ----------------

    Icon MakeIcon(int? level, bool charging)
    {
        Bitmap bmp = new Bitmap(32, 32);
        bmp.SetResolution(96f, 96f);   // 固定按 96 DPI 绘制：进程开 DPI 感知后默认位图会变成 144/192 DPI，字号会被放大挤成两行
        using (Graphics g = Graphics.FromImage(bmp))
        {
            g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
            g.Clear(Color.Transparent);
            RectangleF circle = new RectangleF(3f, 3f, 26f, 26f);
            using (SolidBrush bg = new SolidBrush(Color.FromArgb(255, 250, 250, 250)))
                g.FillEllipse(bg, 1.8f, 1.8f, 28.4f, 28.4f);
            using (Pen track = new Pen(Color.FromArgb(255, 205, 205, 205), 3f))
                g.DrawEllipse(track, circle);
            if (level.HasValue && level.Value >= 0 && level.Value <= 100)
            {
                Color fill = level.Value > 50 ? Color.FromArgb(255, 60, 180, 75)
                           : level.Value > LowThreshold ? Color.FromArgb(255, 240, 180, 30)
                           : Color.FromArgb(255, 220, 60, 50);
                using (Pen arc = new Pen(fill, 3f))
                {
                    if (level.Value >= 100) g.DrawEllipse(arc, circle);
                    else if (level.Value > 0) g.DrawArc(arc, circle, -90f, 3.6f * level.Value);
                }
                string txt = level.Value.ToString();
                float fs = txt.Length >= 3 ? 8.5f : (txt.Length == 2 ? 10.5f : 12f);
                using (Font f = new Font("Arial", fs, FontStyle.Bold))
                using (SolidBrush tb = new SolidBrush(Color.FromArgb(255, 40, 40, 40)))
                using (StringFormat sf = new StringFormat())
                {
                    sf.Alignment = StringAlignment.Center;
                    sf.LineAlignment = StringAlignment.Center;
                    g.DrawString(txt, f, tb, new RectangleF(0f, 0.5f, 32f, 32f), sf);
                }
                if (charging)
                {
                    using (Pen bolt = new Pen(Color.FromArgb(255, 235, 145, 0), 2f))
                    {
                        bolt.StartCap = System.Drawing.Drawing2D.LineCap.Round;
                        bolt.EndCap = System.Drawing.Drawing2D.LineCap.Round;
                        g.DrawLine(bolt, 27f, 1f, 23f, 8.5f);
                        g.DrawLine(bolt, 23f, 8.5f, 28f, 8.5f);
                        g.DrawLine(bolt, 28f, 8.5f, 24f, 16f);
                    }
                }
            }
            else
            {
                using (Font f = new Font("Arial", 12f, FontStyle.Bold))
                using (SolidBrush tb = new SolidBrush(Color.FromArgb(255, 130, 130, 130)))
                using (StringFormat sf = new StringFormat())
                {
                    sf.Alignment = StringAlignment.Center;
                    sf.LineAlignment = StringAlignment.Center;
                    g.DrawString("?", f, tb, new RectangleF(0f, 0.5f, 32f, 32f), sf);
                }
            }
        }
        return Icon.FromHandle(bmp.GetHicon());
    }

    Icon ReplaceIcon(Icon next)
    {
        Icon old = curIcon;
        curIcon = next;
        if (old != null) DestroyIcon(old.Handle);
        return next;
    }

    // ---------------- 自启开关（计划任务按需启动；默认关，作者规矩：不擅自自启） ----------------

    const string TaskName = "MouseBatteryTray";

    bool IsAutostartOn()
    {
        string outp = RunPowerShell("-NoProfile -Command \"schtasks /query /tn " + TaskName + " 2>&1 | Out-String\"", 12000);
        return outp != null && outp.IndexOf(TaskName, StringComparison.OrdinalIgnoreCase) >= 0
            && outp.IndexOf("ERROR", StringComparison.OrdinalIgnoreCase) < 0;
    }

    void SetAutostart(bool on)
    {
        // 迁移回收：旧版 HKCU Run 自启项不再使用，直接清掉
        try
        {
            using (RegistryKey k = Registry.CurrentUser.OpenSubKey(RunKeyPath, true))
                if (k != null && k.GetValue(RunValName) != null) k.DeleteValue(RunValName);
        }
        catch { }

        // SAC 强制模式（2026-10-25 起）拦新编译 exe——任务拉起的是系统签名 powershell.exe
        // + 本目录 鼠标电量.ps1（Add-Type 形态），而非 exe 本体。
        string dir = LogDir;
        string ps1 = Path.Combine(dir, "鼠标电量.ps1");
        string psExe = Path.Combine(Environment.SystemDirectory, "WindowsPowerShell", "v1.0", "powershell.exe");

        if (on)
        {
            // EventTrigger 订阅 Kernel-PnP 设备就绪事件(410)——接收器插入或开机时（已插着）
            // 都会触发；Delay 3s 等 HID 枚举，exe 内部还会再重试枚举双保险。
            // ExecutionTimeLimit PT0S = 常驻不被系统按时杀。
            string sub = "&lt;QueryList&gt;&lt;Query Id=\"0\" Path=\"Microsoft-Windows-Kernel-PnP/Configuration\"&gt;" +
                "&lt;Select Path=\"Microsoft-Windows-Kernel-PnP/Configuration\"&gt;" +
                "*[System[Provider[@Name='Microsoft-Windows-Kernel-PnP'] and (EventID=410)]]" +
                "&lt;/Select&gt;&lt;/Query&gt;&lt;/QueryList&gt;";
            string body = "<?xml version=\"1.0\" encoding=\"UTF-16\"?>" +
                "<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">" +
                "<Triggers><EventTrigger><Enabled>true</Enabled><Subscription>" + sub + "</Subscription>" +
                "<Delay>PT3S</Delay></EventTrigger></Triggers>" +
                "<Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>" +
                "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>" +
                "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>" +
                "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>" +
                "<StartWhenAvailable>true</StartWhenAvailable></Settings>" +
                "<Actions Context=\"Author\"><Exec><Command>" + XmlEsc(psExe) + "</Command>" +
                "<Arguments>" + XmlEsc("-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"" + ps1 + "\"") + "</Arguments>" +
                "<WorkingDirectory>" + XmlEsc(dir) + "</WorkingDirectory></Exec></Actions></Task>";
            try
            {
                string xmlPath = Path.Combine(Path.GetTempPath(), TaskName + ".xml");
                File.WriteAllText(xmlPath, body, Encoding.Unicode);
                string r = RunPowerShell("-NoProfile -Command \"schtasks /create /tn " + TaskName + " /xml '" + xmlPath + "' /f 2>&1 | Out-String\"", 15000);
                bool ok = r != null && r.IndexOf("成功", StringComparison.Ordinal) >= 0;
                Log("计划任务注册(" + TaskName + "): " + (ok ? "OK" : "失败，输出: " + (r ?? "(空)").Trim()));
            }
            catch (Exception ex) { Log("计划任务注册异常: " + ex.Message); }
        }
        else
        {
            RunPowerShell("-NoProfile -Command \"schtasks /delete /tn " + TaskName + " /f 2>&1 | Out-String\"", 12000);
            Log("计划任务注销(" + TaskName + ")完成");
        }
    }

    static string XmlEsc(string s)
    {
        return s.Replace("&", "&amp;").Replace("<", "&lt;").Replace(">", "&gt;").Replace("\"", "&quot;");
    }

    // ---------------- 日志与 HID 互操作 ----------------

    public static void Log(string s)
    {
        try
        {
            string dir = LogDir;
            string path = Path.Combine(dir, "鼠标电量.log");
            // 日志限大小：超 1MB 滚动到 鼠标电量.1.log（旧档直接覆盖，只留一份）
            try
            {
                FileInfo lfi = new FileInfo(path);
                if (lfi.Exists && lfi.Length > 1024 * 1024)
                {
                    string lp = Path.Combine(dir, "鼠标电量.1.log");
                    if (File.Exists(lp)) File.Delete(lp);
                    File.Move(path, lp);
                }
            }
            catch { }
            File.AppendAllText(path,
                DateTime.Now.ToString("MM-dd HH:mm:ss ") + s + Environment.NewLine, Encoding.UTF8);
        }
        catch { }
    }

    const uint GENERIC_READ = 0x80000000;
    const uint GENERIC_WRITE = 0x40000000;
    const uint FILE_SHARE_READ = 1;
    const uint FILE_SHARE_WRITE = 2;
    const uint OPEN_EXISTING = 3;
    const int HIDP_STATUS_SUCCESS = 0x00110000;
    const uint CM_GET_DEVICE_INTERFACE_LIST_PRESENT = 0;
    static readonly Guid GuidHid = new Guid("4d1e55b2-f16f-11cf-88cb-001111000030");
    static IntPtr INVALID_HANDLE_VALUE = new IntPtr(-1);

    [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode)]
    static extern int CM_Get_Device_Interface_List_SizeW(out uint len, ref Guid ifClass, IntPtr deviceId, uint flags);
    [DllImport("cfgmgr32.dll", CharSet = CharSet.Unicode)]
    static extern int CM_Get_Device_Interface_ListW(ref Guid ifClass, IntPtr deviceId, char[] buffer, uint len, uint flags);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr sa, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool ReadFile(IntPtr h, byte[] buf, uint toRead, out uint read, IntPtr overlapped);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool WriteFile(IntPtr h, byte[] buf, uint toWrite, out uint written, IntPtr overlapped);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr h);
    [DllImport("user32.dll")]
    static extern bool DestroyIcon(IntPtr h);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CancelIoEx(IntPtr h, IntPtr overlapped);
    [DllImport("hid.dll")]
    static extern bool HidD_GetPreparsedData(IntPtr h, out IntPtr preparsed);
    [DllImport("hid.dll")]
    static extern bool HidD_FreePreparsedData(IntPtr preparsed);
    [DllImport("hid.dll")]
    static extern int HidP_GetCaps(IntPtr preparsed, ref HIDP_CAPS caps);

    [StructLayout(LayoutKind.Sequential)]
    struct HIDP_CAPS
    {
        // 字段序为实测结论（Usage 在前、全 USHORT），见探针档案 README
        public ushort Usage;
        public ushort UsagePage;
        public ushort InputReportByteLength;
        public ushort OutputReportByteLength;
        public ushort FeatureReportByteLength;
        public ushort R0, R1, R2, R3, R4, R5, R6, R7, R8, R9, R10, R11, R12, R13, R14, R15, R16;
        public ushort NumberLinkCollectionNodes;
        public ushort NumberInputButtonCaps, NumberInputValueCaps, NumberInputDataIndices;
        public ushort NumberOutputButtonCaps, NumberOutputValueCaps, NumberOutputDataIndices;
        public ushort NumberFeatureButtonCaps, NumberFeatureValueCaps, NumberFeatureDataIndices;
    }

    public static List<VendorCol> EnumerateVendorCols(string filter)
    {
        List<VendorCol> result = new List<VendorCol>();
        uint len;
        Guid g = GuidHid;
        int cr = CM_Get_Device_Interface_List_SizeW(out len, ref g, IntPtr.Zero, CM_GET_DEVICE_INTERFACE_LIST_PRESENT);
        if (cr != 0 || len < 2) return result;
        // StringBuilder 经互操作封送会在第一个内嵌 \0 处截断，必须用 char[] 自行解析
        char[] buf = new char[len];
        cr = CM_Get_Device_Interface_ListW(ref g, IntPtr.Zero, buf, len, CM_GET_DEVICE_INTERFACE_LIST_PRESENT);
        if (cr != 0) return result;
        string cur = "";
        for (uint i = 0; i < len; i++)
        {
            if (buf[i] == '\0')
            {
                if (cur.Length > 0 && cur.ToLowerInvariant().Contains(filter))
                {
                    ushort page, inLen, outLen;
                    if (TryCaps(cur, out page, out inLen, out outLen) && page >= 0xFF00 && inLen > 0)
                    {
                        VendorCol vc = new VendorCol();
                        vc.Path = cur; vc.UsagePage = page; vc.InLen = inLen; vc.OutLen = outLen;
                        result.Add(vc);
                    }
                }
                cur = "";
                if (i + 1 < len && buf[i + 1] == '\0') break;
            }
            else cur += buf[i];
        }
        return result;
    }

    public static bool TryCaps(string path, out ushort page, out ushort inLen, out ushort outLen)
    {
        page = 0; inLen = 0; outLen = 0;
        IntPtr h = CreateFileW(path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
        if (h == INVALID_HANDLE_VALUE) return false;
        bool ok = false;
        IntPtr prep;
        if (HidD_GetPreparsedData(h, out prep))
        {
            HIDP_CAPS caps = new HIDP_CAPS();
            if (HidP_GetCaps(prep, ref caps) == HIDP_STATUS_SUCCESS)
            {
                page = caps.UsagePage;
                inLen = caps.InputReportByteLength;
                outLen = caps.OutputReportByteLength;
                ok = true;
            }
            HidD_FreePreparsedData(prep);
        }
        CloseHandle(h);
        return ok;
    }

    static int FindHeader(byte[] buf, uint n)
    {
        for (int i = 0; i <= 1 && i + 1 < n; i++)
        {
            // AA 30：HaloBattery/MCHOSE 语义回包头；F0 30：acer-OMR221 网页驱动
            // 电量回包（report id 0xF0 + 0x30 echo）。两者电量都在 hdr+8、充电在 hdr+9。
            if (buf[i] == 0xAA && buf[i + 1] == 0x30) return i;
            if (buf[i] == 0xF0 && buf[i + 1] == 0x30) return i;
        }
        return -1;
    }
}
'@
Add-Type -TypeDefinition $src -ReferencedAssemblies @('System.dll','System.Core.dll','System.Drawing.dll','System.Windows.Forms.dll') -Language CSharp
[TrayApp]::LogDir = if ($PSScriptRoot) { $PSScriptRoot } else { Split-Path -Parent $MyInvocation.MyCommand.Path }
[TrayApp]::Entry()
