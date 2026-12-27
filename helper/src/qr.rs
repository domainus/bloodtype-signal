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
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header()?;

    let mut pixels = vec![255u8; size * size];
    for my in 0..modules {
        for mx in 0..modules {
            if code[(mx, my)] == Color::Dark {
                let x0 = (mx + quiet) * scale;
                let y0 = (my + quiet) * scale;
                for dy in 0..scale {
                    let row = (y0 + dy) * size + x0;
                    for dx in 0..scale {
                        pixels[row + dx] = 16;
                    }
                }
            }
        }
    }

    png_writer.write_image_data(&pixels)?;
    Ok(())
}
