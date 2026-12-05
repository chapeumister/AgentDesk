use std::io::ErrorKind;

use base64::{Engine, engine::general_purpose::STANDARD};
use jpeg_encoder::{ColorType, Encoder};
use proto::{ErrorCode, ToolResult};
use serde_json::json;
use win::{view::SelectedWindow, window_image::Pixels};

const MAX_JPEG: usize = 10_000;

pub(crate) fn collect(window: &SelectedWindow) -> ToolResult {
    let original = match window.preview_pixels() {
        Ok(pixels) => pixels,
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return ToolResult::err(
                ErrorCode::Denied,
                "the original approved window must be in the foreground",
                None,
            );
        }
        Err(_) => {
            return ToolResult::err(
                ErrorCode::Io,
                "the approved window did not render a preview",
                None,
            );
        }
    };
    let Some((jpeg, width, height)) = encode(&original) else {
        return ToolResult::err(
            ErrorCode::TooLarge,
            "the selected window did not fit the preview limit",
            None,
        );
    };
    ToolResult::ok(json!({
        "app": window.app(),
        "preview": {
            "media_type": "image/jpeg",
            "width": width,
            "height": height,
            "data": STANDARD.encode(jpeg),
        },
    }))
}

fn encode(original: &Pixels) -> Option<(Vec<u8>, u16, u16)> {
    for (side, quality) in [(480, 72), (384, 63), (288, 55), (200, 47), (128, 38)] {
        let sample = original.fit(side);
        let mut jpeg = Vec::new();
        if Encoder::new(&mut jpeg, quality)
            .encode(&sample.bgra, sample.width, sample.height, ColorType::Bgra)
            .is_ok()
            && jpeg.len() <= MAX_JPEG
        {
            return Some((jpeg, sample.width, sample.height));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_stays_within_the_relay_budget_for_a_detailed_fixture() {
        let width = 480;
        let height = 360;
        let mut bgra = Vec::with_capacity(width * height * 4);
        for index in 0..width * height {
            let index = index as u32;
            bgra.extend_from_slice(&index.wrapping_mul(2_654_435_761).to_le_bytes());
        }
        let input = Pixels {
            width: width as u16,
            height: height as u16,
            bgra,
        };
        let (bytes, width, height) = encode(&input).unwrap();
        assert!(bytes.len() <= MAX_JPEG);
        assert!(width <= input.width && height <= input.height);
        assert!(bytes.starts_with(&[0xff, 0xd8]) && bytes.ends_with(&[0xff, 0xd9]));
    }
}
