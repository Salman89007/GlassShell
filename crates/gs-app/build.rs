//! Generates an original 32x32 Liquid Glass `.ico` (no external assets) and embeds
//! Windows version metadata into `GlassShell.exe`.

fn main() {
    println!("cargo:rerun-if-changed=glassshell.rc");
    #[cfg(windows)]
    {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
        let ver = std::env::var("CARGO_PKG_VERSION").unwrap();
        let nums: Vec<u32> = ver
            .split(['.', '-', '+'])
            .take(3)
            .map(|p| p.parse().unwrap_or(0))
            .collect();
        let commas = format!(
            "{},{},{},0",
            nums.first().unwrap_or(&0),
            nums.get(1).unwrap_or(&0),
            nums.get(2).unwrap_or(&0)
        );

        let out_assets = out.join("assets");
        let _ = std::fs::create_dir_all(&out_assets);
        std::fs::write(out_assets.join("glassshell.ico"), build_glass_ico())
            .expect("write glassshell.ico");

        let rc = std::fs::read_to_string(dir.join("glassshell.rc"))
            .expect("read glassshell.rc")
            .replace("0,1,0,0", &commas)
            .replace("\"0.1.0\"", &format!("\"{ver}\""));
        let rc_copy = out.join("glassshell.rc");
        std::fs::write(&rc_copy, rc).expect("write glassshell.rc");

        embed_resource::compile_for(&rc_copy, ["GlassShell"], embed_resource::NONE)
            .manifest_optional()
            .expect("embed GlassShell resources");
    }
}

/// Renders an original 32x32 32-bit BGRA Windows `.ico`: rounded Liquid Glass squircle
/// in cool cyan-blue with a soft top specular highlight.
#[cfg(windows)]
fn build_glass_ico() -> Vec<u8> {
    const W: usize = 32;
    const H: usize = 32;
    let xor_len = W * H * 4;
    let and_len = H * 4; // 32 bits = 4 bytes per row
    let image_size = (40 + xor_len + and_len) as u32;

    let mut out = Vec::with_capacity(22 + image_size as usize);
    // ICONDIR
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    out.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    // ICONDIRENTRY
    out.push(W as u8);
    out.push(H as u8);
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&image_size.to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // offset
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(W as i32).to_le_bytes());
    out.extend_from_slice(&((H * 2) as i32).to_le_bytes()); // XOR + AND height
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);

    // Precompute BGRA pixels in top-down order, then emit bottom-up per BMP/ICO spec.
    let mut pixels = [[0u8; 4]; W * H];
    let half = 15.5f32;
    let box_half = 12.5f32;
    let radius = 7.0f32;
    for y in 0..H {
        for x in 0..W {
            let px = x as f32 - half;
            let py = y as f32 - half;
            // Signed distance to a rounded square centered at origin.
            let qx = px.abs() - (box_half - radius);
            let qy = py.abs() - (box_half - radius);
            let dist = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - radius;
            let cov = (0.75 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let t = (x as f32 + y as f32) / 62.0;
            // Cool glass blue -> teal gradient
            let mut r = 56.0 + (22.0 - 56.0) * t;
            let mut g = 186.0 + (120.0 - 186.0) * t;
            let mut b = 252.0 + (235.0 - 252.0) * t;

            // Inner glass specular band across the top third
            if dist < -1.5 && py < -1.0 {
                let gloss = ((-py - 1.0) / 11.0).clamp(0.0, 1.0) * 0.45;
                r += (255.0 - r) * gloss;
                g += (255.0 - g) * gloss;
                b += (255.0 - b) * gloss;
            }
            // Crisp 1.5px white-tinted glass rim
            if dist > -1.8 {
                let rim = ((dist + 1.8) / 1.8).clamp(0.0, 1.0) * 0.55;
                r += (255.0 - r) * rim;
                g += (255.0 - g) * rim;
                b += (255.0 - b) * rim;
            }
            let a = (cov * 245.0).round().clamp(0.0, 255.0) as u8;
            pixels[y * W + x] = [b as u8, g as u8, r as u8, a];
        }
    }

    // XOR mask (bottom-up BGRA)
    for y in (0..H).rev() {
        for x in 0..W {
            out.extend_from_slice(&pixels[y * W + x]);
        }
    }
    // AND mask (bottom-up 1bpp: 1 = fully transparent)
    for y in (0..H).rev() {
        let mut row = [0u8; 4];
        for x in 0..W {
            if pixels[y * W + x][3] == 0 {
                row[x / 8] |= 1 << (7 - (x % 8));
            }
        }
        out.extend_from_slice(&row);
    }
    out
}
