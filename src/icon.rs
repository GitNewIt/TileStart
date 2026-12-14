//! 高清图标异步提取与 GPUI `RenderImage` 缓存
//!
//! 移植自 C# 版 `IconLoader`：
//! - 专用 STA 线程通过 `IShellItemImageFactory::GetImage` 提取 exe / lnk / 文件夹 / UWP 高清图标
//! - 自动翻转 bottom-up DIB 位图，兼容预乘与直通 Alpha
//! - 将位图封装为 `Arc<gpui::RenderImage>` 并做内存缓存，供磁贴与应用列表直接零拷贝渲染

use crate::win32::shell::to_wide;
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use parking_lot::RwLock;
use smallvec::smallvec;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Arc;
use std::thread;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, DIBSECTION,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::core::PCWSTR;

/// 图标缓存管理器（双优先级队列 + 2 线程并发 STA 加载 + 同目标已有高清图标复用）
pub struct IconCache {
    cache: Arc<RwLock<HashMap<String, Option<Arc<RenderImage>>>>>,
    /// 按路径索引最近一次成功加载的图标（不同尺寸间可直接先复用显示，消除等待闪烁）
    by_target: Arc<RwLock<HashMap<String, Arc<RenderImage>>>>,
    pending: Arc<RwLock<HashSet<String>>>,
    hi_tx: Sender<(String, i32)>,
    lo_tx: Sender<(String, i32)>,
    done_rx: Receiver<()>,
}

impl IconCache {
    pub fn new() -> Self {
        let cache = Arc::new(RwLock::new(HashMap::new()));
        let by_target = Arc::new(RwLock::new(HashMap::new()));
        let pending = Arc::new(RwLock::new(HashSet::new()));
        let (hi_tx, hi_rx) = unbounded::<(String, i32)>();
        let (lo_tx, lo_rx) = unbounded::<(String, i32)>();
        let (done_tx, done_rx) = unbounded::<()>();

        for idx in 0..2 {
            let hi_r = hi_rx.clone();
            let lo_r = lo_rx.clone();
            let done_t = done_tx.clone();
            let cache_bg = Arc::clone(&cache);
            let target_bg = Arc::clone(&by_target);
            let pending_bg = Arc::clone(&pending);
            let _ = thread::Builder::new()
                .name(format!("IconLoader-{idx}"))
                .spawn(move || worker_loop(hi_r, lo_r, done_t, cache_bg, target_bg, pending_bg));
        }

        Self {
            cache,
            by_target,
            pending,
            hi_tx,
            lo_tx,
            done_rx,
        }
    }

    /// 尝试获取缓存图标；若尚未加载则异步投递请求（若同目标已有其他尺寸缓存，先直接复用显示）
    pub fn get_or_request(&self, target: &str, size: i32, high_priority: bool) -> Option<Arc<RenderImage>> {
        if target.trim().is_empty() {
            return None;
        }
        let target_key = target.to_ascii_lowercase();
        let key = format!("{target_key}|{size}");
        if let Some(entry) = self.cache.read().get(&key) {
            return entry.clone();
        }
        // 小尺寸列表图标直接复用磁贴已加载的高清图标，零延迟且省内存
        if size <= 64 {
            if let Some(existing) = self.by_target.read().get(&target_key) {
                return Some(Arc::clone(existing));
            }
        }
        let mut pend = self.pending.write();
        if pend.insert(key) {
            let tx = if high_priority { &self.hi_tx } else { &self.lo_tx };
            let _ = tx.send((target.to_string(), size));
        } else if high_priority {
            let _ = self.hi_tx.send((target.to_string(), size));
        }
        self.by_target.read().get(&target_key).cloned()
    }

    /// 消费已完成的图标加载通知（返回是否有新图标就绪，用于触发 UI 重绘）
    pub fn poll_updates(&self) -> bool {
        let mut any = false;
        while self.done_rx.try_recv().is_ok() {
            any = true;
        }
        any
    }

    /// 窗口隐藏闲置时清理应用列表 48px 临时图标缓存，保留磁贴高清图标以保持秒开
    pub fn clear_transient(&self) {
        self.cache.write().retain(|k, _| !k.ends_with("|48"));
        self.pending.write().retain(|k| !k.ends_with("|48"));
    }

    /// 切换磁贴大小或图标铺满布局后清理全部缓存以按新像素尺寸重新提取
    pub fn clear_all(&self) {
        self.cache.write().clear();
        self.by_target.write().clear();
        self.pending.write().clear();
    }

    /// 清除单个路径（目标程序或自定义图标）的所有尺寸缓存，便于修改设置后立即刷新
    pub fn invalidate_target(&self, target: &str) {
        let prefix = format!("{}|", target.to_ascii_lowercase());
        let key = target.to_ascii_lowercase();
        self.cache.write().retain(|k, _| !k.starts_with(&prefix));
        self.pending.write().retain(|k| !k.starts_with(&prefix));
        self.by_target.write().remove(&key);
    }
}

fn worker_loop(
    hi_rx: Receiver<(String, i32)>,
    lo_rx: Receiver<(String, i32)>,
    done_tx: Sender<()>,
    cache: Arc<RwLock<HashMap<String, Option<Arc<RenderImage>>>>>,
    by_target: Arc<RwLock<HashMap<String, Arc<RenderImage>>>>,
    pending: Arc<RwLock<HashSet<String>>>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    loop {
        // 总是优先消费高优队列；高优为空时才阻塞等待任意通道
        let task = if let Ok(t) = hi_rx.try_recv() {
            t
        } else {
            crossbeam_channel::select! {
                recv(hi_rx) -> msg => match msg { Ok(t) => t, Err(_) => break },
                recv(lo_rx) -> msg => match msg { Ok(t) => t, Err(_) => break },
            }
        };

        let (path, size) = task;
        let target_key = path.to_ascii_lowercase();
        let key = format!("{target_key}|{size}");
        if cache.read().contains_key(&key) {
            pending.write().remove(&key);
            continue;
        }
        let img = load_icon_render_image(&path, size);
        if let Some(ref ri) = img {
            by_target.write().insert(target_key, Arc::clone(ri));
        }
        cache.write().insert(key.clone(), img);
        pending.write().remove(&key);
        let _ = done_tx.try_send(());
    }

    unsafe {
        CoUninitialize();
    }
}

fn load_icon_render_image(path: &str, size: i32) -> Option<Arc<RenderImage>> {
    // 自定义图片/ICO 文件优先使用 image 直接无损解码并等比缩放，避免 Shell 缩略图加边框或模糊
    if is_direct_image_ext(path) {
        if let Some(ri) = load_direct_image_icon(path, size.clamp(16, 256) as u32) {
            return Some(ri);
        }
    }
    let w = to_wide(path);
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
        let (mut buf, mut bw, mut bh) = fetch_bgra(&factory, size)?;
        // 没有高清图标的程序，系统会返回大画布中央一个小图标再加一圈边框；改取 64px 由界面放大
        if size > 64 && is_small_icon_on_canvas(&buf, bw, bh) {
            if let Some((small_buf, sw, sh)) = fetch_bgra(&factory, 64) {
                buf = small_buf;
                bw = sw;
                bh = sh;
            }
        }
        // GPUI 0.3 DirectX11 图集以 padding=0 紧凑打包并双线性采样，满铺边缘的邻居图标会渗漏 1px 细线；
        // 给每张图标无损包裹 2px 全透明隔离边，彻底消除任意相邻图标之间的纹理渗漏。
        let (padded, pw, ph) = pad_bgra_transparent(buf, bw, bh, 2);
        let rgba = RgbaImage::from_raw(pw as u32, ph as u32, padded)?;
        let frame = Frame::new(rgba);
        Some(Arc::new(RenderImage::new(smallvec![frame])))
    }
}

fn is_direct_image_ext(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico"
            )
        })
}

/// 将本地图片/ICO 文件等比居中缩放到 `size × size` 透明正方形并转为 GPUI D3D11 所需的 BGRA
///
/// 四周保留至少 2px 全透明保护边，避免在 GPUI D3D11 零间隔共享纹理图集中产生边缘渗漏。
fn load_direct_image_icon(path: &str, size: u32) -> Option<Arc<RenderImage>> {
    let dyn_img = image::open(path).ok()?;
    let pad = 2u32;
    let inner = size.saturating_sub(pad * 2).max(1);
    let resized = dyn_img
        .resize(inner, inner, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    let (rw, rh) = resized.dimensions();
    let mut canvas = RgbaImage::from_pixel(size, size, image::Rgba([0, 0, 0, 0]));
    let ox = (size.saturating_sub(rw)) / 2;
    let oy = (size.saturating_sub(rh)) / 2;
    image::imageops::overlay(&mut canvas, &resized, ox as i64, oy as i64);

    let mut bgra = canvas.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let buf = RgbaImage::from_raw(size, size, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
}

/// 在 32bpp BGRA 位图四周无损添加 `pad` 像素的全透明隔离带（不重采样原图像素）
fn pad_bgra_transparent(buf: Vec<u8>, w: i32, h: i32, pad: i32) -> (Vec<u8>, i32, i32) {
    if w <= 0 || h <= 0 || pad <= 0 {
        return (buf, w, h);
    }
    let wu = w as usize;
    let hu = h as usize;
    let pu = pad as usize;
    let nw = wu + pu * 2;
    let nh = hu + pu * 2;
    let mut out = vec![0u8; nw * nh * 4];
    let src_stride = wu * 4;
    let dst_stride = nw * 4;
    for y in 0..hu {
        let s = y * src_stride;
        let d = (y + pu) * dst_stride + pu * 4;
        out[d..d + src_stride].copy_from_slice(&buf[s..s + src_stride]);
    }
    (out, nw as i32, nh as i32)
}

/// 通过 IShellItemImageFactory 提取 top-down 32bpp BGRA 像素缓冲
unsafe fn fetch_bgra(factory: &IShellItemImageFactory, size: i32) -> Option<(Vec<u8>, i32, i32)> {
    unsafe {
        let hbmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_RESIZETOFIT | SIIGBF_ICONONLY,
            )
            .ok()?;
        if hbmp.0.is_null() {
            return None;
        }
        let res = hbitmap_to_bgra(hbmp);
        let _ = DeleteObject(hbmp.into());
        res
    }
}

/// 识别系统生成的“细边框 + 中央小图标”画布（移植自 C# IconLoader.IsSmallIconOnCanvas）
fn is_small_icon_on_canvas(buf: &[u8], w: i32, h: i32) -> bool {
    if w <= 0 || w != h {
        return false;
    }
    let w = w as usize;
    let stride = w * 4;
    let ring = |d: usize| -> (u8, u8) {
        let mut min_a = 255u8;
        let mut max_a = 0u8;
        let mut check = |x: usize, y: usize| {
            let a = buf[y * stride + x * 4 + 3];
            if a < min_a {
                min_a = a;
            }
            if a > max_a {
                max_a = a;
            }
        };
        let e = w - 1 - d;
        for k in d..=e {
            check(k, d);
            check(k, e);
            check(d, k);
            check(e, k);
        }
        (min_a, max_a)
    };

    let mut frame = false;
    for d in 0..=(w / 32) {
        let (min_a, max_a) = ring(d);
        if min_a > 0 && max_a < 160 {
            frame = true;
            break;
        }
    }
    if !frame {
        return false;
    }
    for d in (w / 24)..=(w / 9) {
        if ring(d).1 > 8 {
            return false;
        }
    }
    true
}

/// 将 HBITMAP 转换为 top-down 32bpp BGRA 字节数组
unsafe fn hbitmap_to_bgra(hbmp: HBITMAP) -> Option<(Vec<u8>, i32, i32)> {
    unsafe {
        let mut ds = DIBSECTION::default();
        let ok = GetObjectW(
            hbmp.into(),
            std::mem::size_of::<DIBSECTION>() as i32,
            Some(&mut ds as *mut _ as *mut c_void),
        );
        if ok == 0 {
            return None;
        }
        let width = ds.dsBm.bmWidth;
        let height = ds.dsBm.bmHeight.abs();
        if width <= 0 || height <= 0 {
            return None;
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // 负值表示 top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
        let hdc = CreateCompatibleDC(None);
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            height as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        if lines == 0 {
            return None;
        }

        // 若所有像素 alpha 都为 0（极少数老旧非透明图标），补齐 alpha=255
        if buf.chunks_exact(4).all(|px| px[3] == 0) {
            for px in buf.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        Some((buf, width, height))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pad_bgra_transparent_isolates_edges() {
        // 4x4 满铺不透明像素，四周加 2px 后变为 8x8，最外 2 圈必须全为 0 且中心原样保留
        let src = vec![0xAAu8; 4 * 4 * 4];
        let (out, nw, nh) = pad_bgra_transparent(src, 4, 4, 2);
        assert_eq!((nw, nh), (8, 8));
        for y in 0..8usize {
            for x in 0..8usize {
                let idx = (y * 8 + x) * 4;
                let px = &out[idx..idx + 4];
                if (2..6).contains(&x) && (2..6).contains(&y) {
                    assert_eq!(px, &[0xAA, 0xAA, 0xAA, 0xAA]);
                } else {
                    assert_eq!(px, &[0, 0, 0, 0]);
                }
            }
        }
    }
}
