use std::ffi::{CString, c_void};
use std::{env, fs, ptr, slice};

fn main() {
    println!("cargo:rerun-if-changed=assets/vdee.ico");
    let mut r = winresource::WindowsResource::new();
    r.set_icon_with_id("assets/vdee.ico", "1");
    r.set("FileDescription", "VDEE");
    r.set("ProductName", "VDEE (V-DEE)");
    r.compile().expect("the Windows resource compiler (rc.exe) is needed for the icon");

    println!("cargo:rerun-if-changed=src/stage.hlsl");
    let source = fs::read("src/stage.hlsl").unwrap();
    for entry in ["vs", "all_vs", "ps", "plain_ps", "quarter_ps", "across_ps", "down_ps"] {
        let target = if entry.ends_with("vs") { "vs_5_0" } else { "ps_5_0" };
        fs::write(format!("{}/{entry}.bin", env::var("OUT_DIR").unwrap()), compile(&source, entry, target)).unwrap();
    }
}

// The graphics compiler is a part of Windows, so nothing has to be installed, and the program itself never needs it.
#[link(name = "d3dcompiler_47", kind = "raw-dylib")]
unsafe extern "system" {
    fn D3DCompile(
        source: *const u8, length: usize, name: *const i8, macros: *const c_void, include: *const c_void, entry: *const i8,
        target: *const i8, flags: u32, more: u32, code: *mut *mut Blob, messages: *mut *mut Blob,
    ) -> i32;
}

/// A piece of memory with the methods every COM object has, then its place and its size.
#[repr(C)]
struct Blob(*const [extern "system" fn(*mut Blob) -> usize; 5]);

fn compile(source: &[u8], entry: &str, target: &str) -> Vec<u8> {
    let (mut code, mut messages) = (ptr::null_mut::<Blob>(), ptr::null_mut::<Blob>());
    let (name, target) = (CString::new(entry).unwrap(), CString::new(target).unwrap());
    const OPTIMIZE: u32 = 1 << 15;
    unsafe {
        let result = D3DCompile(
            source.as_ptr(), source.len(), ptr::null(), ptr::null(), ptr::null(), name.as_ptr(), target.as_ptr(), OPTIMIZE, 0,
            &mut code, &mut messages,
        );
        let bytes = |b: *mut Blob| slice::from_raw_parts(((*(*b).0)[3])(b) as *const u8, ((*(*b).0)[4])(b));
        if result < 0 {
            panic!("stage.hlsl, {entry}: {}", if messages.is_null() { "".into() } else { String::from_utf8_lossy(bytes(messages)) });
        }
        bytes(code).to_vec()
    }
}
