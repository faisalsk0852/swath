//! Writes the icon and the manifest into a resource file (.res), which the linker takes as it is.
//! There is no `windres` or `rc.exe` here, and the format is only a header before each block.
#[path = "src/mark.rs"]
mod mark;

const MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity type="win32" name="Swath" version="1.0.0.0"/>
  <dependency><dependentAssembly>
    <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0"
      processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
  </dependentAssembly></dependency>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
  </windowsSettings></application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
</assembly>
"#;

const ICON: u16 = 3;
const ICON_GROUP: u16 = 14;
const MANIFEST_TYPE: u16 = 24;

fn main() {
    // The Mac has its icon and all of this in the bundle, see tools/mac.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = Vec::new();
    add(&mut res, 0, 0, &[]); // An empty first block marks the 32-bit format.
    let sizes = [16u32, 20, 24, 32, 40, 48, 64, 256];
    let mut group = Vec::from([0, 1, sizes.len() as u16].map(u16::to_le_bytes).as_flattened());
    for (i, size) in sizes.into_iter().enumerate() {
        let image = bitmap(size);
        let side = size as u8; // 256 is written as 0.
        group.extend([side, side, 0, 0, 1, 0, 32, 0]);
        group.extend((image.len() as u32).to_le_bytes());
        group.extend((i as u16 + 1).to_le_bytes());
        add(&mut res, ICON, i as u16 + 1, &image);
    }
    add(&mut res, ICON_GROUP, 1, &group);
    add(&mut res, MANIFEST_TYPE, 1, MANIFEST.as_bytes());

    let out = std::path::Path::new(&std::env::var_os("OUT_DIR").unwrap()).join("swath.res");
    std::fs::write(&out, res).expect("write the resource file");
    println!("cargo:rustc-link-arg-bins={}", out.display());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/mark.rs");
}

/// One resource: RESOURCEHEADER, then the data, each filled up to 4 bytes.
fn add(res: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for v in [0xFFFF, kind, 0xFFFF, id, 0, 0, 0, if kind == 0 { 0 } else { 0x409 }, 0, 0, 0, 0] {
        res.extend(v.to_le_bytes());
    }
    res.extend(data);
    res.resize(res.len().next_multiple_of(4), 0);
}

/// An icon image: BITMAPINFOHEADER, the pixels from the bottom up, and an unused 1-bit mask.
fn bitmap(size: u32) -> Vec<u8> {
    let mask = (size.div_ceil(32) * 4 * size) as usize;
    let mut out = Vec::new();
    for v in [40, size, size * 2, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
        out.extend(v.to_le_bytes());
    }
    for row in mark::icon(size).chunks(size as usize * 4).rev() {
        for p in row.chunks(4) {
            out.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    out.resize(out.len() + mask, 0);
    out
}
