use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result};
use qrcode::{Color, QrCode};

/// Renders a high-contrast monochrome PNG QR code with a generous quiet zone
/// so Blood Type can display it inline in a Detail markdown view.
pub fn write_qr_png(url: &str, out_path: &Path) -> Result<()> {
    let code = QrCode::new(url.as_bytes()).context("failed to encode Signal linking URL as QR")?;
    let modules = code.width();
    let quiet = 4usize;
    let scale = 8usize;
    let size = (modules + quiet * 2) * scale;

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let file = File::create(out_path)
        .with_context(|| format!("failed to create QR PNG at {}", out_path.display()))?;
    let writer = BufWriter::new(file);

    let mut encoder = png::Encoder::new(writer, size as u32, size as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header()?;

    // Solid white RGBA canvas with crisp near-black QR modules.
    let mut pixels = vec![255u8; size * size * 4];
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx, my)] == Color::Dark {
                let x0 = (mx + quiet) * scale;
                let y0 = (my + quiet) * scale;
                for dy in 0..scale {
                    let row = (y0 + dy) * size + x0;
                    for dx in 0..scale {
                        let idx = (row + dx) * 4;
                        pixels[idx] = 16;
                        pixels[idx + 1] = 16;
                        pixels[idx + 2] = 16;
                        pixels[idx + 3] = 255;
                    }
                }
            }
        }
    }

    png_writer.write_image_data(&pixels)?;
    Ok(())
}
