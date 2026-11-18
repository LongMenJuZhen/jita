//! M5 原生窗口验收（docs/07）：在真实 X11 显示上运行 eframe/wgpu 二进制，
//! 窗口创建、连续渲染、正常退出 —— 不再只是编译链接通过。
//! 也验证「凭据」配置页能在原生窗口里打开并渲染（docs/09）。

use anyhow::Result;
use std::process::Command;
use std::sync::Mutex;

// 两个测试都要开 wgpu 窗口，串行跑避免争用同一块 GPU / X11 连接。
static WINDOW_LOCK: Mutex<()> = Mutex::new(());

fn display() -> String {
    std::env::var("DISPLAY").unwrap_or_else(|_| ":1".to_owned())
}

fn require_x11(display: &str) -> Result<()> {
    let probe = Command::new("xdpyinfo")
        .args(["-display", display])
        .output()?;
    anyhow::ensure!(
        probe.status.success(),
        "X11 display {display} 不可用，无法做原生窗口验收"
    );
    Ok(())
}

#[test]
fn native_egui_wgpu_window_renders_on_x11() -> Result<()> {
    let _guard = WINDOW_LOCK.lock().unwrap();
    let display = display();
    require_x11(&display)?;

    let out = Command::new(env!("CARGO_BIN_EXE_jita-client"))
        .args(["--smoke-frames=5"])
        .env("DISPLAY", &display)
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "原生窗口进程失败: {stderr}");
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

#[test]
fn settings_page_renders_in_native_window() -> Result<()> {
    let _guard = WINDOW_LOCK.lock().unwrap();
    let display = display();
    require_x11(&display)?;

    // 指向不存在的路径，避免读到使用者本机真实的 provider.toml
    let isolated_config = std::env::temp_dir()
        .join(format!("jita-window-settings-{}", std::process::id()))
        .join("provider.toml");

    let out = Command::new(env!("CARGO_BIN_EXE_jita-client"))
        .args(["--open-settings", "--smoke-frames=5"])
        .env("DISPLAY", &display)
        .env("JITA_PROVIDER_CONFIG", &isolated_config)
        .output()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "带配置页的原生窗口进程失败: {stderr}"
    );
    assert!(
        stderr.contains("jita-client: settings page open"),
        "配置页未在原生窗口打开: {stderr}"
    );
    assert!(
        stderr.contains("smoke ok: rendered 5 frames viewport=1280x800"),
        "配置页窗口未连续渲染 5 帧: {stderr}"
    );
    eprintln!(
        "配置页窗口验收通过：DISPLAY={display}，--open-settings 下 eframe/wgpu 连续渲染 5 帧"
    );
    Ok(())
}
