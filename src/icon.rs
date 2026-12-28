//! 高清图标异步提取与 GPUI `RenderImage` 缓存
//!
//! 移植自 C# 版 `IconLoader`：
//! - 专用 STA 线程通过 `IShellItemImageFactory::GetImage` 提取 exe / lnk / 文件夹 / UWP 高清图标
//! - 自动翻转 bottom-up DIB 位图，兼容预乘与直通 Alpha
//! - 将位图封装为 `Arc<gpui::RenderImage>` 并做内存缓存，供磁贴与应用列表直接零拷贝渲染

use crate::shortcut::resolve_target;
use crate::win32::shell::{expand_env_vars, to_wide};
use crossbeam_channel::{Receiver, Sender, unbounded};
use gpui::RenderImage;
use image::{Frame, RgbaImage};
use parking_lot::RwLock;
use smallvec::smallvec;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Arc;
use std::thread;
use std::time::SystemTime;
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

/// 图标来源文件的版本标记（修改时间与大小）；非文件目标或文件不存在时为 `None`
type FileStamp = Option<(SystemTime, u64)>;

/// 读取图标来源文件当前的版本标记（涉及磁盘访问，只在后台线程调用）
fn file_stamp(target: &str) -> FileStamp {
    let meta = std::fs::metadata(expand_env_vars(&resolve_target(target))).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

/// 图标缓存管理器（双优先级队列 + 2 线程并发 STA 加载 + 同目标已有高清图标复用）
pub struct IconCache {
    cache: Arc<RwLock<HashMap<String, Option<Arc<RenderImage>>>>>,
    /// 按路径索引最近一次成功加载的图标（不同尺寸间可直接先复用显示，消除等待闪烁）
    by_target: Arc<RwLock<HashMap<String, Arc<RenderImage>>>>,
    /// 各路径提取图标时来源文件的版本标记，用于发现快捷方式更换了图标
    stamps: Arc<RwLock<HashMap<String, FileStamp>>>,
    pending: Arc<RwLock<HashSet<String>>>,
    hi_tx: Sender<(String, i32)>,
    lo_tx: Sender<(String, i32)>,
    done_tx: Sender<()>,
    done_rx: Receiver<()>,
}

impl IconCache {
    pub fn new() -> Self {
        let cache = Arc::new(RwLock::new(HashMap::new()));
        let by_target = Arc::new(RwLock::new(HashMap::new()));
        let stamps = Arc::new(RwLock::new(HashMap::new()));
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
            let stamps_bg = Arc::clone(&stamps);
            let pending_bg = Arc::clone(&pending);
            let _ = thread::Builder::new()
                .name(format!("IconLoader-{idx}"))
                .spawn(move || {
                    worker_loop(hi_r, lo_r, done_t, cache_bg, target_bg, stamps_bg, pending_bg)
                });
        }

        Self {
            cache,
            by_target,
            stamps,
            pending,
            hi_tx,
            lo_tx,
            done_tx,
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
        let mut pend = self.pending.write();
        if pend.insert(key) {
            let tx = if high_priority { &self.hi_tx } else { &self.lo_tx };
            let _ = tx.send((target.to_string(), size));
        } else if high_priority {
            let _ = self.hi_tx.send((target.to_string(), size));
        }
        // 加载期间先复用同目标其他尺寸作为临时占位，避免闪烁；加载完成后会立即替换为当前精确物理像素版本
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

    /// 在后台检查已缓存图标的来源文件，仅让有变化的重新提取（每次显示开始屏幕时调用）。
    /// `by_target` 中的旧图标保留作占位，新图标就绪后直接替换，不会闪烁
    pub fn refresh_changed(&self) {
        let cache = Arc::clone(&self.cache);
        let stamps = Arc::clone(&self.stamps);
        let done_tx = self.done_tx.clone();
        let _ = thread::Builder::new()
            .name("IconRefresh".to_string())
            .spawn(move || {
                // 先复制一份再访问磁盘，避免长时间持锁卡住界面
                let known = stamps.read().clone();
                let changed: HashSet<String> = known
                    .into_iter()
                    .filter(|(target, old)| file_stamp(target) != *old)
                    .map(|(target, _)| target)
                    .collect();
                if changed.is_empty() {
                    return;
                }
                cache.write().retain(|key, _| {
                    // 缓存键格式为 `路径|尺寸`
                    !key.rsplit_once('|').is_some_and(|(target, _)| changed.contains(target))
                });
                // 触发重绘，界面会为缺少缓存的图标重新发起请求
                let _ = done_tx.send(());
            });
    }

    /// 重新提取全部图标（用户手动刷新应用列表时调用），期间继续显示旧图标
    pub fn reload_all(&self) {
        self.cache.write().clear();
    }

    /// 切换磁贴大小或图标铺满布局后清理全部缓存以按新像素尺寸重新提取
    pub fn clear_all(&self) {
        self.cache.write().clear();
        self.by_target.write().clear();
        self.stamps.write().clear();
        self.pending.write().clear();
    }

    /// 清除单个路径（目标程序或自定义图标）的所有尺寸缓存，便于修改设置后立即刷新
    pub fn invalidate_target(&self, target: &str) {
        let prefix = format!("{}|", target.to_ascii_lowercase());
        let key = target.to_ascii_lowercase();
        self.cache.write().retain(|k, _| !k.starts_with(&prefix));
        self.pending.write().retain(|k| !k.starts_with(&prefix));
        self.by_target.write().remove(&key);
        self.stamps.write().remove(&key);
    }
}

fn worker_loop(
    hi_rx: Receiver<(String, i32)>,
    lo_rx: Receiver<(String, i32)>,
    done_tx: Sender<()>,
    cache: Arc<RwLock<HashMap<String, Option<Arc<RenderImage>>>>>,
    by_target: Arc<RwLock<HashMap<String, Arc<RenderImage>>>>,
    stamps: Arc<RwLock<HashMap<String, FileStamp>>>,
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
        // 必须在提取之前记录：提取途中文件又被修改时，下次检查仍能发现差异
        let stamp = file_stamp(&path);
        let previous = stamps.write().insert(target_key.clone(), stamp);
        if previous.is_some_and(|old| old != stamp) {
            // 标记由各尺寸共用，更新后就查不出其他尺寸是旧图标了，因此在这里一并清除
            let prefix = format!("{target_key}|");
            cache.write().retain(|k, _| !k.starts_with(&prefix));
        }
        // 缓存键仍用原路径；仅提取图标时在原快捷方式已被删除的情况下改读备份
        let img = load_icon_render_image(&resolve_target(&path), size);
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
    let target_px = size.clamp(16, 256);
    // 自定义图片/ICO 文件优先使用 image 直接无损解码并等比缩放，避免 Shell 缩略图加边框或模糊
    if is_direct_image_ext(path) {
        if let Some(ri) = load_direct_image_icon(path, target_px as u32) {
            return Some(ri);
        }
    }
    let w = to_wide(path);
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None).ok()?;
        // 统一优先提取 256px（小图标会自动逐级回退到 64/48/32/16 无框原生图），
        // 再在 CPU 端按预乘 Alpha + Lanczos3/CatmullRom 精确重采样到 1:1 物理像素，
        // 彻底避免 GPUI D3D11 无 Mipmap 双线性降采样造成的锯齿感。
        let fetch_size = if target_px <= 48 { 128 } else { 256 };
        let (mut buf, mut bw, mut bh) = fetch_bgra(&factory, fetch_size)?;
        // 没有高清图标的程序，系统会在大画布中央放一个小图标再加一圈矩形边框；
        // 逐级回退到更小的标准原生档位（64 -> 48 -> 32 -> 16），直到拿到无外框的原始图标。
        for &fallback in &[64, 48, 32, 16] {
            if fallback >= bw {
                continue;
            }
            if !is_small_icon_on_canvas(&buf, bw, bh) {
                break;
            }
            if let Some((small_buf, sw, sh)) = fetch_bgra(&factory, fallback) {
                buf = small_buf;
                bw = sw;
                bh = sh;
            } else {
                break;
            }
        }
        // GPUI 0.3 DirectX11 图集以 padding=0 紧凑打包并双线性采样，满铺边缘的邻居图标会渗漏 1px 细线；
        // 将图标主体高质量重采样到 `(target_px - 4)` 后再包裹 2px 透明隔离边，使最终贴图严格 1:1 对齐物理像素。
        let pad = 2i32;
        let inner = (target_px - pad * 2).max(12);
        let (resized, rw, rh) = resize_bgra_premul(buf, bw, bh, inner, inner)?;
        let (padded, pw, ph) = pad_bgra_transparent(resized, rw, rh, pad);
        let rgba = RgbaImage::from_raw(pw as u32, ph as u32, padded)?;
        let frame = Frame::new(rgba);
        Some(Arc::new(RenderImage::new(smallvec![frame])))
    }
}

/// 在预乘 Alpha 空间对 32bpp BGRA 位图进行高质量重采样（缩小用 Lanczos3、放大用 CatmullRom），
/// 再反预乘回直通 Alpha，兼顾锐利抗锯齿且不产生半透明暗环。
fn resize_bgra_premul(
    mut buf: Vec<u8>,
    w: i32,
    h: i32,
    dst_w: i32,
    dst_h: i32,
) -> Option<(Vec<u8>, i32, i32)> {
    if w <= 0 || h <= 0 || dst_w <= 0 || dst_h <= 0 {
        return None;
    }
    if w == dst_w && h == dst_h {
        return Some((buf, w, h));
    }
    // 1. 转预乘 Alpha（通道顺序 BGRA 与 RGBA 线性插值完全对称，无需额外交换通道）
    for px in buf.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }
    }
    let img = RgbaImage::from_raw(w as u32, h as u32, buf)?;
    let filter = if dst_w < w || dst_h < h {
        image::imageops::FilterType::Lanczos3
    } else {
        image::imageops::FilterType::CatmullRom
    };
    let mut out = image::imageops::resize(&img, dst_w as u32, dst_h as u32, filter).into_raw();
    // 2. 反预乘回直通 Alpha（GPUI D3D11 polychrome_sprite 使用直通 Alpha 混合）
    for px in out.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((px[0] as u32 * 255 + a / 2) / a).min(255) as u8;
            px[1] = ((px[1] as u32 * 255 + a / 2) / a).min(255) as u8;
            px[2] = ((px[2] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
    Some((out, dst_w, dst_h))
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
    // 外扩贴图边缘 RGB 到四周透明保护边（保持 Alpha=0），避免 D3D11 直通 Alpha 双线性采样产生暗灰边
    bleed_transparent_border_bgra(
        &mut bgra,
        size as usize,
        size as usize,
        ox as usize,
        oy as usize,
        rw as usize,
        rh as usize,
    );
    let buf = RgbaImage::from_raw(size, size, bgra)?;
    Some(Arc::new(RenderImage::new(smallvec![Frame::new(buf)])))
}

/// 将内容区域 `[ox..ox+cw, oy..oy+ch]` 最外圈不透明像素的 RGB 外扩到画布其余透明保护区（保持 Alpha=0）
fn bleed_transparent_border_bgra(
    buf: &mut [u8],
    w: usize,
    h: usize,
    ox: usize,
    oy: usize,
    cw: usize,
    ch: usize,
) {
    if cw == 0 || ch == 0 || ox + cw > w || oy + ch > h {
        return;
    }
    let stride = w * 4;
    let x_end = ox + cw - 1;
    let y_end = oy + ch - 1;
    for y in 0..h {
        let in_y = y >= oy && y <= y_end;
        let sy = y.clamp(oy, y_end);
        for x in 0..w {
            if in_y && x >= ox && x <= x_end {
                continue;
            }
            let sx = x.clamp(ox, x_end);
            let s = sy * stride + sx * 4;
            if buf[s + 3] > 0 {
                let d = y * stride + x * 4;
                buf[d] = buf[s];
                buf[d + 1] = buf[s + 1];
                buf[d + 2] = buf[s + 2];
                buf[d + 3] = 0;
            }
        }
    }
}

/// 在 32bpp BGRA 位图四周无损添加 `pad` 像素的全透明隔离带（不重采样原图像素，并外扩边缘 RGB 以避免双线性采样灰边）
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
    bleed_transparent_border_bgra(&mut out, nw, nh, pu, pu, wu, hu);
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
    if w < 32 || w != h {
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
    use std::time::{Duration, Instant};

    /// 等待图标加载为与 `old` 不同的新图标，超时返回 `None`
    fn wait_new_icon(
        icons: &IconCache,
        target: &str,
        old: Option<&Arc<RenderImage>>,
    ) -> Option<Arc<RenderImage>> {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Some(img) = icons.get_or_request(target, 32, true) {
                if old.is_none_or(|o| !Arc::ptr_eq(o, &img)) {
                    return Some(img);
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    #[test]
    fn changed_file_reloads_icon_and_keeps_old_one_meanwhile() {
        let path = std::env::temp_dir().join(format!("tilestart_icon_{}.png", std::process::id()));
        let target = path.to_str().unwrap();
        // 两张图尺寸不同，文件大小必然不同，不依赖修改时间的精度
        RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255])).save(&path).unwrap();
        let icons = IconCache::new();
        let red = wait_new_icon(&icons, target, None).unwrap();

        // 文件没有变化时不重新提取
        icons.refresh_changed();
        thread::sleep(Duration::from_millis(200));
        assert!(Arc::ptr_eq(&red, &icons.get_or_request(target, 32, true).unwrap()));

        RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 255, 255])).save(&path).unwrap();
        icons.refresh_changed();
        // 重新提取期间始终有图可显示，随后换成新图标
        assert!(icons.get_or_request(target, 32, true).is_some());
        let blue = wait_new_icon(&icons, target, Some(&red)).unwrap();
        assert_ne!(red.as_bytes(0), blue.as_bytes(0));

        // 另一尺寸先读到新文件时，原尺寸的旧图标也随之失效
        RgbaImage::from_pixel(16, 16, image::Rgba([0, 255, 0, 255])).save(&path).unwrap();
        let start = Instant::now();
        while !icons.cache.read().contains_key(&format!("{}|64", target.to_ascii_lowercase())) {
            assert!(start.elapsed() < Duration::from_secs(10));
            icons.get_or_request(target, 64, true);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!icons.cache.read().contains_key(&format!("{}|32", target.to_ascii_lowercase())));

        // 手动刷新会全部重新提取
        icons.reload_all();
        assert!(wait_new_icon(&icons, target, Some(&blue)).is_some());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn test_pad_bgra_transparent_isolates_edges() {
        // 4x4 满铺白色不透明像素，四周加 2px 后变为 8x8：
        // 最外 2 圈必须全透明（A=0）且外扩边缘 RGB（避免 D3D11 双线性采样混合出暗灰边），中心原样保留
        let mut src = vec![0xFFu8; 4 * 4 * 4];
        // 左上角改为全透明，验证透明边缘不会误填颜色
        src[0..4].copy_from_slice(&[0, 0, 0, 0]);
        let (out, nw, nh) = pad_bgra_transparent(src, 4, 4, 2);
        assert_eq!((nw, nh), (8, 8));
        for y in 0..8usize {
            for x in 0..8usize {
                let idx = (y * 8 + x) * 4;
                let px = &out[idx..idx + 4];
                if x == 2 && y == 2 {
                    assert_eq!(px, &[0, 0, 0, 0]);
                } else if (2..6).contains(&x) && (2..6).contains(&y) {
                    assert_eq!(px, &[0xFF, 0xFF, 0xFF, 0xFF]);
                } else if x <= 2 && y <= 2 {
                    // 紧邻透明左上角的外扩区保持全 0
                    assert_eq!(px, &[0, 0, 0, 0]);
                } else {
                    // 其余保护边外扩边缘白色且 Alpha=0
                    assert_eq!(px, &[0xFF, 0xFF, 0xFF, 0]);
                }
            }
        }
    }

    #[test]
    fn test_is_small_icon_on_canvas_detects_64px_framed_icon() {
        // 模拟 Windows Shell 为 48x48 老图标生成的 64x64 带框画布：d=0..1 半透明边框，d=2..7 全透明，中间 48x48 不透明
        let w = 64usize;
        let mut framed = vec![0u8; w * w * 4];
        for y in 0..w {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                let d = x.min(y).min(w - 1 - x).min(w - 1 - y);
                if d == 0 {
                    framed[idx..idx + 4].copy_from_slice(&[160, 160, 160, 48]);
                } else if d == 1 {
                    framed[idx..idx + 4].copy_from_slice(&[255, 255, 255, 10]);
                } else if d >= 8 {
                    framed[idx..idx + 4].copy_from_slice(&[200, 100, 50, 255]);
                }
            }
        }
        assert!(is_small_icon_on_canvas(&framed, 64, 64));

        // 48x48 原生满铺无框图标不应误判
        let clean = vec![0xFFu8; 48 * 48 * 4];
        assert!(!is_small_icon_on_canvas(&clean, 48, 48));
    }

    #[test]
    fn test_resize_bgra_premul_preserves_white_edge_without_dark_fringe() {
        // 上半部纯白不透明、下半部黑色全透明，缩小后半透明过渡行反预乘后 RGB 仍应接近纯白（不发灰）
        let w = 16usize;
        let mut src = vec![0u8; w * w * 4];
        for y in 0..8 {
            for x in 0..w {
                let idx = (y * w + x) * 4;
                src[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let (out, ow, oh) = resize_bgra_premul(src, 16, 16, 8, 8).expect("resize ok");
        assert_eq!((ow, oh), (8, 8));
        for px in out.chunks_exact(4) {
            if px[3] > 20 {
                assert!(px[0] >= 240 && px[1] >= 240 && px[2] >= 240, "unexpected dark fringe: {px:?}");
            }
        }
    }
}
