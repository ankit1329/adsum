//! Screen sense: foreground-window capture (excluding Adsum), Windows OCR, downscale + JPEG,
//! cheap average-hash for "unchanged" detection. Frames stay in memory only.
use image::{imageops::FilterType, DynamicImage, RgbaImage};
use std::io::Cursor;
use std::time::Instant;

pub struct Frame {
    pub title: String,
    pub app: String,
    pub orig: (u32, u32),
    pub reduced: (u32, u32),
    pub jpeg: Vec<u8>,
    pub ocr: String,
    pub ocr_ms: u128,
    pub capture_ms: u128,
    pub hash: u64,
}

impl Frame {
    /// Rough Claude image-token estimate: w*h/750.
    pub fn est_tokens(&self) -> u32 {
        self.reduced.0 * self.reduced.1 / 750
    }
}

/// The window in use (foreground); when that is ours or unusable, the topmost visible, non-minimised, titled
/// window that is not ours. (Z-order alone picks always-on-top overlays.)
pub fn pick_window() -> Result<xcap::Window, String> {
    let me = std::process::id();
    let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as usize as u32;
    let mut usable: Vec<xcap::Window> = xcap::Window::all()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|w| {
            w.process_id() != me
                && !w.is_minimized()
                && !w.title().is_empty()
                && w.title() != "Program Manager"
                && w.width() > 100
                && w.height() > 100
        })
        .collect();
    if usable.is_empty() {
        return Err("no foreground window found".into());
    }
    let i = usable.iter().position(|w| w.id() == fg).unwrap_or(0);
    Ok(usable.swap_remove(i))
}

pub fn capture_foreground() -> Result<(RgbaImage, String, String), String> {
    let w = pick_window()?;
    let img = w.capture_image().map_err(|e| e.to_string())?;
    Ok((img, w.title().to_string(), w.app_name().to_string()))
}

pub fn ahash(img: &RgbaImage) -> u64 {
    let g = image::imageops::resize(img, 8, 8, FilterType::Triangle);
    let lum: Vec<u32> = g.pixels().map(|p| (p[0] as u32 * 3 + p[1] as u32 * 6 + p[2] as u32) / 10).collect();
    let avg = lum.iter().sum::<u32>() / 64;
    lum.iter().enumerate().fold(0u64, |h, (i, v)| if *v >= avg { h | (1 << i) } else { h })
}

/// Downscale so the long edge is <= max_edge and encode JPEG.
pub fn reduce_jpeg(img: &RgbaImage, max_edge: u32, quality: u8) -> Result<((u32, u32), Vec<u8>), String> {
    let (w, h) = img.dimensions();
    let scale = (max_edge as f32 / w.max(h) as f32).min(1.0);
    let (nw, nh) = (((w as f32 * scale) as u32).max(1), ((h as f32 * scale) as u32).max(1));
    let small = if scale < 1.0 { image::imageops::resize(img, nw, nh, FilterType::Triangle) } else { img.clone() };
    let rgb = DynamicImage::ImageRgba8(small).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(Cursor::new(&mut out), quality)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(((nw, nh), out))
}

/// Windows.Media.Ocr on the full-resolution frame (runs on its own MTA thread).
pub fn ocr(img: &RgbaImage) -> Result<String, String> {
    let (w, h) = img.dimensions();
    // OCR wants BGRA
    let mut bgra = img.as_raw().clone();
    for p in bgra.chunks_exact_mut(4) {
        p.swap(0, 2);
    }
    std::thread::spawn(move || -> Result<String, String> {
        use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
        use windows::Media::Ocr::OcrEngine;
        use windows::Storage::Streams::DataWriter;
        use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
        let e = |x: windows::core::Error| x.to_string();
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);
        }
        let max = OcrEngine::MaxImageDimension().map_err(e)?;
        if w > max || h > max {
            return Err(format!("frame {w}x{h} exceeds OCR max {max}"));
        }
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().map_err(e)?;
        let dw = DataWriter::new().map_err(e)?;
        dw.WriteBytes(&bgra).map_err(e)?;
        let buf = dw.DetachBuffer().map_err(e)?;
        let bmp = SoftwareBitmap::CreateCopyFromBuffer(&buf, BitmapPixelFormat::Bgra8, w as i32, h as i32).map_err(e)?;
        let res = engine.RecognizeAsync(&bmp).map_err(e)?.get().map_err(e)?;
        Ok(res.Text().map_err(e)?.to_string())
    })
    .join()
    .map_err(|_| "ocr thread panicked".to_string())?
}

/// Full pipeline: capture -> OCR(full-res) -> downscale(<=1280) -> JPEG q75 -> hash.
pub fn grab() -> Result<Frame, String> {
    let t0 = Instant::now();
    let (img, title, app) = capture_foreground()?;
    let capture_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let ocr_text = ocr(&img).unwrap_or_else(|e| format!("(OCR failed: {e})"));
    let ocr_ms = t1.elapsed().as_millis();
    let (reduced, jpeg) = reduce_jpeg(&img, 1280, 75)?;
    if crate::diag::dev_on() {
        crate::diag::dev_blob("frame", "jpg", &jpeg);
    }
    Ok(Frame {
        title,
        app,
        orig: img.dimensions(),
        reduced,
        jpeg,
        ocr: ocr_text,
        ocr_ms,
        capture_ms,
        hash: ahash(&img),
    })
}

pub fn hash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}
