//! A web page as a moving picture, for the video only. The browser that is a part of Windows 11 (WebView2) draws the page into a
//! visual that belongs to no window, and Windows.Graphics.Capture films that visual.
//!
//! WebView2's own loader would be one more file to ship. All it does is to look up the browser and to call one function of it.

use crate::config::{Config, taken_over};
use crate::engine::spawn;
use crate::reel::Shelf;
use crate::ring::SEC;
use crate::video::{Filming, texture};
use std::cell::Cell;
use std::ffi::c_void;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering::*};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Graphics::Capture::*;
use windows::Graphics::SizeInt32;
use windows::UI::Composition::{Compositor, ContainerVisual};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::GetThreadId;
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::Shell::UrlCreateFromPathW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PCWSTR, PWSTR, Result, s, w};
use windows_numerics::Vector2;

/// A page as scenes use it: opened once, however many of them show it.
pub struct Page(Mutex<Shown>);

struct Shown {
    /// Always there until the end.
    web: Option<Web>,
    size: (u32, u32),
    last: Option<Picture>,
}

/// A picture, its number and its size.
pub type Picture = (ID3D11Texture2D, u32, (u32, u32));

impl Page {
    /// `typed`: the address as people write it. `nth`: another number for every page with this address that is open at the same
    /// time in another size. `clear`: without the page's own background.
    pub fn open(device: &ID3D11Device, typed: &str, nth: usize, clear: bool, size: (u32, u32)) -> Result<Arc<Page>> {
        static OPEN: Shelf<Page> = Shelf::new();
        let url = address(typed);
        let page = OPEN.get(device.as_raw() as usize, &format!("{nth} {clear} {url}"), || {
            Ok(Page(Mutex::new(Shown { web: Some(Web::open(device, &url, clear, size, &folder())?), size, last: None })))
        })?;
        let mut shown = page.0.lock().unwrap();
        if std::mem::replace(&mut shown.size, size) != size
            && let Some(web) = &mut shown.web
        {
            web.resize(size);
        }
        drop(shown);
        Ok(page)
    }

    /// The newest picture.
    pub fn picture(&self) -> Option<Picture> {
        let mut shown = self.0.lock().unwrap();
        if let Some((texture, size)) = shown.web.as_mut().and_then(Web::picture) {
            shown.last = Some((texture, shown.last.as_ref().map_or(0, |l| l.1 + 1), size));
        }
        shown.last.clone()
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let web = self.0.get_mut().unwrap().web.take();
        // Whoever lets go of a page has a video to draw, and a browser takes its time.
        spawn("web end", move || drop(web));
    }
}

/// Where pages keep their cookies and caches.
fn folder() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA").filter(|_| std::env::var_os("VDEE_HOME").is_none()) {
        Some(local) => taken_over(Path::new(&local)),
        None => Config::home(),
    }
    .join("web")
}

/// As the browser wants it: people leave out "https://", or mean a file.
pub fn address(typed: &str) -> String {
    let typed = typed.trim().trim_matches('"');
    if typed.as_bytes().get(1) == Some(&b':') || typed.starts_with(r"\\") {
        let (mut url, mut length) = ([0u16; 2084], 2084);
        if unsafe { UrlCreateFromPathW(&HSTRING::from(typed), PWSTR(url.as_mut_ptr()), &mut length, 0) }.is_ok() {
            return String::from_utf16_lossy(&url[..length as usize]);
        }
    }
    let begins = |with: &[&str]| with.iter().any(|w| typed.starts_with(w));
    match () {
        _ if typed.contains("://") || begins(&["about:", "data:"]) => typed.into(),
        // Programs on this PC that make such pages do so without a certificate.
        _ if begins(&["localhost", "127.", "192.168."]) => format!("http://{typed}"),
        _ => format!("https://{typed}"),
    }
}

/// A page that runs. It lives on a thread of its own, so the owner needs no message loop and may be in any COM apartment.
struct Web {
    // The stage goes last: what belongs to its thread must be given back while that still runs.
    filming: Filming,
    /// The picture handed out last. Windows leaves it alone while it is here.
    held: Option<Direct3D11CaptureFrame>,
    root: ContainerVisual,
    stage: Stage,
    device: ID3D11Device,
}

impl Web {
    /// Opens the page and returns at once; the page is in the pictures about 0.7 s later, before that they are empty. An error means
    /// that this PC has no such browser or that the folder cannot be used. Whatever fails later is tried again without a word: a
    /// browser that crashed after 2 s and more, a page that could not be reached whenever the browser thinks fit.
    ///
    /// `device` must be told that several threads use it (`ID3D11Multithread`). `data` is the full path of the folder for cookies and
    /// caches; pages that are open at the same time may share it and then also share the browser.
    fn open(device: &ID3D11Device, url: &str, clear: bool, size: (u32, u32), data: &Path) -> Result<Web> {
        let create = runtime()?;
        usable(data)?;
        let size = whole(size);
        let wish = Arc::new(Mutex::new(Wish { url: url.into(), clear, size, end: false }));
        let (tell, hear) = channel();
        let (theirs, data) = (wish.clone(), data.to_path_buf());
        let join = std::thread::Builder::new().name("web".into()).spawn(move || browse(create, &data, &theirs, tell));
        let stage = Stage { wish, thread: Some(join.map_err(|_| Error::from(E_OUTOFMEMORY))?) };
        let root = hear.recv().map_err(|_| Error::from(E_FAIL))??;
        Ok(Web { filming: film(device, &root, size)?, held: None, root, stage, device: device.clone() })
    }

    /// The newest picture, if one came since the last call. Blue, green, red, alpha, with the alpha already multiplied in. It stays
    /// as it is until the next one is handed out. A page that does not move sends none. Only three wait here, so whoever has not
    /// asked for a while gets an old one first.
    fn picture(&mut self) -> Option<(ID3D11Texture2D, (u32, u32))> {
        let mut newest = None;
        while let Ok(frame) = self.filming.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        let frame = newest?;
        let (picture, size) = (texture(&frame).ok()?, frame.ContentSize().ok()?);
        self.held = Some(frame);
        Some((picture, (size.Width as u32, size.Height as u32)))
    }

    /// The first pictures of the new size may still show the page in its old one. Takes about 12 ms, too long for every step
    /// of a mouse that drags.
    fn resize(&mut self, size: (u32, u32)) {
        let size = whole(size);
        self.stage.want(|w| w.size = size);
        let _ = self.root.SetSize(extent(size));
        // What films a visual keeps the size it began with.
        if let Ok(filming) = film(&self.device, &self.root, size) {
            (self.filming, self.held) = (filming, None);
        }
    }
}

fn whole((width, height): (u32, u32)) -> SizeInt32 {
    SizeInt32 { Width: width.clamp(1, 16384) as i32, Height: height.clamp(1, 16384) as i32 }
}

fn extent(size: SizeInt32) -> Vector2 {
    Vector2 { X: size.Width as f32, Y: size.Height as f32 }
}

fn film(device: &ID3D11Device, root: &ContainerVisual, size: SizeInt32) -> Result<Filming> {
    // One picture is with the owner while two take turns. Unasked Windows leaves 16 ms between two pictures, and so drops
    // every second one of a screen with 60 a second.
    let filming = Filming::new(device, &GraphicsCaptureItem::CreateFromVisual(root)?, size, 3, false, SEC / 120)?;
    filming.roll()?;
    Ok(filming)
}

// ---- the thread of the page ----

struct Stage {
    wish: Arc<Mutex<Wish>>,
    thread: Option<JoinHandle<()>>,
}

/// What the owner wants to see. The thread compares it with what it shows.
#[derive(Clone)]
struct Wish {
    url: HSTRING,
    /// Without its own background.
    clear: bool,
    size: SizeInt32,
    end: bool,
}

impl Stage {
    fn want(&self, change: impl FnOnce(&mut Wish)) {
        change(&mut self.wish.lock().unwrap());
        if let Some(thread) = &self.thread {
            let _ = unsafe { PostThreadMessageW(GetThreadId(HANDLE(thread.as_raw_handle())), WM_NULL, WPARAM(0), LPARAM(0)) };
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        self.want(|w| w.end = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// CreateWebViewEnvironmentWithOptionsInternal(true, 0 = the installed browser, folder for its data, options, whom to tell)
type Create = unsafe extern "system" fn(bool, i32, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;

/// Finds the browser as WebView2's own loader does: installed for this user or for everybody.
fn runtime() -> Result<Create> {
    installed(HKEY_CURRENT_USER).or_else(|_| installed(HKEY_LOCAL_MACHINE))
}

fn installed(root: HKEY) -> Result<Create> {
    let key = w!(r"Software\Microsoft\EdgeUpdate\ClientState\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}");
    let flags = RRF_RT_REG_SZ | RRF_SUBKEY_WOW6432KEY;
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    unsafe {
        RegGetValueW(root, key, w!("EBWebView"), flags, None, Some(text.as_mut_ptr() as _), Some(&mut size)).ok()?;
        let folder = PCWSTR(text.as_ptr()).to_hstring();
        let library = LoadLibraryW(&HSTRING::from(format!(r"{folder}\EBWebView\x64\EmbeddedBrowserWebView.dll")))?;
        let create = GetProcAddress(library, s!("CreateWebViewEnvironmentWithOptionsInternal")).ok_or_else(Error::from_thread)?;
        Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, Create>(create))
    }
}

/// About a folder that it cannot use the browser complains with a message on the screen, so we look before it does.
fn usable(data: &Path) -> Result<()> {
    let folder = data.join("EBWebView");
    std::fs::create_dir_all(&folder)?;
    let (add_file, backup_semantics) = (2, 0x0200_0000);
    std::fs::OpenOptions::new().access_mode(add_file).custom_flags(backup_semantics).open(folder)?;
    Ok(())
}

fn browse(create: Create, data: &Path, wish: &Mutex<Wish>, tell: Sender<Result<ContainerVisual>>) {
    let set = || unsafe {
        let options = DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        };
        let queue = CreateDispatcherQueueController(options)?;
        let root = Compositor::new()?.CreateContainerVisual()?;
        root.SetSize(extent(wish.lock().unwrap().size))?;
        Ok((queue, root))
    };
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    match set() {
        Err(e) => drop(tell.send(Err(e))),
        Ok((queue, root)) => {
            let _ = tell.send(Ok(root.clone()));
            let mut pause = 1;
            loop {
                let start = Instant::now();
                let end = host(create, data, &root, wish);
                let _ = root.Children().and_then(|c| c.RemoveAll());
                if end.is_ok() {
                    break;
                }
                // A browser that does not start or a page that always ends it should not keep the PC busy with trying.
                pause = if start.elapsed().as_secs() > 60 { 2 } else { 60.min(pause * 2) };
                let again = Instant::now() + Duration::from_secs(pause);
                while !wish.lock().unwrap().end && Instant::now() < again {
                    pump(1000);
                }
            }
            drop(root);
            if let Ok(end) = queue.ShutdownQueueAsync() {
                for _ in 0..100 {
                    if end.Status().is_ok_and(|s| s.0 != 0) {
                        break;
                    }
                    pump(10);
                }
            }
        }
    }
    unsafe { CoUninitialize() };
}

/// Closes the page however we leave.
struct Opened(IUnknown);
impl Drop for Opened {
    fn drop(&mut self) {
        let _ = unsafe { call0(&self.0, 24) }; // Close
    }
}

struct Parent(HWND);
impl Drop for Parent {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

/// One life of the browser: until the owner leaves (Ok) or the browser does (Err).
fn host(create: Create, data: &Path, root: &ContainerVisual, wish: &Mutex<Wish>) -> Result<()> {
    if wish.lock().unwrap().end {
        return Ok(());
    }
    usable(data)?;
    let data = HSTRING::from(data);
    let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    unsafe {
        // Next to its parent the browser keeps a window of its own: fully transparent, in no list of windows and never active, but
        // the page stops when it is hidden. Out here it is not even under the mouse or above a game.
        let parent = Parent(CreateWindowExW(ex, w!("Static"), None, WS_POPUP, -32000, -32000, 0, 0, None, None, None, None)?);
        let environment = answer(0x4e8a3389_c9d8_4bd2_b6b5_124fee6cc14d, |tell| {
            // Nobody will ever click on the page to allow it a sound, or scroll it. The browser takes these words from here if it is
            // given no object with options. Pages that share a folder must all say the same.
            static ALONE: Mutex<()> = Mutex::new(());
            let _alone = ALONE.lock();
            let name = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
            std::env::set_var(name, "--autoplay-policy=no-user-gesture-required --hide-scrollbars");
            let started = create(true, 0, PCWSTR(data.as_ptr()), null_mut(), tell).ok();
            std::env::remove_var(name);
            started
        })?;
        let environment = face(&environment, 0x80a22ae3_be7c_4ce2_afe1_5a50056cdeeb)?; // ICoreWebView2Environment3
        // CreateCoreWebView2CompositionController
        let page = answer(0x02fab84b_1428_4fb7_ad45_1b2e64736184, |tell| call2(&environment, 9, parent.0, tell))?;
        let control = Opened(face(&page, 0xf9614724_5d2b_41dc_aef7_73d62b51543b)?); // ICoreWebView2Controller3
        let control = &control.0;
        call(&page, 4, root.as_raw())?; // put_RootVisualTarget
        call(control, 27, 0u32)?; // put_DefaultBackgroundColor: nothing
        call(control, 31, 0i32)?; // put_ShouldDetectMonitorScaleChanges
        call(control, 29, 1f64)?; // put_RasterizationScale
        let mut size = wish.lock().unwrap().size;
        call(control, 6, bounds(size))?; // put_Bounds
        call(control, 4, 1i32)?; // put_IsVisible
        let view = face(&get(control, 25)?, 0x7a626017_28be_49b2_b865_3ba2b3522d90)?; // get_CoreWebView2 as ICoreWebView2_18
        let settings = get(&view, 3)?; // get_Settings
        call(&settings, 8, 0i32)?; // put_AreDefaultScriptDialogsEnabled
        call(&settings, 20, 0i32)?; // put_IsBuiltInErrorPageEnabled

        // The page cannot ask anybody anything, and whatever it opens would be on the screen.
        for (add, kind, put, value) in [
            (44, 0xd4c185fe_c81c_4989_97af_2d3fa7ab5651, 6, 1), // NewWindowRequested: put_Handled
            (23, 0x15e1c6a3_c72a_4df3_91d7_d097fbec6bfd, 7, 2), // PermissionRequested: put_State, denied
            (75, 0xefedc989_c396_41ca_83f7_07f845a55724, 5, 1), // DownloadStarting: put_Cancel
            (77, 0xd7175ba2_bcc3_11eb_8529_0242ac130003, 11, 1), // ClientCertificateRequested: put_Cancel
            (97, 0x58b4d6c2_18d4_497e_b39b_9a96533fa278, 7, 1), // BasicAuthenticationRequested: put_Cancel
            (117, 0x74f712e0_8165_43a9_a13f_0cce597e75df, 7, 1), // LaunchingExternalUriScheme: put_Cancel
        ] {
            on(&view, add, kind, move |what| _ = call(what, put, value))?;
        }
        // The first two would be drawn into the page and stay there, the second one with small pictures of all open windows. The third
        // is Windows' own window for passkeys, and the last the browser's page about an error, which would cover the video.
        let refuse = HSTRING::from(
            "{ const no = () => Promise.reject(new DOMException('', 'NotAllowedError'))
               print = () => {}
               if (window.MediaDevices) MediaDevices.prototype.getDisplayMedia = no
               if (window.CredentialsContainer) CredentialsContainer.prototype.get = CredentialsContainer.prototype.create = no
               const style = location.protocol == 'chrome-error:' ? 'html { display: none !important }' : '$style'
               if (style) {
                   const sheet = new CSSStyleSheet()
                   sheet.replaceSync(style)
                   document.adoptedStyleSheets = [sheet]
               } }"
            .replace("$style", if wish.lock().unwrap().clear { "html, body { background: none !important }" } else { "" }),
        );
        // A page that is opened before the browser says that the script is in place may go without it.
        let ready = Rc::new(Cell::new(false));
        let tell = ready.clone();
        let notice = Notice::new(0xb99369f3_9b11_47b5_bc6f_8e7895fcea17, move |_, _| tell.set(true));
        call2(&view, 27, refuse.as_ptr(), notice.as_raw())?; // AddScriptToExecuteOnDocumentCreated
        let failed = Rc::new(Cell::new(false));
        let tell = failed.clone();
        on(&view, 25, 0x79e0aea4_990b_42d9_aa1d_0fcc2e5bc7f1, move |what| {
            let mut kind = 0i32;
            let _ = call(what, 3, &mut kind as *mut i32); // get_ProcessFailedKind
            // The browser, the page or a part of the page. All others the browser replaces by itself.
            tell.set(tell.get() || matches!(kind, 0 | 1 | 3));
        })?;
        let mut visited = false;
        loop {
            let next = wish.lock().unwrap().clone();
            if next.end {
                return Ok(());
            }
            if failed.get() {
                return Err(E_ABORT.into());
            }
            if next.size != size {
                size = next.size;
                call(control, 6, bounds(size))?; // put_Bounds
            }
            if ready.get() && !std::mem::replace(&mut visited, true) {
                // Navigate. Not an address at all: rather nothing than the page from before.
                call(&view, 5, next.url.as_ptr()).or_else(|_| call(&view, 5, w!("about:blank")))?;
            }
            // The owner wakes us with a message, but somebody else's loop on this thread may swallow it.
            pump(1000);
        }
    }
}

fn bounds(size: SizeInt32) -> RECT {
    RECT { left: 0, top: 0, right: size.Width, bottom: size.Height }
}

/// Starts something that the browser finishes later and waits for the result.
fn answer(kind: u128, start: impl FnOnce(*mut c_void) -> Result<()>) -> Result<IUnknown> {
    let mailbox = Rc::new(Cell::new(None));
    let post = mailbox.clone();
    let tell = Notice::new(kind, move |code, object| {
        let object = unsafe { IUnknown::from_raw_borrowed(&object) }.cloned();
        post.set(Some(HRESULT(code as i32).ok().and(object.ok_or(E_POINTER.into()))));
    });
    start(tell.as_raw())?;
    let limit = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(result) = mailbox.take() {
            return result;
        }
        // Also when the owner has left meanwhile: a browser that is given up while it starts stays behind for ever, asleep. On a
        // busy PC it takes seconds.
        if Instant::now() >= limit {
            return Err(E_ABORT.into());
        }
        pump(100);
    }
}

/// Waits for messages of this thread, at most this long, and hands them out.
fn pump(ms: u32) {
    unsafe {
        let mut m = MSG::default();
        MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&m);
        }
    }
}

// ---- WebView2's interfaces ----

// A method is called by its place in the interface, counted from QueryInterface = 0 in the order of WebView2.idl. Interfaces that
// were published never change: new methods come in new interfaces, which begin with all the old ones.

unsafe fn method<F: Copy>(object: &IUnknown, place: usize) -> F {
    unsafe { std::mem::transmute_copy(&*(*(object.as_raw() as *const *const *const c_void)).add(place)) }
}
unsafe fn call0(object: &IUnknown, place: usize) -> Result<()> {
    unsafe { method::<unsafe extern "system" fn(*mut c_void) -> HRESULT>(object, place)(object.as_raw()).ok() }
}
unsafe fn call<A>(object: &IUnknown, place: usize, a: A) -> Result<()> {
    unsafe { method::<unsafe extern "system" fn(*mut c_void, A) -> HRESULT>(object, place)(object.as_raw(), a).ok() }
}
unsafe fn call2<A, B>(object: &IUnknown, place: usize, a: A, b: B) -> Result<()> {
    unsafe { method::<unsafe extern "system" fn(*mut c_void, A, B) -> HRESULT>(object, place)(object.as_raw(), a, b).ok() }
}
unsafe fn get(object: &IUnknown, place: usize) -> Result<IUnknown> {
    let mut out: Option<IUnknown> = None;
    unsafe { call(object, place, &mut out as *mut Option<IUnknown>)? };
    out.ok_or(E_POINTER.into())
}
/// The same object seen as another of its interfaces.
unsafe fn face(object: &IUnknown, kind: u128) -> Result<IUnknown> {
    let mut out = null_mut();
    unsafe { object.query(&GUID::from_u128(kind), &mut out).ok().map(|_| IUnknown::from_raw(out)) }
}
/// Calls `act` with the details whenever something happens. `add` is the place of the add_ method.
unsafe fn on(object: &IUnknown, add: usize, kind: u128, act: impl Fn(&IUnknown) + 'static) -> Result<()> {
    let notice = Notice::new(kind, move |_, what| {
        if let Some(what) = unsafe { IUnknown::from_raw_borrowed(&what) } {
            act(what)
        }
    });
    let mut token = 0i64;
    unsafe { call2(object, add, notice.as_raw(), &mut token as *mut i64) }
}

/// Whom the browser tells. All its handler interfaces are alike but for their id: IUnknown and one method with two arguments.
#[repr(C)]
struct Notice {
    table: &'static Table,
    count: AtomicU32,
    kind: GUID,
    act: Box<dyn Fn(usize, *mut c_void)>,
}
#[repr(C)]
struct Table(IUnknown_Vtbl, unsafe extern "system" fn(*mut c_void, usize, *mut c_void) -> HRESULT);

impl Notice {
    fn new(kind: u128, act: impl Fn(usize, *mut c_void) + 'static) -> IUnknown {
        static TABLE: Table = Table(IUnknown_Vtbl { QueryInterface: query, AddRef: add, Release: release }, invoke);
        unsafe extern "system" fn query(this: *mut c_void, kind: *const GUID, out: *mut *mut c_void) -> HRESULT {
            unsafe {
                if *kind != IUnknown::IID && *kind != (*(this as *mut Notice)).kind {
                    *out = null_mut();
                    return E_NOINTERFACE;
                }
                add(this);
                *out = this;
                S_OK
            }
        }
        unsafe extern "system" fn add(this: *mut c_void) -> u32 {
            unsafe { (*(this as *mut Notice)).count.fetch_add(1, Relaxed) + 1 }
        }
        unsafe extern "system" fn release(this: *mut c_void) -> u32 {
            unsafe {
                let left = (*(this as *mut Notice)).count.fetch_sub(1, AcqRel) - 1;
                if left == 0 {
                    drop(Box::from_raw(this as *mut Notice));
                }
                left
            }
        }
        unsafe extern "system" fn invoke(this: *mut c_void, a: usize, b: *mut c_void) -> HRESULT {
            unsafe { ((*(this as *mut Notice)).act)(a, b) };
            S_OK
        }
        let notice = Notice { table: &TABLE, count: AtomicU32::new(1), kind: GUID::from_u128(kind), act: Box::new(act) };
        unsafe { IUnknown::from_raw(Box::into_raw(Box::new(notice)) as _) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_as_people_type_them() {
        assert_eq!(address(" example.com/a?b=1 "), "https://example.com/a?b=1");
        assert_eq!(address("http://example.com"), "http://example.com");
        assert_eq!(address("localhost:8080/chat"), "http://localhost:8080/chat");
        assert_eq!(address(r"C:\My pages\a.html"), "file:///C:/My%20pages/a.html");
        assert_eq!(address("data:text/html,hi"), "data:text/html,hi");
    }
}
