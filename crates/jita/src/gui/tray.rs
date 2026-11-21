//! KDE 托盘（StatusNotifierItem，ksni）：关闭窗口隐藏到托盘，托盘菜单可显示/退出。
//! 仅 Linux 编译；其它平台 `start` 返回 None（不影响主程序）。

#[cfg(not(target_os = "linux"))]
use std::sync::mpsc::Sender;

#[derive(Clone, Copy, Debug)]
pub enum TrayCommand {
    Show,
    Quit,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::TrayCommand;
    use std::sync::mpsc::Sender;

    pub struct Tray {
        tx: Sender<TrayCommand>,
    }

    impl ksni::Tray for Tray {
        fn id(&self) -> String {
            "jita".into()
        }

        fn title(&self) -> String {
            "Jita".into()
        }

        fn icon_name(&self) -> String {
            // 主题里没有同名图标时 KDE 会回退到 icon_pixmap
            "jita".into()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            // 多尺寸：KDE 托盘会按面板大小挑最合适的一档
            [16, 22, 32, 48]
                .into_iter()
                .map(tray_icon)
                .collect()
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayCommand::Show);
        }

        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::StandardItem;
            vec![
                StandardItem {
                    label: "显示 Jita".into(),
                    activate: Box::new(|tray: &mut Tray| {
                        let _ = tray.tx.send(TrayCommand::Show);
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "退出".into(),
                    activate: Box::new(|tray: &mut Tray| {
                        let _ = tray.tx.send(TrayCommand::Quit);
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    pub fn start(tx: Sender<TrayCommand>) -> Option<ksni::blocking::Handle<Tray>> {
        use ksni::blocking::TrayMethods;
        Tray { tx }.spawn().ok()
    }

    /// 圆点图标（ARGB32，network byte order）。
    fn tray_icon(size: i32) -> ksni::Icon {
        let mut data = vec![0u8; (size * size * 4) as usize];
        let c = (size as f32 - 1.0) / 2.0;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - c;
                let dy = y as f32 - c;
                let r = (dx * dx + dy * dy).sqrt();
                let a = if r <= 8.5 {
                    255
                } else if r <= 9.5 {
                    120
                } else {
                    0
                };
                let i = ((y * size + x) * 4) as usize;
                data[i] = a; // A
                data[i + 1] = 0x8f; // R
                data[i + 2] = 0xa3; // G
                data[i + 3] = 0xff; // B
            }
        }
        ksni::Icon {
            width: size,
            height: size,
            data,
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::{start, Tray};

#[cfg(not(target_os = "linux"))]
pub fn start(_tx: Sender<TrayCommand>) -> Option<()> {
    None
}
