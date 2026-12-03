//! Windows 下的控制台输出。
//!
//! release 构建的 `weiqi-gui.exe` 使用 `windows` 子系统（见 `main.rs` 顶部属性），
//! 因此没有由系统自动创建的控制台，`println!`/`eprintln!` 写入的 stdout/stderr
//! 句柄在双击启动时是无效的。为了让 `--version`/`--help` 在终端、管道、重定向
//! 场景下都能正常输出，同时在双击时保持静默，这里统一走 Win32 的句柄写入。
//!
//! 本模块是 workspace 内唯一允许 `unsafe` 的位置（workspace lint `unsafe_code = "deny"`）：
//! 需要直接调用 `GetStdHandle`/`WriteFile`/`AttachConsole`/`CreateFileW` 这几个
//! Win32 API，标准库没有稳定且零依赖的等价封装。所有 `unsafe` 块都只做系统调用，
//! 传入的句柄来自系统 API，缓冲区指针与长度在本模块内保证有效。
#![allow(unsafe_code)]

use std::ffi::c_void;

/// Win32 的 `HANDLE`。指针宽度整数，ABI 与 `*mut c_void` 一致。
type Handle = isize;

const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
const ATTACH_PARENT_PROCESS: u32 = -1i32 as u32;
const INVALID_HANDLE_VALUE: Handle = -1;

const GENERIC_WRITE: u32 = 0x4000_0000;
const FILE_SHARE_READ: u32 = 0x0000_0001;
const FILE_SHARE_WRITE: u32 = 0x0000_0002;
const OPEN_EXISTING: u32 = 3;

/// `CONOUT$` 的 UTF-16 字面量（以 0 结尾）。
const CONOUT: [u16; 8] = [0x43, 0x4F, 0x4E, 0x4F, 0x55, 0x54, 0x24, 0];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(std_handle: u32) -> Handle;
    fn AttachConsole(process_id: u32) -> i32;
    fn CreateFileW(
        file_name: *const u16,
        desired_access: u32,
        share_mode: u32,
        security_attributes: *mut c_void,
        creation_disposition: u32,
        flags_and_attributes: u32,
        template_file: Handle,
    ) -> Handle;
    fn WriteFile(
        file: Handle,
        buffer: *const u8,
        bytes_to_write: u32,
        bytes_written: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}

/// 向标准输出写文本（UTF-8 字节）。没有控制台时静默丢弃。
pub fn write_stdout(text: &str) {
    write(STD_OUTPUT_HANDLE, text);
}

/// 向标准错误写文本（UTF-8 字节）。没有控制台时静默丢弃。
pub fn write_stderr(text: &str) {
    write(STD_ERROR_HANDLE, text);
}

fn write(which: u32, text: &str) {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return;
    }
    let Some(handle) = output_handle(which) else {
        return;
    };
    write_all(handle, bytes);
}

/// 优先使用继承/重定向得到的标准句柄；若无效则尝试附加父进程控制台。
fn output_handle(which: u32) -> Option<Handle> {
    // SAFETY: GetStdHandle 只是读取内核记录的标准句柄，参数是文档规定的常量。
    let handle = unsafe { GetStdHandle(which) };
    if handle != 0 && handle != INVALID_HANDLE_VALUE {
        return Some(handle);
    }

    // 双击启动或父进程没有控制台时 AttachConsole 会失败，此时保持静默。
    // SAFETY: ATTACH_PARENT_PROCESS 是文档规定的常量 -1，不涉及指针。
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return None;
    }

    // SAFETY: 同上的 GetStdHandle 调用；附加成功后标准句柄可能已可用。
    let handle = unsafe { GetStdHandle(which) };
    if handle != 0 && handle != INVALID_HANDLE_VALUE {
        return Some(handle);
    }

    // SAFETY: CONOUT 是静态的、以 0 结尾的 UTF-16 字符串，生命周期覆盖调用；
    // 其余参数均为常量或空指针，CreateFileW 不会保留该指针。
    let handle = unsafe {
        CreateFileW(
            CONOUT.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            0,
            0,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        None
    } else {
        Some(handle)
    }
}

fn write_all(handle: Handle, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let len = bytes.len().min(1 << 20) as u32;
        let mut written = 0u32;
        // SAFETY: bytes 是函数内持有、长度为 len 的有效只读缓冲区；written 指向栈上
        // 有效变量；overlapped 为空表示同步写入；handle 来自上方的系统 API。
        let ok = unsafe {
            WriteFile(
                handle,
                bytes.as_ptr(),
                len,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 || written == 0 {
            return;
        }
        bytes = &bytes[written as usize..];
    }
}
