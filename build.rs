use std::path::{Path, PathBuf};

fn main() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"),
        );
        let manifest = manifest_dir.join("att.exe.manifest");
        println!("cargo::rerun-if-changed={}", manifest.display());
        println!("cargo::rustc-link-arg-bin=att=/MANIFEST:EMBED,ID=1");
        println!(
            "cargo::rustc-link-arg-bin=att=/MANIFESTINPUT:{}",
            manifest.display()
        );
        println!("cargo::rustc-link-arg-bin=att=/STACK:2097152");

        // 将多尺寸 Windows ICO 直接打包为标准 32 位 .res 资源并链接进 att.exe
        let ico_path = manifest_dir.join("assets").join("att.ico");
        println!("cargo::rerun-if-changed={}", ico_path.display());
        let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
        let res_path = out_dir.join("att_icon.res");
        write_icon_res(&ico_path, &res_path);
        println!("cargo::rustc-link-arg-bin=att={}", res_path.display());
    }
}

/// 将标准 `.ico` 文件编码为 Win32 32 位 `.res` 资源文件（含全部 `RT_ICON` 与主 `RT_GROUP_ICON`）。
fn write_icon_res(ico_path: &Path, res_path: &Path) {
    let ico = std::fs::read(ico_path)
        .unwrap_or_else(|err| panic!("failed to read icon `{}`: {err}", ico_path.display()));
    assert!(ico.len() >= 6, "invalid ICO: header truncated");
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let ico_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    assert!(
        reserved == 0 && ico_type == 1 && count > 0,
        "invalid ICO header: reserved={reserved}, type={ico_type}, count={count}"
    );
    let dir_end = 6 + count * 16;
    assert!(ico.len() >= dir_end, "invalid ICO: directory truncated");

    let mut res = Vec::with_capacity(ico.len() + 256);
    // Win32 32 位 .res 文件开头的 32 字节空资源头标记
    append_res_entry(&mut res, 0, 0, 0, 0, &[]);

    // 构造主图标组（RT_GROUP_ICON = 14, ID = 1）与逐帧图标资源（RT_ICON = 3, ID = 1..=count）
    let mut group_data = Vec::with_capacity(6 + count * 14);
    group_data.extend_from_slice(&0u16.to_le_bytes());
    group_data.extend_from_slice(&1u16.to_le_bytes());
    group_data.extend_from_slice(&(count as u16).to_le_bytes());

    for idx in 0..count {
        let entry = &ico[6 + idx * 16..6 + (idx + 1) * 16];
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let image_offset =
            u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let image_end = image_offset
            .checked_add(bytes_in_res)
            .expect("ICO entry offset overflow");
        assert!(image_end <= ico.len(), "invalid ICO: image out of bounds");

        let icon_id = (idx + 1) as u16;
        append_res_entry(
            &mut res,
            3,
            icon_id,
            0x1030,
            0x0000,
            &ico[image_offset..image_end],
        );

        // GRPICONDIRENTRY（14 字节）：前 12 字节与 ICONDIRENTRY 一致，末尾 2 字节为资源 ID
        group_data.extend_from_slice(&entry[0..12]);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    append_res_entry(&mut res, 14, 1, 0x1030, 0x0000, &group_data);
    std::fs::write(res_path, res)
        .unwrap_or_else(|err| panic!("failed to write res `{}`: {err}", res_path.display()));
}

fn append_res_entry(
    buf: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    memory_flags: u16,
    language_id: u16,
    data: &[u8],
) {
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
    buf.extend_from_slice(&32u32.to_le_bytes());
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&type_id.to_le_bytes());
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&name_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    buf.extend_from_slice(&memory_flags.to_le_bytes());
    buf.extend_from_slice(&language_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // Version
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(data);
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}
