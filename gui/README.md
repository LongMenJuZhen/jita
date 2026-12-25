# Jita GUI

Tauri 2 + React + TypeScript 桌面/移动客户端。

## 桌面开发

```powershell
cd gui
bun install
bun run tauri dev
```

## 移动端（Android）

前置环境：

- JDK 17+（Android Studio 自带 JBR，或设置 `JAVA_HOME`）
- Android Studio + Android SDK + NDK
- Rust Android targets（`tauri android init` 会尝试安装）

初始化并运行：

```powershell
cd gui
bun run tauri android init --ci
bun run tauri android dev
```

Windows 只能构建 Android；iOS 需要 macOS + Xcode：

```bash
tauri ios init
tauri ios dev
```

界面配置在 `src-tauri/tauri.conf.json`，前端页面在 `src/`。
