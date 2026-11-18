//! M5 原生窗口验收（docs/07）：在真实 X11 显示上运行 eframe/wgpu 二进制，
//! 窗口创建、连续渲染、正常退出 —— 不再只是编译链接通过。

use anyhow::Result;
use std::process::Command;

#[test]
fn native_egui_wgpu_window_renders_on_x11() -> Result<()> {
    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":1".to_owned());
    let probe = Command::new("xdpyinfo")
        .args(["-display", &display])
        .output()?;
    anyhow::ensure!(
        probe.status.success(),
        "X11 display {display} 不可用，无法做原生窗口验收"
    );

    let out = Command::new(env!("CARGO_BIN_EXE_jita-client"))
        .args(["--smoke-frames=5"])
        .env("DISPLAY", &display)
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "原生窗口进程失败: {stderr}"
    );
    assert!(
        stderr.contains("first frame on native viewport"),
        "窗口未渲染第一帧: {stderr}"
    );
    assert!(
        stderr.contains("smoke ok: rendered 5 frames viewport=1280x800"),
        "未渲染到 5 帧或 viewport 尺寸不对: {stderr}"
    );
    eprintln!(
        "M5 原生窗口验收通过：DISPLAY={display}，eframe/wgpu 窗口连续渲染 5 帧，\
         viewport=1280x800，自动关闭 exit=0"
    );
    Ok(())
}
