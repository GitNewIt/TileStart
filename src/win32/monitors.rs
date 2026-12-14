//! 多显示器信息、DPI 缩放与开始屏幕弹出坐标计算
//!
//! 对齐 C# 版 `Monitors.cs` 与 `StartWindow.ComputeRect` 逻辑：
//! 支持任务栏在上下左右四边、多屏不同 DPI、跟随任务栏/对齐开始按钮/左/中/右五种对齐模式。

use crate::config::AppConfig;
use crate::win32::shell::is_taskbar_centered;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromRect,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

/// 屏幕物理像素矩形
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect32 {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect32 {
    pub fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }

    pub fn width(self) -> i32 {
        self.r - self.l
    }

    pub fn height(self) -> i32 {
        self.b - self.t
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
}

/// 任务栏停靠边
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarEdge {
    Bottom,
    Top,
    Left,
    Right,
}

/// 单块显示器的几何与缩放信息
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct MonitorData {
    pub handle: isize,
    pub bounds: Rect32,
    pub work: Rect32,
    pub scale: f64,
    pub primary: bool,
}

impl MonitorData {
    /// 根据工作区相对显示器的缩进判断任务栏所在边（自动隐藏时默认底部）
    pub fn edge(self) -> TaskbarEdge {
        if self.work.b < self.bounds.b {
            TaskbarEdge::Bottom
        } else if self.work.t > self.bounds.t {
            TaskbarEdge::Top
        } else if self.work.l > self.bounds.l {
            TaskbarEdge::Left
        } else if self.work.r < self.bounds.r {
            TaskbarEdge::Right
        } else {
            TaskbarEdge::Bottom
        }
    }
}

/// 开始屏幕弹出锚点：目标显示器 + 可选的该屏任务栏开始按钮位置
#[derive(Debug, Clone, Copy)]
pub struct ShowAnchor {
    pub monitor: MonitorData,
    pub button: Option<Rect32>,
}

/// 根据 HMONITOR 获取显示器信息与有效 DPI 缩放比
pub fn from_handle(h: HMONITOR) -> MonitorData {
    unsafe {
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(h, &mut mi);
        let mut dx = 96u32;
        let mut dy = 96u32;
        let scale = if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            dx as f64 / 96.0
        } else {
            1.0
        };
        MonitorData {
            handle: h.0 as isize,
            bounds: Rect32::new(
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right,
                mi.rcMonitor.bottom,
            ),
            work: Rect32::new(
                mi.rcWork.left,
                mi.rcWork.top,
                mi.rcWork.right,
                mi.rcWork.bottom,
            ),
            scale,
            primary: (mi.dwFlags & 1) != 0,
        }
    }
}

/// 主显示器
pub fn primary() -> MonitorData {
    unsafe {
        let h = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        from_handle(h)
    }
}

/// 鼠标光标所在显示器
pub fn at_cursor() -> MonitorData {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let h = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        from_handle(h)
    }
}

/// 矩形所在的显示器句柄
pub fn handle_from_rect(r: Rect32) -> HMONITOR {
    unsafe {
        let rc = RECT {
            left: r.l,
            top: r.t,
            right: r.r,
            bottom: r.b,
        };
        MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST)
    }
}

/// 根据配置与锚点计算开始屏幕在物理像素坐标系下的弹出矩形
pub fn compute_window_rect(cfg: &AppConfig, anchor: ShowAnchor, effective_dip_width: f64) -> Rect32 {
    let m = anchor.monitor;
    let s = m.scale;
    let margin = (cfg.margin.max(0.0) * s).round() as i32;
    let work = m.work;

    let max_w = (work.width() - margin * 2).max(320);
    let max_h = (work.height() - margin * 2).max(320);

    let w = ((effective_dip_width * s).round() as i32).clamp(320, max_w);
    let h = ((cfg.height * s).round() as i32).clamp(360, max_h);

    let edge = m.edge();
    let alignment = cfg.alignment.as_str();

    let (x, y) = match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => {
            let min_x = work.l + margin;
            let max_x = (work.r - margin - w).max(min_x);
            let y = if edge == TaskbarEdge::Bottom {
                work.b - margin - h
            } else {
                work.t + margin
            };
            let x = match alignment {
                "Left" => min_x,
                "Center" => work.l + (work.width() - w) / 2,
                "Right" => max_x,
                "Button" => {
                    if let Some(btn) = anchor.button {
                        // 对齐开始按钮左边缘（与 C# StartWindow.ComputeRect 一致）
                        btn.l.clamp(min_x, max_x)
                    } else {
                        min_x
                    }
                }
                // "Auto"：跟随任务栏对齐方式（Win11 居中 / 靠左）
                _ => {
                    if is_taskbar_centered() {
                        work.l + (work.width() - w) / 2
                    } else {
                        min_x
                    }
                }
            };
            (x, y)
        }
        TaskbarEdge::Left | TaskbarEdge::Right => {
            let min_y = work.t + margin;
            let max_y = (work.b - margin - h).max(min_y);
            let x = if edge == TaskbarEdge::Left {
                work.l + margin
            } else {
                work.r - margin - w
            };
            let y = match alignment {
                "Center" => work.t + (work.height() - h) / 2,
                "Right" => max_y,
                "Button" => {
                    if let Some(btn) = anchor.button {
                        btn.t.clamp(min_y, max_y)
                    } else {
                        min_y
                    }
                }
                _ => min_y,
            };
            (x, y)
        }
    };

    Rect32::new(x, y, x + w, y + h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_multi_monitor_rect_and_negative_coords() {
        let mut cfg = AppConfig::default();
        cfg.width = 1142.0;
        cfg.height = 812.0;
        cfg.alignment = "Left".to_string();

        // 主屏：2560x1600, 1.5x DPI
        let mon_primary = MonitorData {
            handle: 1,
            bounds: Rect32::new(0, 0, 2560, 1600),
            work: Rect32::new(0, 0, 2560, 1528),
            scale: 1.5,
            primary: true,
        };
        let r1 = compute_window_rect(
            &cfg,
            ShowAnchor {
                monitor: mon_primary,
                button: None,
            },
            cfg.width,
        );
        assert_eq!(r1, Rect32::new(0, 1528 - 1218, 1713, 1528));

        // 左侧副屏：1920x1080, 1.0x DPI, 负 X 坐标
        let mon_left = MonitorData {
            handle: 2,
            bounds: Rect32::new(-1920, 0, 0, 1080),
            work: Rect32::new(-1920, 0, 0, 1032),
            scale: 1.0,
            primary: false,
        };
        let r2 = compute_window_rect(
            &cfg,
            ShowAnchor {
                monitor: mon_left,
                button: None,
            },
            cfg.width,
        );
        assert_eq!(r2, Rect32::new(-1920, 1032 - 812, -1920 + 1142, 1032));
        assert!(r2.l >= mon_left.work.l && r2.r <= mon_left.work.r);

        // Button 对齐方式：贴近副屏居中任务栏的开始按钮左边缘
        cfg.alignment = "Button".to_string();
        let r3 = compute_window_rect(
            &cfg,
            ShowAnchor {
                monitor: mon_left,
                button: Some(Rect32::new(-1200, 1032, -1152, 1080)),
            },
            cfg.width,
        );
        assert_eq!(r3.l, -1200);
        assert_eq!(r3.r, -1200 + 1142);
    }
}
