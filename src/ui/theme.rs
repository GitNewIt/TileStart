//! 开始屏幕主题配色与圆角规则（对齐 C# 版 `ThemeResources.cs`）

use crate::config::AppConfig;
use crate::win32::shell::{system_accent_rgb, system_is_light};
use gpui::{Rgba, rgba};

/// 当前生效的界面配色与尺寸参数
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    pub win11_round: bool,
    pub is_fill_layout: bool,
    pub accent: Rgba,
    pub window_bg: Rgba,
    pub window_border: Rgba,
    pub rail_bg: Rgba,
    pub fg: Rgba,
    pub fg_muted: Rgba,
    pub hover_fill: Rgba,
    pub selected_fill: Rgba,
    pub field_bg: Rgba,
    pub field_border: Rgba,
    pub menu_bg: Rgba,
    pub menu_border: Rgba,
    pub menu_hover: Rgba,
    pub tile_neutral_bg: Rgba,
    pub tile_border: Rgba,
    pub tile_hover_bg: Rgba,
    pub tile_hover_border: Rgba,
    pub drop_fill: Rgba,
    /// 磁贴区悬浮滚动条浅色滑块（常规态 / 悬停与拖拽态）
    pub scrollbar_thumb: Rgba,
    pub scrollbar_thumb_hover: Rgba,
    pub tile_radius: f32,
    pub item_radius: f32,
    pub acrylic_tint_abgr: u32,
}

impl ThemePalette {
    pub fn from_config(cfg: &AppConfig) -> Self {
        let is_light = match cfg.theme.as_str() {
            "Light" => true,
            "Dark" => false,
            _ => system_is_light(),
        };
        let win11_round = cfg.style != "Win10";
        let is_fill_layout = cfg.tile_content_layout == "Fill";
        let accent_rgb = system_accent_rgb();
        let accent = rgb_alpha(accent_rgb, 0xFF);

        // 背景底色与亚克力叠加色（对齐 C# StartWindow.ApplyAppearance）
        let base_rgb = cfg
            .background_color
            .as_deref()
            .and_then(parse_hex_rgb)
            .unwrap_or(if is_light { 0xF3F3F3 } else { 0x202020 });
        let alpha = (cfg.background_opacity.clamp(0.05, 1.0) * 255.0).round() as u32;
        let r = (base_rgb >> 16) & 0xFF;
        let g = (base_rgb >> 8) & 0xFF;
        let b = base_rgb & 0xFF;
        let acrylic_tint_abgr = (alpha << 24) | (b << 16) | (g << 8) | r;

        // 开启亚克力时由底层 DWM 提供毛玻璃与着色，GPUI 根背景仅保留极微弱透光层防止鼠标穿透
        let window_bg = if cfg.blur_background {
            rgb_alpha(base_rgb, if is_light { 0x38 } else { 0x28 })
        } else {
            rgb_alpha(base_rgb, alpha.max(1))
        };

        let (fg, fg_muted, hover_fill, selected_fill, field_bg, field_border, rail_bg, window_border, menu_bg, menu_border, menu_hover, drop_fill) =
            if is_light {
                (
                    rgba(0x1B1B1BFF),
                    rgba(0x1B1B1B99),
                    rgba(0x00000012),
                    rgba(0x0000001A),
                    rgba(0xFFFFFFCC),
                    rgba(0x00000026),
                    rgba(0x0000000A),
                    rgba(0x00000022),
                    rgba(0xF9F9F9FF),
                    rgba(0x00000022),
                    rgba(0x00000012),
                    rgba(0x00000022),
                )
            } else {
                (
                    rgba(0xFFFFFFFF),
                    rgba(0xFFFFFF99),
                    rgba(0xFFFFFF18),
                    rgba(0xFFFFFF26),
                    rgba(0xFFFFFF1A),
                    rgba(0xFFFFFF30),
                    rgba(0x00000026),
                    rgba(0xFFFFFF26),
                    rgba(0x2C2C2CFF),
                    rgba(0xFFFFFF24),
                    rgba(0xFFFFFF18),
                    rgba(0x00000059),
                )
            };

        let (tile_neutral_bg, tile_border, tile_hover_bg, tile_hover_border) =
            match cfg.tile_style.as_str() {
                "Solid" => (
                    accent,
                    rgba(0x00000000),
                    rgba(0xFFFFFF18),
                    rgba(0xFFFFFF80),
                ),
                "Translucent" => (
                    if is_light {
                        rgba(0xFFFFFFB3)
                    } else {
                        rgba(0xFFFFFF16)
                    },
                    if is_light {
                        rgba(0x00000018)
                    } else {
                        rgba(0xFFFFFF1C)
                    },
                    if is_light {
                        rgba(0xFFFFFFE0)
                    } else {
                        rgba(0xFFFFFF24)
                    },
                    if is_light {
                        rgba(0x00000040)
                    } else {
                        rgba(0xFFFFFF55)
                    },
                ),
                // Transparent（默认 Win11 风格）
                _ => (
                    rgba(0x00000000),
                    rgba(0x00000000),
                    if is_light {
                        rgba(0xFFFFFFB8)
                    } else {
                        rgba(0xFFFFFF16)
                    },
                    if is_light {
                        rgba(0x00000012)
                    } else {
                        rgba(0xFFFFFF14)
                    },
                ),
            };

        let (tile_hover_bg, tile_hover_border) = if is_fill_layout {
            (rgba(0x00000000), tile_border)
        } else {
            (tile_hover_bg, tile_hover_border)
        };

        let (scrollbar_thumb, scrollbar_thumb_hover) = if is_light {
            // 浅色主题下采用极浅灰半透明滑块，保证不抢视觉焦点
            (rgba(0x00000024), rgba(0x00000042))
        } else {
            // 深色主题下采用极浅白半透明滑块
            (rgba(0xFFFFFF24), rgba(0xFFFFFF42))
        };

        Self {
            win11_round,
            is_fill_layout,
            accent,
            window_bg,
            window_border,
            rail_bg,
            fg,
            fg_muted,
            hover_fill,
            selected_fill,
            field_bg,
            field_border,
            menu_bg,
            menu_border,
            menu_hover,
            tile_neutral_bg,
            tile_border,
            tile_hover_bg,
            tile_hover_border,
            drop_fill,
            scrollbar_thumb,
            scrollbar_thumb_hover,
            tile_radius: if win11_round { 6.0 } else { 0.0 },
            item_radius: if win11_round { 4.0 } else { 0.0 },
            acrylic_tint_abgr,
        }
    }

    /// 计算单个磁贴的背景色和前景色
    pub fn tile_colors(&self, cfg: &AppConfig, tile_hex: Option<&str>) -> (Rgba, Rgba) {
        let mode = cfg.tile_style.as_str();
        let custom = tile_hex.and_then(parse_hex_rgba);
        let default_hex = cfg.tile_color.as_deref().and_then(parse_hex_rgba);

        match mode {
            "Solid" => {
                let bg = custom.or(default_hex).unwrap_or(self.accent);
                (bg, rgba(0xFFFFFFFF))
            }
            "Translucent" => {
                if let Some(c) = custom.or(default_hex) {
                    (with_alpha(c, 0.62), rgba(0xFFFFFFFF))
                } else {
                    (self.tile_neutral_bg, self.fg)
                }
            }
            // Transparent：仅单独设置了颜色的磁贴着色
            _ => {
                if let Some(c) = custom {
                    (with_alpha(c, 0.62), rgba(0xFFFFFFFF))
                } else {
                    (self.tile_neutral_bg, self.fg)
                }
            }
        }
    }
}

fn rgb_alpha(rgb: u32, alpha: u32) -> Rgba {
    rgba(((rgb & 0xFFFFFF) << 8) | (alpha & 0xFF))
}

fn with_alpha(mut c: Rgba, a: f32) -> Rgba {
    c.a = a;
    c
}

/// 解析 `#RRGGBB` 或 `#AARRGGBB` 为 0x00RRGGBB
pub fn parse_hex_rgb(hex: &str) -> Option<u32> {
    let s = hex.trim().trim_start_matches('#');
    match s.len() {
        6 => u32::from_str_radix(s, 16).ok(),
        8 => u32::from_str_radix(&s[2..], 16).ok(),
        _ => None,
    }
}

/// 解析 `#RRGGBB` 或 `#AARRGGBB` 为 GPUI `Rgba`
pub fn parse_hex_rgba(hex: &str) -> Option<Rgba> {
    let s = hex.trim().trim_start_matches('#');
    match s.len() {
        6 => {
            let rgb = u32::from_str_radix(s, 16).ok()?;
            Some(rgb_alpha(rgb, 0xFF))
        }
        8 => {
            let argb = u32::from_str_radix(s, 16).ok()?;
            let a = (argb >> 24) & 0xFF;
            let rgb = argb & 0xFFFFFF;
            Some(rgb_alpha(rgb, a))
        }
        _ => None,
    }
}
