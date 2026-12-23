//! Draws the app icon and embeds it in the executable.
//!
//! The same drawing is written as a multi-size .ico (for Explorer and the taskbar), as raw
//! RGBA (for the window icon) and as a 256 px PNG (for the Linux desktop entry, installed by
//! the Flatpak build, and the macOS app's icon), so there is a single source of truth. On
//! Windows it is also drawn on the installer's pictures.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Renders the icon at `size`×`size` as straight-alpha RGBA, with 4×4 supersampling.
fn render(size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0f32; 4]; // premultiplied
            for sy in 0..SS {
                for sx in 0..SS {
                    let px = (x as f32 + (sx as f32 + 0.5) / SS as f32) / s;
                    let py = (y as f32 + (sy as f32 + 0.5) / SS as f32) / s;
                    let [r, g, b, a] = shade(px, py);
                    acc[0] += r * a;
                    acc[1] += g * a;
                    acc[2] += b * a;
                    acc[3] += a;
                }
            }
            let n = (SS * SS) as f32;
            let a = acc[3] / n;
            let i = ((y * size + x) * 4) as usize;
            if a > 0.0 {
                for c in 0..3 {
                    out[i + c] = ((acc[c] / n / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            }
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// Colour at normalized coordinates: a rounded tile in the app's blue with a white ring and a red
/// dot (a dark tile looked like another recorder's icon).
fn shade(x: f32, y: f32) -> [f32; 4] {
    let (dx, dy) = (x - 0.5, y - 0.5);
    let d = (dx * dx + dy * dy).sqrt();
    if d < 0.2 {
        return [0.90, 0.28, 0.30, 1.0];
    }
    if (0.27..0.33).contains(&d) {
        return [0.95, 0.95, 0.96, 1.0];
    }
    // Rounded square with corner radius 0.22 inside a 0.04 margin.
    let (m, r) = (0.04, 0.22);
    let qx = (dx.abs() - (0.5 - m - r)).max(0.0);
    let qy = (dy.abs() - (0.5 - m - r)).max(0.0);
    if (qx * qx + qy * qy).sqrt() <= r {
        let t = y; // subtle vertical gradient, around the app's blue (#284CB8)
        return [0.18 - 0.05 * t, 0.33 - 0.07 * t, 0.76 - 0.10 * t, 1.0];
    }
    [0.0, 0.0, 0.0, 0.0]
}

/// Encodes RGBA images as an .ico with 32-bit BMP entries.
fn ico(sizes: &[u32]) -> Vec<u8> {
    let images: Vec<Vec<u8>> = sizes.iter().map(|&size| bmp_entry(size, &render(size))).collect();
    let mut out = Vec::new();
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * sizes.len() as u32;
    for (&size, data) in sizes.iter().zip(&images) {
        let dim = if size >= 256 { 0 } else { size as u8 };
        out.extend_from_slice(&[dim, dim, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in images {
        out.extend_from_slice(&data);
    }
    out
}

fn bmp_entry(size: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&(size as i32 * 2).to_le_bytes()); // colour + mask
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            out.extend_from_slice(&[rgba[i + 2], rgba[i + 1], rgba[i], rgba[i + 3]]);
        }
    }
    let mask_row = size.div_ceil(32) * 4;
    out.resize(out.len() + (mask_row * size) as usize, 0);
    out
}

/// The installer's pictures, 8-bit RLE like WixUI's own: its first and last pages
/// (493×312) and the strip at the top of the others (493×58). `face` is the colour of Windows
/// dialogs, so the text and the checkbox drawn on them sit on the colour they expect.
fn installer_pictures(out: &std::path::Path) {
    const FACE: [u8; 3] = [0xF0, 0xF0, 0xF0];
    const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];
    // The app's window colour (GREY7 in src/app.rs).
    const PANEL: [u8; 3] = [0x1D, 0x1F, 0x26];
    // WixUI writes its text from 180 px on; the panel stops short of it.
    const PANEL_WIDTH: u32 = 164;

    let (w, h) = (493, 312);
    let mut dialog: Vec<[u8; 3]> = (0..w * h).map(|i| if i % w < PANEL_WIDTH { PANEL } else { FACE }).collect();
    // A large faint ring, the icon's own, cut by the panel's lower edge.
    const RING: [u8; 3] = [0x28, 0x2B, 0x35];
    for y in 0..h {
        for x in 0..PANEL_WIDTH {
            let mut cover = 0.0;
            for s in 0..16 {
                let (px, py) = (x as f32 + (s % 4) as f32 / 4.0 + 0.125, y as f32 + (s / 4) as f32 / 4.0 + 0.125);
                let d = ((px - 30.0).powi(2) + (py - 330.0).powi(2)).sqrt();
                if (118.0..140.0).contains(&d) {
                    cover += 1.0 / 16.0;
                }
            }
            let pixel = &mut dialog[(y * w + x) as usize];
            for c in 0..3 {
                pixel[c] = (RING[c] as f32 * cover + PANEL[c] as f32 * (1.0 - cover)).round() as u8;
            }
        }
    }
    paste_icon(&mut dialog, w, 96, ((PANEL_WIDTH - 96) / 2, 64));
    fs::write(out.join("installer-dialog.bmp"), bmp_rle8(w, h, &dialog)).unwrap();

    let (w, h) = (493, 58);
    let mut banner = vec![WHITE; (w * h) as usize];
    paste_icon(&mut banner, w, 40, (w - 40 - 12, (h - 40) / 2));
    fs::write(out.join("installer-banner.bmp"), bmp_rle8(w, h, &banner)).unwrap();
}

/// Draws the icon at `size` with its top left at `at`, over what is there.
fn paste_icon(picture: &mut [[u8; 3]], width: u32, size: u32, at: (u32, u32)) {
    let icon = render(size);
    for y in 0..size {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            let a = icon[i + 3] as f32 / 255.0;
            let pixel = &mut picture[((at.1 + y) * width + at.0 + x) as usize];
            for c in 0..3 {
                pixel[c] = (icon[i + c] as f32 * a + pixel[c] as f32 * (1.0 - a)).round() as u8;
            }
        }
    }
}

/// A bottom-up 8-bit BMP with RLE8 compression. Up to 256 colours are kept as they are; with more,
/// the commonest 256 are kept and the rest (anti-aliased edges) take the nearest of them.
fn bmp_rle8(width: u32, height: u32, rgb: &[[u8; 3]]) -> Vec<u8> {
    let mut counts = std::collections::HashMap::new();
    for &c in rgb {
        *counts.entry(c).or_insert(0u32) += 1;
    }
    let mut palette: Vec<([u8; 3], u32)> = counts.into_iter().collect();
    palette.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    palette.truncate(256);
    let palette: Vec<[u8; 3]> = palette.into_iter().map(|(c, _)| c).collect();
    let mut index = std::collections::HashMap::new();
    let mut nearest = |c: [u8; 3]| -> u8 {
        *index.entry(c).or_insert_with(|| {
            let distance = |p: &[u8; 3]| (0..3).map(|i| (p[i] as i32 - c[i] as i32).pow(2)).sum::<i32>();
            (0..palette.len()).min_by_key(|&i| distance(&palette[i])).unwrap() as u8
        })
    };
    let mut data = Vec::new();
    for y in (0..height).rev() {
        let row: Vec<u8> = (0..width).map(|x| nearest(rgb[(y * width + x) as usize])).collect();
        let mut x = 0;
        while x < row.len() {
            let run = row[x..].iter().take(255).take_while(|&&i| i == row[x]).count();
            data.extend_from_slice(&[run as u8, row[x]]);
            x += run;
        }
        data.extend_from_slice(&[0, 0]); // end of line
    }
    data.extend_from_slice(&[0, 1]); // end of picture
    let colours = palette.len() as u32;
    let offset = 14 + 40 + 4 * colours;
    let mut out = Vec::new();
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(offset + data.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes()); // BI_RLE8
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 8]); // pixels per metre: unspecified
    out.extend_from_slice(&colours.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for c in &palette {
        out.extend_from_slice(&[c[2], c[1], c[0], 0]);
    }
    out.extend_from_slice(&data);
    out
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(out.join("icon64.rgba"), render(64)).unwrap();
    let ico_path = out.join("icon.ico");
    fs::write(&ico_path, ico(&[16, 24, 32, 48, 64, 256])).unwrap();
    let png = fs::File::create(out.join("icon256.png")).unwrap();
    let mut encoder = png::Encoder::new(png, 256, 256);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().unwrap().write_image_data(&render(256)).unwrap();

    // macOS reads the camera and microphone permission texts (and the app's name) from the
    // executable's Info.plist, which a binary outside an app bundle carries in a section of its
    // own. Without it, macOS ends the process when it asks for the camera.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=packaging/macos/Info.plist");
        let plist = fs::read_to_string("packaging/macos/Info.plist").unwrap().replace("@VERSION@", &env::var("CARGO_PKG_VERSION").unwrap());
        let plist_path = out.join("Info.plist");
        fs::write(&plist_path, plist).unwrap();
        println!("cargo:rustc-link-arg=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist_path.display());
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // For installer/build.ps1, which finds them next to icon.ico.
        installer_pictures(&out);
        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().unwrap());
        res.set("FileDescription", "obs-lite");
        res.set("ProductName", "obs-lite");
        res.compile().expect("embed Windows resources");
        // Loaded when first used: Windows N and KN come without them, and Windows would not start
        // obs-lite.exe at all there (see `Media::start`).
        for dll in ["mfplat.dll", "mf.dll", "mfreadwrite.dll"] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
}
