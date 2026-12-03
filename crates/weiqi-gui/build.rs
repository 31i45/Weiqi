//! 构建脚本：在 Windows 的 release 构建中把 `assets/weiqi.ico` 写进 exe 资源，
//! 让资源管理器（Explorer）显示围棋图标。
//!
//! 这里没有使用 `winres`/`embed-resource`：本机 `rc.exe` 不在 PATH 上，而手写
//! `.res`（PNG 压缩的 RT_ICON + RT_GROUP_ICON）可以避免新增依赖，也不需要探测
//! Windows SDK 路径。`.res` 交给 MSVC 链接器时会被当作普通输入文件处理。

use std::fs;
use std::path::{Path, PathBuf};

/// `RT_ICON` / `RT_GROUP_ICON` 的资源类型号。
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

/// `.res` 中每个资源头部的字节数（含 DataSize 与 HeaderSize 两个字段）。
const RES_HEADER_SIZE: u32 = 32;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/weiqi.ico");

    // 只有 Windows 的 release 构建才嵌图标；其它平台 / debug 构建直接跳过。
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    if std::env::var("PROFILE").as_deref() != Ok("release") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap_or_default());
    let icon = manifest_dir.join("assets").join("weiqi.ico");
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").unwrap_or_default());
    let res = out_dir.join("weiqi-icon.res");

    if let Err(error) = write_res(&icon, &res) {
        panic!("无法生成图标资源 {}：{error}", icon.display());
    }

    let res_arg = res.to_string_lossy().replace('\\', "/");
    println!("cargo:rustc-link-arg-bins={res_arg}");
}

struct IconImage<'a> {
    width: u8,
    height: u8,
    colors: u8,
    planes: u16,
    bit_count: u16,
    bytes: &'a [u8],
}

/// 读取 ICO 中的每个图像条目（本项目的 ico 都是 PNG 压缩条目，Vista+ 支持）。
fn parse_ico(data: &[u8]) -> Result<Vec<IconImage<'_>>, String> {
    if data.len() < 6 {
        return Err(String::from("文件过短"));
    }
    let reserved = u16::from_le_bytes([data[0], data[1]]);
    let kind = u16::from_le_bytes([data[2], data[3]]);
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    if reserved != 0 || kind != 1 || count == 0 {
        return Err(String::from("不是有效的 ICO 文件"));
    }

    let mut images = Vec::with_capacity(count);
    for entry in data[6..].chunks_exact(16).take(count) {
        let size = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let offset = u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| String::from("图像偏移溢出"))?;
        let bytes = data
            .get(offset..end)
            .ok_or_else(|| String::from("图像数据越界"))?;
        images.push(IconImage {
            width: entry[0],
            height: entry[1],
            colors: entry[2],
            planes: u16::from_le_bytes([entry[4], entry[5]]),
            bit_count: u16::from_le_bytes([entry[6], entry[7]]),
            bytes,
        });
    }
    Ok(images)
}

/// 构造 RT_GROUP_ICON 的数据：列出每个子图标的尺寸与资源 id。
fn group_icon(images: &[IconImage<'_>]) -> Vec<u8> {
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (index, image) in images.iter().enumerate() {
        group.push(image.width);
        group.push(image.height);
        group.push(image.colors);
        group.push(0); // reserved
        group.extend_from_slice(&image.planes.to_le_bytes());
        group.extend_from_slice(&image.bit_count.to_le_bytes());
        group.extend_from_slice(&(image.bytes.len() as u32).to_le_bytes());
        group.extend_from_slice(&((index + 1) as u16).to_le_bytes());
    }
    group
}

/// 追加一条以序号命名的资源；资源类型/名称都用序号，因此头部固定为 32 字节。
fn push_resource(buf: &mut Vec<u8>, type_id: u16, name_id: u16, payload: &[u8]) {
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(&RES_HEADER_SIZE.to_le_bytes());
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&type_id.to_le_bytes());
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&name_id.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    buf.extend_from_slice(&0x1010u16.to_le_bytes()); // MemoryFlags（MOVEABLE | DISCARDABLE）
    buf.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId
    buf.extend_from_slice(&0u32.to_le_bytes()); // Version
    buf.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    buf.extend_from_slice(payload);
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

/// `.res` 开头的一条空资源头。`rc.exe` 总会写它，MSVC 的 LINK 也依赖首个
/// `DataSize == 0` 的头来识别 RES 文件格式（缺少时直接报 LNK1136）。
fn push_null_entry(buf: &mut Vec<u8>) {
    buf.extend_from_slice(&0u32.to_le_bytes()); // DataSize
    buf.extend_from_slice(&RES_HEADER_SIZE.to_le_bytes()); // HeaderSize
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // type = 0
    buf.extend_from_slice(&0xFFFFu16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // name = 0
    buf.extend_from_slice(&[0u8; 16]); // DataVersion/MemoryFlags/LanguageId/Version/Characteristics
}

fn write_res(icon: &Path, out: &Path) -> Result<(), String> {
    let data = fs::read(icon).map_err(|error| format!("读取失败：{error}"))?;
    let images = parse_ico(&data)?;

    let mut res = Vec::new();
    push_null_entry(&mut res);
    for (index, image) in images.iter().enumerate() {
        push_resource(&mut res, RT_ICON, (index + 1) as u16, image.bytes);
    }
    push_resource(&mut res, RT_GROUP_ICON, 1, &group_icon(&images));

    fs::write(out, &res).map_err(|error| format!("写入失败：{error}"))
}
