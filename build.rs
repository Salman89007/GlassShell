// Embeds GlassShell's Windows resources directly as a COFF `.rsrc` object (works on both MSVC and GNU
// targets without external rc.exe/windres or build-dependencies):
//   - RT_ICON (3) & RT_GROUP_ICON (14): original 32x32 Liquid Glass icon
//   - RT_VERSION (16): GlassShell product identity, version, and MIT copyright attribution
//   - RT_MANIFEST (24): Per-Monitor DPI v2, comctl32 v6, Windows 10/11 compatibility
use std::{env, fs, path::PathBuf};

const PRODUCT: &str = "GlassShell";
const DESCRIPTION: &str = "GlassShell - Liquid Glass desktop shell for Windows 11";
const COMPANY: &str = "GlassShell";
const COPYRIGHT: &str =
    "Copyright (c) 2026 GlassShell contributors; based on MacDock (c) 2026 Jayson Christopher Lim. MIT License.";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let (machine, reloc_type): (u16, u16) = match arch.as_str() {
        "x86_64" => (0x8664, 3),  // IMAGE_FILE_MACHINE_AMD64, IMAGE_REL_AMD64_ADDR32NB
        "aarch64" => (0xAA64, 2), // IMAGE_FILE_MACHINE_ARM64, IMAGE_REL_ARM64_ADDR32NB
        "x86" => (0x014C, 7),     // IMAGE_FILE_MACHINE_I386, IMAGE_REL_I386_DIR32NB
        _ => return,
    };
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let (icon_bmp, icon_group) = build_glass_icon_resources();
    let ver = version_info(&version);
    let manifest = manifest_xml(&version);
    let obj = rsrc_object(&icon_bmp, &icon_group, &ver, manifest.as_bytes(), machine, reloc_type);
    let target = env::var("TARGET").unwrap_or_default();
    let ext = if target.ends_with("msvc") { "obj" } else { "o" };
    let path = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join(format!("glassshell-rsrc.{ext}"));
    fs::write(&path, obj).expect("unable to write resource object");
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

fn manifest_xml(version: &str) -> String {
    let mut parts = version.split(['.', '-', '+']).map(|p| p.parse::<u16>().unwrap_or(0));
    let (ma, mi, pa) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="{ma}.{mi}.{pa}.0" processorArchitecture="*" name="GlassShell" type="win32"/>
  <description>{DESCRIPTION}</description>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#
    )
}

/// Renders an original 32x32 32-bit BGRA Liquid Glass squircle icon and returns
/// `(RT_ICON payload, RT_GROUP_ICON payload)`.
fn build_glass_icon_resources() -> (Vec<u8>, Vec<u8>) {
    const W: usize = 32;
    const H: usize = 32;
    let xor_len = W * H * 4;
    let and_len = H * 4;
    let image_size = (40 + xor_len + and_len) as u32;

    let mut bmp = Vec::with_capacity(image_size as usize);
    // BITMAPINFOHEADER (40 bytes)
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(W as i32).to_le_bytes());
    bmp.extend_from_slice(&((H * 2) as i32).to_le_bytes()); // XOR + AND height
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    bmp.extend_from_slice(&((xor_len + and_len) as u32).to_le_bytes());
    bmp.extend_from_slice(&[0u8; 16]);

    let mut pixels = [[0u8; 4]; W * H];
    let half = 15.5f32;
    let box_half = 12.5f32;
    let radius = 7.0f32;
    for y in 0..H {
        for x in 0..W {
            let px = x as f32 - half;
            let py = y as f32 - half;
            let qx = px.abs() - (box_half - radius);
            let qy = py.abs() - (box_half - radius);
            let dist = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0)) - radius;
            let cov = (0.75 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let t = (x as f32 + y as f32) / 62.0;
            let mut r = 56.0 + (22.0 - 56.0) * t;
            let mut g = 186.0 + (120.0 - 186.0) * t;
            let mut b = 252.0 + (235.0 - 252.0) * t;
            if dist < -1.5 && py < -1.0 {
                let gloss = ((-py - 1.0) / 11.0).clamp(0.0, 1.0) * 0.45;
                r += (255.0 - r) * gloss;
                g += (255.0 - g) * gloss;
                b += (255.0 - b) * gloss;
            }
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
            bmp.extend_from_slice(&pixels[y * W + x]);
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
        bmp.extend_from_slice(&row);
    }

    // GRPICONDIR (6 bytes) + GRPICONDIRENTRY (14 bytes) pointing to RT_ICON id 1
    let mut grp = Vec::with_capacity(20);
    grp.extend_from_slice(&0u16.to_le_bytes()); // reserved
    grp.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    grp.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    grp.push(W as u8);
    grp.push(H as u8);
    grp.push(0); // color count
    grp.push(0); // reserved
    grp.extend_from_slice(&1u16.to_le_bytes()); // planes
    grp.extend_from_slice(&32u16.to_le_bytes()); // bpp
    grp.extend_from_slice(&image_size.to_le_bytes());
    grp.extend_from_slice(&1u16.to_le_bytes()); // nID = 1

    (bmp, grp)
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn pad4(b: &mut Vec<u8>) {
    while b.len() % 4 != 0 {
        b.push(0);
    }
}

/// One node of the VERSIONINFO tree: wLength, wValueLength, wType, key, padding, value, padding, children.
fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend(value_len.to_le_bytes());
    b.extend((text as u16).to_le_bytes());
    b.extend(utf16z(key));
    pad4(&mut b);
    b.extend(value);
    for c in children {
        pad4(&mut b);
        b.extend(c);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn string(key: &str, val: &str) -> Vec<u8> {
    let v = utf16z(val);
    node(key, &v, (v.len() / 2) as u16, true, &[])
}

fn version_info(version: &str) -> Vec<u8> {
    let mut parts = version.split(['.', '-', '+']).map(|p| p.parse::<u16>().unwrap_or(0));
    let (ma, mi, pa) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    let ms = ((ma as u32) << 16) | mi as u32;
    let ls = (pa as u32) << 16;
    let fixed: Vec<u8> = [
        0xFEEF04BD, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, /* VOS_NT_WINDOWS32 */ 1, /* VFT_APP */ 0, 0, 0,
    ]
    .iter()
    .flat_map(|d: &u32| d.to_le_bytes())
    .collect();
    let v4 = format!("{ma}.{mi}.{pa}.0");
    let table = node(
        "040904B0",
        &[],
        0,
        true,
        &[
            string("CompanyName", COMPANY),
            string("FileDescription", DESCRIPTION),
            string("FileVersion", &v4),
            string("InternalName", "GlassShell"),
            string("LegalCopyright", COPYRIGHT),
            string("OriginalFilename", "GlassShell.exe"),
            string("ProductName", PRODUCT),
            string("ProductVersion", version),
            string("Comments", "https://github.com/Salman89007/GlassShell"),
        ],
    );
    let strings = node("StringFileInfo", &[], 0, true, &[table]);
    let translation = node("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let vars = node("VarFileInfo", &[], 0, true, &[translation]);
    node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[strings, vars])
}

/// A COFF object with one `.rsrc` section holding RT_ICON 1, RT_GROUP_ICON 1, RT_VERSION 1,
/// and RT_MANIFEST 1 (language 1033). Each data entry gets an ADDR32NB relocation.
fn rsrc_object(icon_bmp: &[u8], icon_group: &[u8], version: &[u8], manifest: &[u8], machine: u16, reloc_type: u16) -> Vec<u8> {
    fn table(n: u16) -> Vec<u8> {
        let mut t = vec![0; 16];
        t[14..16].copy_from_slice(&n.to_le_bytes());
        t
    }
    fn entry(id: u32, offset: u32, dir: bool) -> Vec<u8> {
        let mut e = id.to_le_bytes().to_vec();
        e.extend((offset | if dir { 0x8000_0000 } else { 0 }).to_le_bytes());
        e
    }
    // Root: 0..48 (16 + 4*8)
    // 4 Type dirs: 48..144 (each 24 bytes: 48, 72, 96, 120)
    // 4 Name dirs: 144..240 (each 24 bytes: 144, 168, 192, 216)
    // 4 Data entries: 240..304 (each 16 bytes: 240, 256, 272, 288)
    // Data payloads: 304..
    let mut s = Vec::new();
    s.extend(table(4));
    s.extend(entry(3, 48, true)); // RT_ICON (ids ascending)
    s.extend(entry(14, 72, true)); // RT_GROUP_ICON
    s.extend(entry(16, 96, true)); // RT_VERSION
    s.extend(entry(24, 120, true)); // RT_MANIFEST

    // Type dirs -> Name id 1
    for name_off in [144u32, 168, 192, 216] {
        s.extend(table(1));
        s.extend(entry(1, name_off, true));
    }
    // Name dirs -> Language 1033 (en-US) -> Data entry
    for data_off in [240u32, 256, 272, 288] {
        s.extend(table(1));
        s.extend(entry(1033, data_off, false));
    }

    let payloads: [&[u8]; 4] = [icon_bmp, icon_group, version, manifest];
    let mut offsets = [0u32; 4];
    let mut cursor = 304u32;
    for (i, p) in payloads.iter().enumerate() {
        offsets[i] = cursor;
        cursor = (cursor + p.len() as u32 + 7) & !7;
    }
    for (at, p) in offsets.iter().zip(payloads.iter()) {
        s.extend(at.to_le_bytes());
        s.extend((p.len() as u32).to_le_bytes());
        s.extend([0; 8]);
    }
    assert_eq!(s.len(), 304);
    for (at, p) in offsets.iter().zip(payloads.iter()) {
        s.resize(*at as usize, 0);
        s.extend(*p);
    }
    while s.len() % 8 != 0 {
        s.push(0);
    }

    let relocs: [u32; 4] = [240, 256, 272, 288];
    let raw_at = 20 + 40;
    let reloc_at = raw_at + s.len();
    let sym_at = reloc_at + relocs.len() * 10;
    let mut o = Vec::new();
    o.extend(machine.to_le_bytes());
    o.extend(1u16.to_le_bytes()); // one section
    o.extend(0u32.to_le_bytes()); // timestamp 0: reproducible builds
    o.extend((sym_at as u32).to_le_bytes());
    o.extend(2u32.to_le_bytes()); // section symbol + its aux record
    o.extend([0; 4]);
    o.extend(b".rsrc\0\0\0");
    o.extend([0; 8]);
    o.extend((s.len() as u32).to_le_bytes());
    o.extend((raw_at as u32).to_le_bytes());
    o.extend((reloc_at as u32).to_le_bytes());
    o.extend([0; 4]);
    o.extend((relocs.len() as u16).to_le_bytes());
    o.extend([0; 2]);
    o.extend([0x40, 0, 0x30, 0xc0]); // initialised data, align 4, read, write
    o.extend(&s);
    for r in relocs {
        o.extend(r.to_le_bytes());
        o.extend(0u32.to_le_bytes()); // symbol 0: the section
        o.extend(reloc_type.to_le_bytes()); // ADDR32NB / DIR32NB
    }
    o.extend(b".rsrc\0\0\0");
    o.extend([0; 4]);
    o.extend(1u16.to_le_bytes());
    o.extend([0, 0, 3, 1]); // static, one aux record
    o.extend((s.len() as u32).to_le_bytes());
    o.extend((relocs.len() as u16).to_le_bytes());
    o.extend([0; 12]);
    o.extend([4, 0, 0, 0]); // empty string table
    o
}
