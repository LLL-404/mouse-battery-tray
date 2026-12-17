// 蓝牙设备电量：进程内直接调 WinRT Windows.Devices.Power.Battery（不再启动 PowerShell）。
//
// 说明：实测 BatteryReport 没有 ChargePercent 属性，只有
// RemainingCapacityInMilliwattHours / FullChargeCapacityInMilliwattHours；
// 这里按两者比值算百分比，拿不到有效容量时跳过该设备。

use std::future::{Future, IntoFuture};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use windows::core::Result as WinResult;
use windows::Devices::Enumeration::DeviceInformation;
use windows::Devices::Power::Battery;
use windows::System::Power::BatteryStatus;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

#[derive(Clone, Debug)]
pub struct BtDev {
    pub name: String,
    pub level: i32,
    pub charging: bool,
}

struct ThreadWaker(Thread);
impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// 最小阻塞执行器：WinRT IAsyncOperation 的 IntoFuture 通过线程 park/unpark 等待完成。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = Box::pin(fut);
    loop {
        match Pin::as_mut(&mut fut).poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => thread::park(),
        }
    }
}

pub fn query_bluetooth() -> std::result::Result<Vec<BtDev>, String> {
    let init = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    let res = query_inner();
    // 不在工作线程尾部调用 RoUninitialize：线程随后即退出，由系统统一回收更稳。
    let _ = init;
    match res {
        Ok(v) => Ok(v),
        Err(e) => Err(format!("{e}")),
    }
}

fn query_inner() -> WinResult<Vec<BtDev>> {
    let mut out = Vec::new();
    let selector = Battery::GetDeviceSelector()?;
    let op = DeviceInformation::FindAllAsyncAqsFilter(&selector)?;
    let coll = block_on(op.into_future())?;
    let count = coll.Size()?;
    for i in 0..count {
        let dev = match coll.GetAt(i) {
            Ok(d) => d,
            Err(_) => continue,
        };
        let id = match dev.Id() {
            Ok(v) => v,
            Err(_) => continue,
        };
        // 过滤系统电池/笔记本主电池（ACPI PNP0C0A），只保留外设类电量设备；
        // 否则会把本机电池（如 "LLL 96%"）误当成鼠标电量显示在托盘上。
        let id_low = id.to_string_lossy().to_lowercase();
        if id_low.contains("acpi#") || id_low.contains("pnp0c0a") {
            continue;
        }
        let name = dev.Name().map(|s| s.to_string_lossy()).unwrap_or_default();
        let battery = match Battery::FromIdAsync(&id) {
            Ok(op) => match block_on(op.into_future()) {
                Ok(b) => b,
                Err(_) => continue,
            },
            Err(_) => continue,
        };
        let report = match battery.GetReport() {
            Ok(r) => r,
            Err(_) => continue,
        };
        let full = report
            .FullChargeCapacityInMilliwattHours()
            .ok()
            .and_then(|r| r.Value().ok())
            .unwrap_or(0);
        let remaining = report
            .RemainingCapacityInMilliwattHours()
            .ok()
            .and_then(|r| r.Value().ok())
            .unwrap_or(-1);
        if full <= 0 || remaining < 0 {
            continue;
        }
        let pct = ((remaining as f64 * 100.0 / full as f64).round() as i32).clamp(0, 100);
        let charging = report.Status().map(|s| s == BatteryStatus::Charging).unwrap_or(false);
        out.push(BtDev { name, level: pct, charging });
    }
    Ok(out)
}