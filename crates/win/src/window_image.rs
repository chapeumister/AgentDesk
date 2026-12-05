//! A preview rendered by the selected window to an isolated memory bitmap.

use std::ffi::c_void;
use std::io::{self, ErrorKind};
use std::ptr::NonNull;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, PW_RENDERFULLCONTENT};
use windows::core::BOOL;

const MAX_SOURCE_PIXELS: usize = 8_294_400;
const MAX_THUMBNAIL_SIDE: usize = 480;
const PW_CLIENTONLY: u32 = 1;

#[link(name = "user32")]
unsafe extern "system" {
    #[link_name = "PrintWindow"]
    fn print_window(window: HWND, target: HDC, flags: u32) -> BOOL;
}

pub struct Pixels {
    pub width: u16,
    pub height: u16,
    pub bgra: Vec<u8>,
}

impl Pixels {
    pub fn fit(&self, bound: usize) -> Self {
        sample(
            &self.bgra,
            usize::from(self.width),
            usize::from(self.height),
            bound.clamp(1, MAX_THUMBNAIL_SIDE),
        )
    }
}

pub(crate) fn copy_client(window: HWND) -> io::Result<Pixels> {
    let mut rect = RECT::default();
    // SAFETY: the caller checked the HWND and rect is writable.
    unsafe { GetClientRect(window, &mut rect) }.map_err(io::Error::other)?;
    let width = usize::try_from(rect.right).unwrap_or_default();
    let height = usize::try_from(rect.bottom).unwrap_or_default();
    let Some(area) = width
        .checked_mul(height)
        .filter(|&area| (1..=MAX_SOURCE_PIXELS).contains(&area))
    else {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "window dimensions are out of range",
        ));
    };
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: rect.right,
            biHeight: -rect.bottom,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let surface = Surface::create(&info)?;
    let pixels = area * 4;
    // SAFETY: the DIB owns a top-down 32-bit buffer of this exact length.
    // Clear it before rendering so a partial paint cannot expose old contents.
    unsafe { std::slice::from_raw_parts_mut(surface.bits.as_ptr(), pixels) }.fill(0);
    // SAFETY: only the selected window and the isolated memory DC participate.
    // This can block in the application's renderer, so the host caps its wait.
    if !unsafe {
        print_window(window, surface.dc.0, PW_CLIENTONLY | PW_RENDERFULLCONTENT).as_bool()
            && GdiFlush().as_bool()
    } {
        return Err(io::Error::other(
            "the selected window could not render a preview",
        ));
    }
    // SAFETY: GdiFlush completed and the backing surface is still alive.
    let bytes = unsafe { std::slice::from_raw_parts(surface.bits.as_ptr(), pixels) };
    let (pixels, _) = bytes.as_chunks::<4>();
    if pixels.iter().all(|pixel| pixel[..3] == bytes[..3]) {
        return Err(io::Error::other(
            "the selected window returned a blank preview",
        ));
    }
    Ok(sample(bytes, width, height, MAX_THUMBNAIL_SIDE))
}

fn sample(bytes: &[u8], width: usize, height: usize, bound: usize) -> Pixels {
    let divisor = width.max(height).max(bound);
    let scale = |side: usize| (side * bound / divisor).max(1);
    let (out_width, out_height) = (scale(width), scale(height));
    let mut bgra = Vec::with_capacity(out_width * out_height * 4);
    for y in 0..out_height {
        for x in 0..out_width {
            let at = ((y * height / out_height) * width + x * width / out_width) * 4;
            bgra.extend_from_slice(&bytes[at..at + 4]);
        }
    }
    Pixels {
        width: out_width as u16,
        height: out_height as u16,
        bgra,
    }
}

struct Dc(HDC);

impl Drop for Dc {
    fn drop(&mut self) {
        // SAFETY: the owned DC was created with CreateCompatibleDC.
        let _ = unsafe { DeleteDC(self.0) };
    }
}

struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the owned bitmap is no longer selected into a DC.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

struct Surface {
    dc: Dc,
    _bitmap: Bitmap,
    previous: HGDIOBJ,
    bits: NonNull<u8>,
}

impl Surface {
    fn create(info: &BITMAPINFO) -> io::Result<Self> {
        // SAFETY: no source DC is needed for an isolated memory surface.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        let dc = Dc(dc);
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: the bitmap description and output pointer are live.
        let bitmap = Bitmap(
            unsafe { CreateDIBSection(Some(dc.0), info, DIB_RGB_COLORS, &mut bits, None, 0) }
                .map_err(io::Error::other)?,
        );
        let bits = NonNull::new(bits.cast())
            .ok_or_else(|| io::Error::other("bitmap allocation returned no pixel buffer"))?;
        // SAFETY: the memory DC and DIB are owned for the entire selection.
        let previous = unsafe { SelectObject(dc.0, bitmap.0.into()) };
        if previous.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            dc,
            _bitmap: bitmap,
            previous,
            bits,
        })
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: restore the DC's previous bitmap before either owned resource drops.
        let _ = unsafe { SelectObject(self.dc.0, self.previous) };
    }
}
