//! Renders `build/icon.png` (or an SVG icon) into a macOS `.icns` (`AppIcon.icns`) without Electron.

use crate::error::BundleError;
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{Options, Tree};
use std::path::Path;
use std::process::Command;

const ICONSET_SLOTS: &[(&str, u32)] = &[
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
];

/// Renders an SVG file to a PNG of `size x size` pixels.
pub fn render_svg_to_png_bytes(svg_bytes: &[u8], size: u32) -> Result<Vec<u8>, BundleError> {
    let tree = Tree::from_data(svg_bytes, &Options::default())
        .map_err(|err| BundleError::SvgParse(err.to_string()))?;

    let mut pixmap = Pixmap::new(size, size)
        .ok_or_else(|| BundleError::PngEncode(format!("invalid pixmap size {size}x{size}")))?;

    let tree_size = tree.size();
    let sx = size as f32 / tree_size.width();
    let sy = size as f32 / tree_size.height();
    let transform = Transform::from_scale(sx, sy);

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    pixmap
        .encode_png()
        .map_err(|err| BundleError::PngEncode(err.to_string()))
}

fn build_icns_from_slots<F>(out_icns_path: &Path, mut write_slot: F) -> Result<(), BundleError>
where
    F: FnMut(&Path, u32) -> Result<(), BundleError>,
{
    if let Some(parent) = out_icns_path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| BundleError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let work_dir = out_icns_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(format!(".normie-iconset-{}", std::process::id()));
    let iconset_dir = work_dir.join("AppIcon.iconset");
    if work_dir.exists() {
        let _ = std::fs::remove_dir_all(&work_dir);
    }
    std::fs::create_dir_all(&iconset_dir).map_err(|source| BundleError::Io {
        path: iconset_dir.clone(),
        source,
    })?;

    let result = (|| -> Result<(), BundleError> {
        for (filename, size) in ICONSET_SLOTS {
            let slot_path = iconset_dir.join(filename);
            write_slot(&slot_path, *size)?;
        }

        let output = Command::new("/usr/bin/iconutil")
            .args(["--convert", "icns", "--output"])
            .arg(out_icns_path)
            .arg(&iconset_dir)
            .output()
            .map_err(|source| BundleError::Io {
                path: Path::new("/usr/bin/iconutil").to_path_buf(),
                source,
            })?;

        if !output.status.success() {
            return Err(BundleError::CommandFailed {
                cmd: "iconutil --convert icns".to_string(),
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    result
}

/// Renders an SVG file into a macOS `.icns` file via `resvg` + `iconutil`.
pub fn render_icns_from_svg(svg_path: &Path, out_icns_path: &Path) -> Result<(), BundleError> {
    let svg_bytes = std::fs::read(svg_path).map_err(|source| BundleError::Io {
        path: svg_path.to_path_buf(),
        source,
    })?;

    build_icns_from_slots(out_icns_path, |slot_path, size| {
        let png_bytes = render_svg_to_png_bytes(&svg_bytes, size)?;
        std::fs::write(slot_path, png_bytes).map_err(|source| BundleError::Io {
            path: slot_path.to_path_buf(),
            source,
        })
    })
}

/// Renders a PNG file into a macOS `.icns` file via `sips` + `iconutil`.
pub fn render_icns_from_png(png_path: &Path, out_icns_path: &Path) -> Result<(), BundleError> {
    let png_bytes = std::fs::read(png_path).map_err(|source| BundleError::Io {
        path: png_path.to_path_buf(),
        source,
    })?;
    Pixmap::decode_png(&png_bytes).map_err(|err| {
        BundleError::PngEncode(format!("invalid PNG {}: {err}", png_path.display()))
    })?;

    build_icns_from_slots(out_icns_path, |slot_path, size| {
        let size_str = size.to_string();
        let output = Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "-z", &size_str, &size_str])
            .arg(png_path)
            .arg("--out")
            .arg(slot_path)
            .output()
            .map_err(|source| BundleError::Io {
                path: Path::new("/usr/bin/sips").to_path_buf(),
                source,
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            let detail = if stderr.is_empty() {
                String::from_utf8_lossy(&output.stdout).trim().to_string()
            } else {
                stderr
            };
            return Err(BundleError::CommandFailed {
                cmd: format!("sips -s format png -z {size_str} {size_str}"),
                status: output.status.to_string(),
                stderr: detail,
            });
        }
        Ok(())
    })
}

/// Renders a `.png` or `.svg` icon into a macOS `.icns` file.
pub fn render_icns_from_icon(icon_path: &Path, out_icns_path: &Path) -> Result<(), BundleError> {
    match icon_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => render_icns_from_png(icon_path, out_icns_path),
        Some("svg") => render_icns_from_svg(icon_path, out_icns_path),
        _ => Err(BundleError::InvalidConfig(format!(
            "unsupported icon format `{}` (expected .png or .svg)",
            icon_path.display()
        ))),
    }
}
