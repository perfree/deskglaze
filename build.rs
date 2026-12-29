use std::path::PathBuf;

use embed_manifest::{embed_manifest, new_manifest};

// 在构建机上生成与原来相同的着色器，首次动画不再加载 HLSL 编译器。
#[cfg(windows)]
fn compile_genie() {
    use windows::core::s;
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    let src = include_bytes!("src/genie.hlsl");
    let dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    for (entry, profile, name) in [(s!("vs"), s!("vs_4_0"), "genie.vs"), (s!("ps"), s!("ps_4_0"), "genie.ps")] {
        let mut blob = None;
        unsafe {
            D3DCompile(src.as_ptr().cast(), src.len(), None, None, None, entry, profile, 0, 0, &mut blob, None).expect(name);
            let blob = blob.expect(name);
            let code = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            std::fs::write(dir.join(name), code).expect(name);
        }
    }
    println!("cargo:rustc-cfg=genie_bytecode");
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(genie_bytecode)");
    println!("cargo:rerun-if-changed=src/genie.hlsl");
    #[cfg(windows)]
    compile_genie();
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // 默认清单：asInvoker（不提权）+ PerMonitorV2 DPI + UTF-8 + 长路径
        embed_manifest(new_manifest("DeskGlaze")).expect("manifest");
        if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            let ico = std::fs::read("assets/deskglaze.ico").expect("read assets/deskglaze.ico");
            let res = pack_icon_res(&ico).expect("invalid assets/deskglaze.ico");
            let path = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("icon.res");
            std::fs::write(&path, res).expect("write icon.res");
            println!("cargo:rustc-link-arg-bins={}", path.display());
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/deskglaze.ico");
}

/// 将 .ico 打包为标准 32 位 Windows .res（RT_ICON + RT_GROUP_ICON #1），供 MSVC link.exe 嵌入主程序
fn pack_icon_res(ico: &[u8]) -> Result<Vec<u8>, &'static str> {
    if ico.len() < 6 {
        return Err("ico header truncated");
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let res_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || res_type != 1 || count == 0 {
        return Err("invalid ico header");
    }
    let dir_end = 6usize.checked_add(count * 16).ok_or("ico directory overflow")?;
    if ico.len() < dir_end {
        return Err("ico directory truncated");
    }

    let mut res = Vec::with_capacity(ico.len() + 256);
    // 32 位 .res 文件标识头（DataSize=0, HeaderSize=32, Type=0, Name=0）
    push_res_record(&mut res, 0, 0, 0, &[]);

    // GRPICONDIR (6 字节) + N * GRPICONDIRENTRY (14 字节)
    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(count as u16).to_le_bytes());

    for i in 0..count {
        let entry = &ico[6 + i * 16..6 + (i + 1) * 16];
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset.checked_add(size).ok_or("ico image overflow")?;
        if size == 0 || end > ico.len() {
            return Err("ico image out of bounds");
        }
        let icon_id = (i + 1) as u16;
        // RT_ICON = 3, MemoryFlags = MOVEABLE(0x10) | PURE(0x20) | DISCARDABLE(0x1000)
        push_res_record(&mut res, 3, icon_id, 0x1030, &ico[offset..end]);
        group.extend_from_slice(&entry[0..12]);
        group.extend_from_slice(&icon_id.to_le_bytes());
    }

    // RT_GROUP_ICON = 14, ID = 1（资源管理器与快捷方式默认读取的首个图标组）
    push_res_record(&mut res, 14, 1, 0x1030, &group);
    Ok(res)
}

fn push_res_record(out: &mut Vec<u8>, type_id: u16, name_id: u16, mem_flags: u16, data: &[u8]) {
    let data_len = u32::try_from(data.len()).expect("resource too large");
    out.extend_from_slice(&data_len.to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // TYPE ordinal marker
    out.extend_from_slice(&type_id.to_le_bytes()); // TYPE ID
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // NAME ordinal marker
    out.extend_from_slice(&name_id.to_le_bytes()); // NAME ID
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&0u16.to_le_bytes()); // LanguageId (LANG_NEUTRAL)
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    let pad = (4 - (data.len() % 4)) % 4;
    out.resize(out.len() + pad, 0);
}
